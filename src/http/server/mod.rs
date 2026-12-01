//! Native Tokio HTTP/1.x TCP server, connection driver, policy validator, and cached clock.

pub(crate) mod date;
mod idle;
mod io;
pub(crate) mod validate;

use std::error::Error;
use std::future::poll_fn;
use std::io::ErrorKind;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::constants::RESPONSE_BUFFER_SIZE;
use crate::http::parser::h1;
use crate::http::{Kernel, Method, Request, Status, Version};

use idle::{IdleTracker, ReadOutcome, read_with_idle_timeout};
use io::{
    HTTP_100_CONTINUE, flush_response_buffer, inspect_connection_tokens, write_error_and_close,
    write_response_buffered,
};
use validate::{SUPPORTED_METHODS_ALLOW, ServerPolicy};

/// Native HTTP/1.x server driving accepted TCP sockets into an [`http::Kernel`](Kernel).
pub(crate) struct Server {
    kernel: Arc<Kernel>,
    tcp_no_delay: bool,
    keep_alive_timeout: Duration,
}

impl Server {
    pub(crate) fn new(
        kernel: Arc<Kernel>,
        tcp_no_delay: bool,
        keep_alive_timeout: Duration,
    ) -> Self {
        Self {
            kernel,
            tcp_no_delay,
            keep_alive_timeout,
        }
    }

    pub(crate) async fn serve(self, listener: TcpListener) -> Result<(), Box<dyn Error>> {
        let _date_ticker = date::start_server_ticker();

        loop {
            let (socket, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => {
                    // Brief backoff on transient resource exhaustion (e.g. EMFILE/ENFILE).
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                }
            };
            let _ = socket.set_nodelay(self.tcp_no_delay);
            let kernel_clone = Arc::clone(&self.kernel);
            let keep_alive_timeout = self.keep_alive_timeout;

            tokio::spawn(serve_connection(socket, kernel_clone, keep_alive_timeout));
        }
    }
}

