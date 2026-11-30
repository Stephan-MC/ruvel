use std::env;
use std::error::Error;
use std::future::{Future, poll_fn};
use std::io::{ErrorKind, IoSlice};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use crate::configuration::ApplicationBuilder;
use crate::constants::{KEEP_ALIVE_TIMEOUT_SECS, RESPONSE_BUFFER_SIZE};
use crate::container::Container;
use crate::database::{DatabaseManager, DatabaseServiceProvider};
use crate::events::EventServiceProvider;
use crate::http::parser::h1;
use crate::http::{Kernel, Method, Request, Response, Status, Version};
use crate::routing::{Router, RoutingServiceProvider};
use crate::support::{LogServiceProvider, ServiceProvider};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

const HTTP_100_CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

async fn flush_response_buffer<S: AsyncWrite + Unpin>(
    socket: &mut S,
    buf: &[u8],
    len: &mut usize,
) -> bool {
    let n = *len;
    if n == 0 {
        return true;
    }
    *len = 0;
    socket.write_all(&buf[..n]).await.is_ok() && socket.flush().await.is_ok()
}

async fn write_error_and_close<S: AsyncWrite + Unpin>(
    socket: &mut S,
    response_buffer: &[u8],
    resp_len: usize,
    status: Status,
    allow: Option<&str>,
) {
    let mut pending = resp_len;
    if !flush_response_buffer(socket, response_buffer, &mut pending).await {
        return;
    }

    let mut frame = [0u8; 256];
    if let Some(len) = Response::write_error_to_slice(status, allow, &mut frame) {
        let _ = socket.write_all(&frame[..len]).await;
        let _ = socket.flush().await;
    }
    let _ = socket.shutdown().await;
}

async fn write_all_vectored_pair<S: AsyncWrite + Unpin>(
    socket: &mut S,
    mut head: &[u8],
    mut body: &[u8],
) -> bool {
    while !head.is_empty() && !body.is_empty() {
        let bufs = [IoSlice::new(head), IoSlice::new(body)];
        match socket.write_vectored(&bufs).await {
            Ok(0) => return false,
            Ok(n) => {
                if n >= head.len() {
                    body = &body[n - head.len()..];
                    head = &[];
                } else {
                    head = &head[n..];
                }
            }
            Err(_) => return false,
        }
    }
    if !head.is_empty() && socket.write_all(head).await.is_err() {
        return false;
    }
    if !body.is_empty() && socket.write_all(body).await.is_err() {
        return false;
    }
    socket.flush().await.is_ok()
}

async fn write_response_buffered<S: AsyncWrite + Unpin>(
    socket: &mut S,
    response_buffer: &mut [u8],
    resp_len: &mut usize,
    response: &Response,
    is_head: bool,
) -> bool {
    let avail = response_buffer.len().saturating_sub(*resp_len);
    if (is_head || response.body.len() < avail)
        && let Some(written) =
            response.write_to_slice_for(&mut response_buffer[*resp_len..], is_head)
    {
        *resp_len += written;
        return true;
    }
    let had_pending = *resp_len > 0;
    if !flush_response_buffer(socket, response_buffer, resp_len).await {
        return false;
    }
    if had_pending
        && (is_head || response.body.len() < response_buffer.len())
        && let Some(written) = response.write_to_slice_for(response_buffer, is_head)
    {
        *resp_len = written;
        return true;
    }
    if let Some((head_len, emit_body)) = response.write_head_to_slice(response_buffer, is_head) {
        if !emit_body {
            *resp_len = head_len;
            return true;
        }
        return write_all_vectored_pair(socket, &response_buffer[..head_len], &response.body).await;
    }
    socket
        .write_all(&response.to_bytes_for(is_head))
        .await
        .is_ok()
        && socket.flush().await.is_ok()
}

#[derive(Default)]
pub struct Scheduler {}

pub struct Application {
    pub version: &'static str,
    pub container: Container,
    pub scheduler: Scheduler,
    pub providers: Vec<Box<dyn ServiceProvider>>,
    booted: bool,
    /// Used to enable or disable TCP_NODELAY on accepted sockets.
    tcp_no_delay: bool,
    /// Idle timeout for keep-alive connections (`Duration::ZERO` disables it).
    keep_alive_timeout: Duration,
}

impl Default for Application {
    fn default() -> Self {
        Self::new("")
    }
}

impl Application {
    pub fn new(_base_path: &str) -> Self {
        let mut app = Self {
            version: "0.18.1", // x-release-please-version
            container: Container::new(),
            providers: Vec::new(),
            scheduler: Scheduler::default(),
            booted: false,
            tcp_no_delay: true,
            keep_alive_timeout: Duration::from_secs(KEEP_ALIVE_TIMEOUT_SECS as u64),
        };

        app.register_base_bindings();
        app.register_base_service_providers();
        app.register_core_container_aliases();

        app
    }

    /// Register the basic bindings into the container.
    pub fn register_base_bindings(&mut self) {
        // Resolve the live container handle without creating an Arc reference cycle.
        self.container.bind(|c: &Container| c.clone());
    }

    /// Register the base service providers for the application.
    pub fn register_base_service_providers(&mut self) {
        self.register_provider(EventServiceProvider);
        self.register_provider(LogServiceProvider);
        self.register_provider(RoutingServiceProvider);

        let db_provider = Box::new(DatabaseServiceProvider);
        // Synchronously initialize the database service provider bindings into container
        let db_manager = Arc::new(DatabaseManager::new());
        DatabaseManager::register_global(Arc::clone(&db_manager));
        self.container.instance((*db_manager).clone());
        self.providers.push(db_provider);
    }

    /// Register the core class aliases in the container.
    pub fn register_core_container_aliases(&mut self) {
        self.container.alias::<Container>("app");
        self.container.alias::<DatabaseManager>("db");
        self.container.alias::<Router>("router");
        self.container.alias::<Kernel>("kernel");
    }

    /// Configure the application and register default kernels.
    pub fn configure(base_path: &str) -> ApplicationBuilder {
        ApplicationBuilder::new(Self::new(base_path)).with_kernels()
    }

    /// Register a boxed service provider with the application, invoking `register`
    /// immediately (and `boot` immediately if the application has already booted).
    pub(crate) fn register_boxed_provider(
        &mut self,
        provider: Box<dyn ServiceProvider>,
    ) -> &mut Self {
        // 1. Run the register method immediately upon binding
        provider.register(&mut self.container);

        // 2. If the application is already booted, boot this provider immediately
        if self.booted {
            let kernel = self
                .make::<Kernel>()
                .expect("Kernel not found in container");
            let mut router_clone = (*kernel.get_router()).clone();
            provider.boot(&self.container, &mut router_clone);
            let final_router = Arc::new(router_clone);
            kernel.set_router(Arc::clone(&final_router));
            self.container.instance_arc(final_router);
        }

        self.providers.push(provider);

        self
    }