async fn serve_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: S,
    kernel: Arc<Kernel>,
    keep_alive_timeout: Duration,
) {
    let mut conn = h1::Conn::new();
    let mut response_buffer = vec![0u8; RESPONSE_BUFFER_SIZE];
    let mut resp_len = 0usize;
    let mut idle = IdleTracker::new(keep_alive_timeout);
    let mut idle_sleep = std::pin::pin!(None::<tokio::time::Sleep>);

    'connection: loop {
        let mut close_connection = false;
        let mut handled_any = false;

        // Drain every complete request already buffered in `conn` (pipelining).
        loop {
            let frame = match conn.try_next_request_with::<ServerPolicy>() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(status) => {
                    let allow =
                        (status == Status::MethodNotAllowed).then_some(SUPPORTED_METHODS_ALLOW);
                    write_error_and_close(&mut socket, &response_buffer, resp_len, status, allow)
                        .await;
                    break 'connection;
                }
            };

            let (req, is_head, keep_alive, is_http10) = {
                let raw = conn.request(frame);
                let is_head = raw.method() == Some(Method::Head);
                let keep_alive = raw.keep_alive();
                match Request::from_h1(raw) {
                    Ok(req) => {
                        let is_http10 = req.version == Version::Http1_0;
                        (req, is_head, keep_alive, is_http10)
                    }
                    Err(status) => {
                        write_error_and_close(
                            &mut socket,
                            &response_buffer,
                            resp_len,
                            status,
                            None,
                        )
                        .await;
                        break 'connection;
                    }
                }
            };
            conn.consume(frame);
            handled_any = true;

            let req_wants_close = !keep_alive;

            // Hybrid flush-on-Pending dispatch:
            // If prior pipelined responses are buffered, probe the future once with the real
            // task waker. Keep batching on Poll::Ready; flush buffered bytes immediately on
            // Poll::Pending so a slow request cannot stall already-finished responses.
            let mut fut = kernel.handle(req);
            let mut response = if resp_len > 0 {
                match poll_fn(|cx| Poll::Ready(fut.as_mut().poll(cx))).await {
                    Poll::Ready(resp) => resp,
                    Poll::Pending => {
                        if !flush_response_buffer(&mut socket, &response_buffer, &mut resp_len)
                            .await
                        {
                            break 'connection;
                        }
                        fut.await
                    }
                }
            } else {
                fut.await
            };

            let (res_wants_close, res_has_keep_alive) =
                inspect_connection_tokens(response.headers.get_all("Connection"));
            if req_wants_close && !res_wants_close {
                response.headers.insert("Connection", "close");
            } else if is_http10 && keep_alive && !res_wants_close && !res_has_keep_alive {
                response.headers.insert("Connection", "keep-alive");
            }

            if !write_response_buffered(
                &mut socket,
                &mut response_buffer,
                &mut resp_len,
                &response,
                is_head,
            )
            .await
            {
                break 'connection;
            }

            if req_wants_close || res_wants_close {
                close_connection = true;
                break;
            }
        }

        // Batched flush: flush any queued responses before awaiting more socket reads.
        if !flush_response_buffer(&mut socket, &response_buffer, &mut resp_len).await {
            break 'connection;
        }
        if close_connection {
            let _ = socket.shutdown().await;
            break 'connection;
        }
        if handled_any {
            idle.note_activity();
        }

        // Emit interim `100 Continue` if the in-progress request requested it.
        if conn.take_expect_100_continue()
            && (socket.write_all(HTTP_100_CONTINUE).await.is_err() || socket.flush().await.is_err())
        {
            break 'connection;
        }

        // Prepare buffer capacity for current phase and read from socket with lazy idle timeout.
        conn.prepare_read();
        match read_with_idle_timeout(&mut conn, &mut socket, &mut idle, idle_sleep.as_mut()).await {
            ReadOutcome::Read(0) => break 'connection, // Client closed connection
            ReadOutcome::Read(_) => {}
            ReadOutcome::TimedOut => {
                if conn.is_idle() {
                    let _ = socket.shutdown().await;
                } else {
                    write_error_and_close(
                        &mut socket,
                        &response_buffer,
                        resp_len,
                        Status::RequestTimeout,
                        None,
                    )
                    .await;
                }
                break 'connection;
            }
            ReadOutcome::Err => break 'connection, // Network error
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::KEEP_ALIVE_TIMEOUT_SECS;
    use crate::http::Response;
    use crate::routing::Router;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Context;
    use tokio::io::{AsyncReadExt, DuplexStream, ReadBuf};

    struct CountingStream {
        inner: DuplexStream,
        write_calls: Arc<AtomicUsize>,
    }

    impl AsyncRead for CountingStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for CountingStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let res = Pin::new(&mut self.inner).poll_write(cx, buf);
            if matches!(res, Poll::Ready(Ok(n)) if n > 0) {
                self.write_calls.fetch_add(1, Ordering::SeqCst);
            }
            res
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    async fn run_pipelined_with_write_count(
        kernel: Arc<Kernel>,
        wire_bytes: &[u8],
    ) -> (usize, String) {
        let (mut client, server_io) = tokio::io::duplex(64 * 1024);
        client.write_all(wire_bytes).await.unwrap();
        client.shutdown().await.unwrap();

        let write_calls = Arc::new(AtomicUsize::new(0));
        let counting = CountingStream {
            inner: server_io,
            write_calls: Arc::clone(&write_calls),
        };
        let task = tokio::spawn(serve_connection(
            counting,
            kernel,
            Duration::from_secs(KEEP_ALIVE_TIMEOUT_SECS as u64),
        ));

        let mut received = Vec::new();
        client.read_to_end(&mut received).await.unwrap();
        task.await.unwrap();

        (
            write_calls.load(Ordering::SeqCst),
            String::from_utf8(received).unwrap(),
        )
    }

    #[tokio::test]
    async fn hybrid_write_strategy_coalesces_bursts_and_flushes_on_pending_or_cap() {
        let mut router = Router::new();
        router.get("/fast", |_req| async { Response::ok().text("ok") });
        router.get("/medium", |_req| async {
            Response::ok().text("x".repeat(512))
        });
        router.get("/slow", |_req| async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Response::ok().text("slow")
        });
        let kernel = Arc::new(Kernel::new(Arc::new(router)));

        // 1. Burst of 16 fast pipelined requests (< RESPONSE_BUFFER_SIZE) -> 1 write call.
        let burst = "GET /fast HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(16);
        let (writes, text) =
            run_pipelined_with_write_count(Arc::clone(&kernel), burst.as_bytes()).await;
        assert_eq!(text.matches("HTTP/1.1 200 OK\r\n").count(), 16);
        assert_eq!(
            writes, 1,
            "16 fast pipelined responses should coalesce into a single write call"
        );

        // 2. [fast, fast, slow, fast] -> 2 write calls: [fast, fast] flushed on slow's
        //    Poll::Pending, then [slow, fast] coalesced together.
        let mixed = b"GET /fast HTTP/1.1\r\nHost: localhost\r\n\r\n\
                      GET /fast HTTP/1.1\r\nHost: localhost\r\n\r\n\
                      GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n\
                      GET /fast HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let (writes, text) = run_pipelined_with_write_count(Arc::clone(&kernel), mixed).await;
        assert_eq!(text.matches("HTTP/1.1 200 OK\r\n").count(), 4);
        assert_eq!(
            writes, 2,
            "expected 2 writes: [fast, fast] flushed on slow Pending, then [slow, fast]"
        );

        // 3. Burst exceeding RESPONSE_BUFFER_SIZE triggers intermediate high-water flushes
        //    while still coalescing within each chunk.
        let medium_burst = "GET /medium HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(16);
        let (writes, text) = run_pipelined_with_write_count(kernel, medium_burst.as_bytes()).await;
        assert_eq!(text.matches("HTTP/1.1 200 OK\r\n").count(), 16);
        assert!(
            (2..16).contains(&writes),
            "expected batched high-water flushes in 2..16 writes, got {writes}"
        );
    }

    #[tokio::test]
    async fn idle_timeout_closes_idle_keep_alive_and_returns_408_mid_request() {
        let mut router = Router::new();
        router.get("/ping", |_req| async { Response::ok().text("pong") });
        router.get("/slow", |_req| async {
            tokio::time::sleep(Duration::from_millis(90)).await;
            Response::ok().text("done")
        });
        let kernel = Arc::new(Kernel::new(Arc::new(router)));

        // 1. Keep-alive connection closes cleanly after idle timeout with no extra bytes.
        {
            let (mut client, server_io) = tokio::io::duplex(4096);
            let task = tokio::spawn(serve_connection(
                server_io,
                Arc::clone(&kernel),
                Duration::from_millis(60),
            ));
            client
                .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();

            let mut received = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut received))
                .await
                .expect("idle connection should close on timeout")
                .unwrap();
            task.await.unwrap();

            let text = String::from_utf8(received).unwrap();
            assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
            assert!(text.ends_with("\r\n\r\npong"));
            assert!(!text.contains("408 Request Timeout"));
        }

        // 2. Partial request stalling past timeout receives 408 Request Timeout + Connection: close.
        {
            let (mut client, server_io) = tokio::io::duplex(4096);
            let task = tokio::spawn(serve_connection(
                server_io,
                Arc::clone(&kernel),
                Duration::from_millis(60),
            ));
            client
                .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\n")
                .await
                .unwrap();

            let mut received = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut received))
                .await
                .expect("stalled partial request should time out")
                .unwrap();
            task.await.unwrap();

            let text = String::from_utf8(received).unwrap();
            assert!(text.starts_with("HTTP/1.1 408 Request Timeout\r\n"));
            assert!(text.contains("Connection: close\r\n"));
        }

        // 3. Slow handler exceeding idle timeout does NOT cause the next keep-alive read to
        //    expire immediately; a follow-up request still succeeds.
        {
            let (mut client, server_io) = tokio::io::duplex(4096);
            let task = tokio::spawn(serve_connection(
                server_io,
                Arc::clone(&kernel),
                Duration::from_millis(50),
            ));
            client
                .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();

            let mut buf = [0u8; 512];
            let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(std::str::from_utf8(&buf[..n]).unwrap().ends_with("done"));

            // Send second request within the fresh 50ms idle window after `/slow` completes.
            tokio::time::sleep(Duration::from_millis(15)).await;
            client
                .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest))
                .await
                .unwrap()
                .unwrap();
            task.await.unwrap();
            assert!(String::from_utf8(rest).unwrap().ends_with("pong"));
        }
    }

    #[tokio::test]
    async fn options_asterisk_returns_204_over_wire_and_preserves_keep_alive() {
        use crate::http::{BoxFuture, Middleware, Next};

        struct CorsGlobalMiddleware;
        impl Middleware for CorsGlobalMiddleware {
            fn handle<'a>(&'a self, request: Request, next: Next) -> BoxFuture<'a, Response> {
                Box::pin(async move {
                    next.run(request)
                        .await
                        .header("Access-Control-Allow-Origin", "*")
                })
            }
        }

        let mut router = Router::new();
        router.get("/ping", |_req| async { Response::ok().text("pong") });
        let kernel = Arc::new(Kernel::new(Arc::new(router)));
        kernel.set_global_middleware(vec![Arc::new(CorsGlobalMiddleware)]);

        // 1. HTTP/1.1 `OPTIONS *` followed by `GET /ping` over the same persistent connection.
        {
            let (_writes, text) = run_pipelined_with_write_count(
                Arc::clone(&kernel),
                b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n\
                  GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .await;

            let (first_head, rest) = text
                .split_once("\r\n\r\n")
                .expect("expected first HTTP response head terminator");
            assert!(first_head.starts_with("HTTP/1.1 204 No Content\r\n"));
            assert!(
                first_head.contains("Allow: GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE")
            );
            assert!(first_head.contains("Access-Control-Allow-Origin: *"));
            assert!(first_head.contains("Date: "));
            assert!(!first_head.contains("Content-Length:"));
            assert!(!first_head.contains("Content-Type:"));

            assert!(rest.starts_with("HTTP/1.1 200 OK\r\n"));
            assert!(rest.ends_with("\r\n\r\npong"));
        }

        // 2. HTTP/1.0 `OPTIONS *` without Host still returns `204 No Content` + `Allow` + `Date`.
        {
            let (mut client, server_io) = tokio::io::duplex(4096);
            let task = tokio::spawn(serve_connection(
                server_io,
                kernel,
                Duration::from_secs(KEEP_ALIVE_TIMEOUT_SECS as u64),
            ));
            client
                .write_all(b"OPTIONS * HTTP/1.0\r\n\r\n")
                .await
                .unwrap();
            let mut received = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut received))
                .await
                .unwrap()
                .unwrap();
            task.await.unwrap();

            let text = String::from_utf8(received).unwrap();
            let (head, body) = text
                .split_once("\r\n\r\n")
                .expect("expected HTTP/1.0 response head terminator");
            assert!(head.starts_with("HTTP/1.1 204 No Content\r\n"));
            assert!(head.contains("Allow: GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE"));
            assert!(head.contains("Access-Control-Allow-Origin: *"));
            assert!(head.contains("Connection: close"));
            assert!(head.contains("Date: "));
            assert!(!head.contains("Content-Length:"));
            assert!(!head.contains("Content-Type:"));
            assert!(body.is_empty());
        }
    }
}