    /// Register a service provider with the application.
    /// This immediately calls the provider's `register` method.
    pub fn register_provider<P: ServiceProvider + 'static>(&mut self, provider: P) -> &mut Self {
        self.register_boxed_provider(Box::new(provider))
    }

    pub fn set_tcp_no_delay(&mut self, delay: bool) -> &mut Self {
        self.tcp_no_delay = delay;

        self
    }

    /// Set the idle timeout for keep-alive connections (`Duration::ZERO` disables it).
    pub fn set_keep_alive_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.keep_alive_timeout = timeout;

        self
    }

    /// Boot the application's service providers.
    /// This loops through all registered providers and calls their `boot` methods.
    pub fn boot(&mut self) {
        if self.booted {
            return;
        }

        let kernel = self
            .make::<Kernel>()
            .expect("Kernel not found in container");
        let mut router_clone = (*kernel.get_router()).clone();

        for provider in &self.providers {
            provider.boot(&self.container, &mut router_clone);
        }

        let final_router = Arc::new(router_clone);
        kernel.set_router(Arc::clone(&final_router));
        self.container.instance_arc(final_router);

        self.booted = true;
    }

    /// Resolve an instance of type `T` from the application container.
    /// Equivalent to Laravel's `$app->make()`.
    pub fn make<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, String> {
        self.container.make()
    }

    pub async fn handle_requests(self) -> Result<(), Box<dyn Error>> {
        let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = env::var("PORT")
            .unwrap_or_else(|_| "7883".to_string())
            .parse::<u16>()?;
        self.listen(host, port).await
    }

    /// Start the TCP listener (analogous to `public/index.php` `$kernel->handle()`).
    async fn listen(self, host: String, port: u16) -> Result<(), Box<dyn Error>> {
        let addr = format!("{}:{}", host, port);
        let listener = TcpListener::bind(&addr).await?;
        println!("🚀 Ruvel native server running on http://{}", addr);

        self.serve(listener).await
    }

    /// Serve HTTP/1.x connections on an already-bound [`TcpListener`].
    ///
    /// Each accepted connection owns an [`h1::Conn`] configured from the compile-time limits in
    /// [`crate::constants`] (`RV_REQUEST_BUFFER_SIZE`, `RV_REQUEST_LINE_SIZE`,
    /// `RV_REQUEST_HEADER_SIZE`, `RV_REQUEST_BODY_SIZE`, `RV_MAX_REQUEST_BODY_SIZE`) to handle
    /// keep-alive, HTTP/1.1 pipelining, in-place chunked decoding, `Expect: 100-continue`, and
    /// arbitrary TCP fragmentation:
    /// - [`h1::Conn::try_next_request`] drains all complete buffered requests (pipelining) without
    ///   blocking on socket I/O, materializing each request via [`Request::from_h1`] and batching
    ///   immediately-ready serialized responses into `response_buffer` while flushing prior
    ///   buffered responses on `Poll::Pending` (no reverse head-of-line blocking) or buffer
    ///   saturation (`RESPONSE_BUFFER_SIZE`).
    /// - When more bytes are required, [`h1::Conn::take_expect_100_continue`] emits an interim
    ///   `100 Continue` response if requested, then [`h1::Conn::prepare_read`] and
    ///   [`h1::Conn::fill_async`] compact/grow the connection buffer and read from the socket.
    /// - Any parser or limit error flushes already-queued pipelined responses plus the appropriate
    ///   error status (`400`, `405`, `413`, `414`, `417`, `431`, `501`, or `505` with
    ///   `Connection: close`) and closes the connection.
    pub async fn serve(mut self, listener: TcpListener) -> Result<(), Box<dyn Error>> {
        // 1. Ensure all providers are booted before accepting traffic
        self.boot();

        // Resolve the HTTP Kernel directly from the container
        let kernel: Arc<Kernel> = match self.make::<Kernel>() {
            Ok(k) => k,
            Err(e) => panic!("Failed to resolve Kernel from container: {}", e),
        };

        let _date_ticker = crate::http::date::start_server_ticker();

        // Initiate the listener's loop that runs indefinitely until stopped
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
            let kernel_clone = Arc::clone(&kernel);
            let keep_alive_timeout = self.keep_alive_timeout;

            tokio::spawn(serve_connection(socket, kernel_clone, keep_alive_timeout));
        }
    }
}

enum ReadOutcome {
    Read(usize),
    TimedOut,
    Err,
}

/// Low-overhead per-connection idle timeout tracker.
///
/// - Defers `Sleep` initialization until the first `Poll::Pending` read (zero overhead on
///   short-lived or immediately readable connections).
/// - Leaves the single stack-pinned `Sleep` untouched in Tokio's timer wheel across active
///   requests, re-arming at most once per `timeout` window regardless of RPS.
/// - Reuses the server's 1-second cached `Date` clock (single relaxed atomic load, zero
///   syscalls) for whole-second timeouts `>= 2s`, falling back to `Instant` for sub-2s
///   timeouts or standalone unit tests.
struct IdleTracker {
    timeout: Duration,
    use_coarse_clock: bool,
    activity_seen: bool,
    last_activity_sec: u64,
    last_activity_instant: Option<tokio::time::Instant>,
}

impl IdleTracker {
    #[inline]
    fn new(timeout: Duration) -> Self {
        let cached = crate::http::date::cached_secs();
        let use_coarse_clock =
            timeout >= Duration::from_secs(2) && timeout.subsec_nanos() == 0 && cached.is_some();
        Self {
            timeout,
            use_coarse_clock,
            activity_seen: false,
            last_activity_sec: cached.unwrap_or(0),
            last_activity_instant: None,
        }
    }

    #[inline]
    fn note_activity(&mut self) {
        if self.timeout.is_zero() {
            return;
        }
        self.activity_seen = true;
        if self.use_coarse_clock {
            if let Some(sec) = crate::http::date::cached_secs() {
                self.last_activity_sec = sec;
            }
        } else {
            self.last_activity_instant = Some(tokio::time::Instant::now());
        }
    }

    #[inline]
    fn remaining_after_fire(&self) -> Duration {
        if !self.activity_seen {
            return Duration::ZERO;
        }
        if self.use_coarse_clock {
            let now_sec = crate::http::date::cached_secs().unwrap_or(self.last_activity_sec);
            // Subtract 1s floor so coarse 1-second ticks never close a connection early.
            let elapsed_floor = now_sec
                .saturating_sub(self.last_activity_sec)
                .saturating_sub(1);
            self.timeout
                .saturating_sub(Duration::from_secs(elapsed_floor))
        } else {
            let now = tokio::time::Instant::now();
            let elapsed = self
                .last_activity_instant
                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
            self.timeout.saturating_sub(elapsed)
        }
    }
}

#[inline]
async fn read_with_idle_timeout<S: AsyncRead + Unpin>(
    conn: &mut h1::Conn,
    socket: &mut S,
    idle: &mut IdleTracker,
    mut idle_sleep: Pin<&mut Option<tokio::time::Sleep>>,
) -> ReadOutcome {
    if idle.timeout.is_zero() {
        return match conn.fill_async(socket).await {
            Ok(n) => ReadOutcome::Read(n),
            Err(_) => ReadOutcome::Err,
        };
    }

    poll_fn(|cx| {
        // 1. Hot path: poll the socket first; immediately readable sockets never touch timers.
        match conn.poll_fill(socket, cx) {
            Poll::Ready(Ok(n)) => {
                if n > 0 {
                    idle.note_activity();
                }
                return Poll::Ready(ReadOutcome::Read(n));
            }
            Poll::Ready(Err(_)) => return Poll::Ready(ReadOutcome::Err),
            Poll::Pending => {}
        }

        // 2. Lazily initialize the single stack-pinned Sleep on the first Pending read.
        if idle_sleep.as_ref().is_none() {
            idle_sleep
                .as_mut()
                .set(Some(tokio::time::sleep(idle.timeout)));
            idle.activity_seen = false;
        }

        // 3. Poll the reusable timer; when active traffic keeps arriving, the deadline is
        //    left untouched in Tokio's timer wheel until it naturally fires once per window.
        while let Some(mut sleep) = idle_sleep.as_mut().as_pin_mut() {
            match Future::poll(sleep.as_mut(), cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(()) => {
                    let remaining = idle.remaining_after_fire();
                    if remaining.is_zero() {
                        return Poll::Ready(ReadOutcome::TimedOut);
                    }
                    sleep.reset(tokio::time::Instant::now() + remaining);
                    idle.activity_seen = false;
                }
            }
        }
        Poll::Pending
    })
    .await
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
            let frame = match conn.try_next_request() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(status) => {
                    let allow = (status == Status::MethodNotAllowed)
                        .then(|| conn.method_not_allowed_allow());
                    write_error_and_close(&mut socket, &response_buffer, resp_len, status, allow)
                        .await;
                    break 'connection;
                }
            };

            let (req, is_head, keep_alive, is_http10) = {
                let raw = conn.request(frame);
                let is_head = raw.method() == Method::Head;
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

fn inspect_connection_tokens<'a>(values: impl Iterator<Item = &'a str>) -> (bool, bool) {
    let mut close = false;
    let mut keep_alive = false;
    for value in values {
        for token in value.split(',') {
            let trimmed = token.trim();
            if trimmed.eq_ignore_ascii_case("close") {
                close = true;
            } else if trimmed.eq_ignore_ascii_case("keep-alive") {
                keep_alive = true;
            }
        }
    }
    (close, keep_alive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Context;
    use std::time::Duration;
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
}
