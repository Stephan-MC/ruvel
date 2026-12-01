//! Runtime-dispatched SIMD/SWAR (`AVX-512BW+VL` / `AVX2` / `SSE2` / scalar)
//! HTTP/1.x request framing and head parser.
//!
//! Architecture summary:
//! - One growable, always-initialized `Vec<u8>` per connection ([`Conn`]). Reads go straight
//!   into its spare room without per-read copies or zeroing on the hot path.
//! - Complete initial reads parse in a single pass directly into 16-byte `(u32, u32)` [`Span`]s
//!   inside a reused [`Head`] (avoiding both head-end pre-scans and heap allocation).
//! - Content-Length bodies are sized from the header; chunked bodies are decoded *in place*
//!   inside [`Conn`] via a `HEX_LUT` + 16-hex-digit + SWAR decoder.
//! - Every state is resumable across arbitrary TCP fragmentation.

mod conn;
mod dechunk;
mod head;
mod simd;

use std::borrow::Cow;

use crate::constants::MAX_REQUEST_BODY_SIZE;
use crate::http::Status as HttpStatus;
use crate::http::parser::Status;

pub use conn::{Conn, Frame, Request};
pub use head::{Body, Head, ParsedMethod, Span, TargetForm, WireVersion};
pub(crate) use head::{HeadPolicy, HeadScan};

/// One complete HTTP/1.x request parsed from an immutable byte slice via [`parse_slice`].
pub struct SliceRequest<'a> {
    pub head: Head,
    pub raw_head: &'a [u8],
    pub body: Cow<'a, [u8]>,
}

impl<'a> SliceRequest<'a> {
    /// Borrow this parsed slice frame as an [`h1::Request`](Request) view.
    #[inline]
    pub fn as_request(&self) -> Request<'_> {
        Request::from_parts(&self.head, self.raw_head, &self.body)
    }
}

/// `(head_len, body_bytes)` parsed by [`parse_slice_into`].
pub type SliceParts<'a> = (usize, Cow<'a, [u8]>);

/// Parse one complete HTTP/1.x request from the leading bytes of an immutable slice `buf`,
/// writing the parsed head into caller-provided `head` and enforcing compile-time limits
/// from [`crate::constants`] (`REQUEST_LINE_SIZE`, `REQUEST_HEADER_SIZE`, `MAX_REQUEST_BODY_SIZE`).
///
/// Returns `Ok(Status::Complete((head_len, body), bytes_consumed))`, `Ok(Status::Incomplete)` on
/// partial input, or `Err(HttpStatus)` on malformed syntax or exceeded limits.
#[inline]
pub fn parse_slice_into<'a>(
    buf: &'a [u8],
    head: &mut Head,
) -> Result<Status<SliceParts<'a>>, HttpStatus> {
    let head_len = match head.parse_bounded(buf)? {
        HeadScan::Complete(len) => len,
        HeadScan::Incomplete { .. } => return Ok(Status::Incomplete),
    };

    let (body, consumed) = match head.body {
        Body::None => (Cow::Borrowed(&[][..]), head_len),
        Body::Length(n) => {
            if n > MAX_REQUEST_BODY_SIZE {
                return Err(HttpStatus::PayloadTooLarge);
            }
            let total = head_len.checked_add(n).ok_or(HttpStatus::PayloadTooLarge)?;
            if buf.len() < total {
                return Ok(Status::Incomplete);
            }
            (Cow::Borrowed(&buf[head_len..total]), total)
        }
        Body::Chunked => {
            let Some((decoded, wire_consumed)) = dechunk::decode_chunked_slice(&buf[head_len..])?
            else {
                return Ok(Status::Incomplete);
            };
            let total = head_len
                .checked_add(wire_consumed)
                .ok_or(HttpStatus::PayloadTooLarge)?;
            (Cow::Owned(decoded), total)
        }
    };

    Ok(Status::Complete((head_len, body), consumed))
}

/// Parse one complete HTTP/1.x request from the leading bytes of an immutable slice `buf`,
/// enforcing compile-time limits from [`crate::constants`].
///
/// Returns `Ok(Status::Complete(req, bytes_consumed))`, `Ok(Status::Incomplete)` on partial
/// input, or `Err(HttpStatus)` on malformed syntax or exceeded limits.
#[inline]
pub fn parse_slice(buf: &[u8]) -> Result<Status<SliceRequest<'_>>, HttpStatus> {
    let mut head = Head::new();
    match parse_slice_into(buf, &mut head)? {
        Status::Complete((head_len, body), consumed) => Ok(Status::Complete(
            SliceRequest {
                head,
                raw_head: &buf[..head_len],
                body,
            },
            consumed,
        )),
        Status::Incomplete => Ok(Status::Incomplete),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use super::head::{TestBackend, find_head_end};
    use super::*;
    use crate::constants::{
        MAX_REQUEST_BODY_SIZE, MAX_REQUEST_HEADERS, REQUEST_BODY_SIZE, REQUEST_BUFFER_SIZE,
        REQUEST_HEADER_SIZE, REQUEST_LINE_SIZE,
    };
    use crate::http::Method;
    use crate::http::parser::Error;

    /// Hands out at most `step` bytes per read(): worst-case TCP fragmentation.
    struct Dribble<'a> {
        data: &'a [u8],
        pos: usize,
        step: usize,
    }

    impl Read for Dribble<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(out.len()).min(self.data.len() - self.pos);
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[derive(Debug, PartialEq)]
    struct Got {
        method: String,
        target: Vec<u8>,
        path: Vec<u8>,
        query: Vec<u8>,
        body: Vec<u8>,
        keep_alive: bool,
        host: Vec<u8>,
    }

    fn run(stream: &[u8], step: usize) -> Result<Vec<Got>, Error> {
        let mut conn = Conn::new();
        let mut src = Dribble {
            data: stream,
            pos: 0,
            step,
        };
        let mut out = Vec::new();
        while let Some(f) = conn.read_request(&mut src)? {
            {
                let q = conn.request(f);
                out.push(Got {
                    method: String::from_utf8_lossy(q.method_bytes()).into_owned(),
                    target: q.target().to_vec(),
                    path: q.path().to_vec(),
                    query: q.query().to_vec(),
                    body: q.body().to_vec(),
                    keep_alive: q.keep_alive(),
                    host: q.header(b"HOST").unwrap_or(b"").to_vec(),
                });
            }
            conn.consume(f);
        }
        Ok(out)
    }

    const GET: &[u8] =
        b"GET /a?b=1 HTTP/1.1\r\nHost: x.test\r\nUser-Agent: t\r\nAccept: */*\r\n\r\n";

    fn post(body: &[u8]) -> Vec<u8> {
        let mut v = format!(
            "POST /p HTTP/1.1\r\nHost: x.test\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        v.extend_from_slice(body);
        v
    }

    fn chunked(parts: &[&[u8]]) -> Vec<u8> {
        let mut v =
            b"POST /c HTTP/1.1\r\nHost: x.test\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for p in parts {
            v.extend_from_slice(format!("{:x};ext=1\r\n", p.len()).as_bytes());
            v.extend_from_slice(p);
            v.extend_from_slice(b"\r\n");
        }
        v.extend_from_slice(b"0\r\nX-Trailer: 1\r\n\r\n");
        v
    }

    fn status(stream: &[u8]) -> Option<u16> {
        match run(stream, 7) {
            Err(e) => e.status().map(|s| s.code()),
            Ok(_) => Some(200),
        }
    }

    #[test]
    fn head_fields() {
        let mut h = Head::new();
        h.parse(b"PUT /x HTTP/1.1\r\nHost: a\r\nConnection: Keep-Alive, close\r\nContent-Length: 5\r\nX-A:  v \t\r\n\r\n").unwrap();
        assert_eq!(h.method(), Some(Method::Put));
        assert_eq!(h.body, Body::Length(5));
        assert!(!h.keep_alive);
        assert_eq!(h.header_count(), 4);

        let mut h = Head::new();
        h.parse(b"GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
            .unwrap();
        assert!(h.keep_alive && h.minor() == 0);
    }

    #[test]
    fn every_fragmentation_gives_same_result() {
        let mut stream = Vec::new();
        stream.extend_from_slice(GET);
        stream.extend_from_slice(&post(b"hello world"));
        stream.extend_from_slice(&chunked(&[b"abc", b"defghij", b"k"]));
        stream.extend_from_slice(GET);
        stream.extend_from_slice(&post(&vec![b'z'; 3000]));
        stream.extend_from_slice(&chunked(&[&vec![b'q'; 5000], b"tail"]));
        stream
            .extend_from_slice(b"GET /last HTTP/1.1\r\nHost: x.test\r\nConnection: close\r\n\r\n");

        let whole = run(&stream, usize::MAX).unwrap();
        assert_eq!(whole.len(), 7);
        assert_eq!(whole[0].path, b"/a");
        assert_eq!(whole[0].query, b"b=1");
        assert_eq!(whole[2].body, b"abcdefghijk");
        assert_eq!(whole[5].body.len(), 5004);
        assert!(!whole[6].keep_alive);

        let mut steps: Vec<usize> = (1..=64).collect();
        steps.extend([97, 255, 256, 257, 1000, 4096, 8191]);
        for step in steps {
            let got = run(&stream, step).unwrap();
            assert_eq!(got, whole, "step={step}");
        }
    }

    #[test]
    fn small_initial_buffer_grows_for_headers_and_bodies() {
        let prefix = b"GET /big HTTP/1.1\r\nHost: x.test\r\nX-Big: ";
        let suffix = b"\r\n\r\n";
        let pad =
            (REQUEST_HEADER_SIZE - prefix.len() - suffix.len()).min(REQUEST_BUFFER_SIZE.max(6000));
        let mut req = Vec::with_capacity(prefix.len() + pad + suffix.len());
        req.extend_from_slice(prefix);
        req.extend(std::iter::repeat_n(b'a', pad));
        req.extend_from_slice(suffix);
        assert_eq!(run(&req, 100).unwrap().len(), 1);

        let body = vec![b'x'; (MAX_REQUEST_BODY_SIZE / 2).min(1 << 20)]; // lazy (geometric) growth path
        let got = run(&post(&body), 8192).unwrap();
        assert_eq!(got[0].body.len(), body.len());
    }

    #[test]
    fn buffer_shrinks_after_big_request() {
        let mut stream = post(&vec![b'x'; 300_000]);
        stream.extend_from_slice(GET);
        let mut conn = Conn::new();
        let mut src = Dribble {
            data: &stream,
            pos: 0,
            step: 65536,
        };
        let f = conn.read_request(&mut src).unwrap().unwrap();
        assert!(conn.buffer_capacity() >= 300_000);
        conn.consume(f);
        assert_eq!(conn.buffer_capacity(), REQUEST_BUFFER_SIZE);
        let f = conn.read_request(&mut src).unwrap().unwrap(); // pipelined leftover survives
        assert_eq!(conn.request(f).target(), b"/a?b=1");
    }

    #[test]
    fn rejections() {
        // limits
        let mut big = b"GET / HTTP/1.1\r\nHost: x\r\nX: ".to_vec();
        big.extend(std::iter::repeat_n(b'a', REQUEST_HEADER_SIZE + 1));
        big.extend_from_slice(b"\r\n\r\n");
        assert_eq!(status(&big), Some(431));

        let cl = format!(
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
            MAX_REQUEST_BODY_SIZE + 1
        );
        assert_eq!(status(cl.as_bytes()), Some(413));

        let mut many = b"GET / HTTP/1.1\r\nHost: x\r\n".to_vec();
        for i in 0..MAX_REQUEST_HEADERS {
            many.extend_from_slice(format!("H{i}: v\r\n").as_bytes());
        }
        many.extend_from_slice(b"\r\n");
        assert_eq!(status(&many), Some(431));

        // chunked body over the limit (cumulative: 5 + MAX_REQUEST_BODY_SIZE > MAX_REQUEST_BODY_SIZE)
        let oversized_chunked = format!(
            "POST /c HTTP/1.1\r\nHost: x.test\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n{:x}\r\n",
            MAX_REQUEST_BODY_SIZE
        );
        assert_eq!(status(oversized_chunked.as_bytes()), Some(413));
        assert_eq!(
            parse_slice(oversized_chunked.as_bytes()).err(),
            Some(HttpStatus::PayloadTooLarge)
        );

        // smuggling / malformed wire syntax (non-policy checks only in pure parser)
        let cases: &[&[u8]] = &[
            b"GET / HTTP/1.1\nHost: x\n\n",                                              // bare LF
            b"GET / HTTP/1.1\r\nHost: x\r\nFoo: a\nb\r\n\r\n",                           // bare LF in value
            b"GET / HTTP/1.1\r\nHost: x\r\nFoo: a\rb\r\n\r\n",                           // bare CR in value
            b"GET / HTTP/1.1\r\nHost : x\r\n\r\n",                                       // SP before colon
            b"GET / HTTP/1.1\r\nHost: x\r\n folded\r\n\r\n",                             // obs-fold
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1, 1\r\n\r\na",
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: +1\r\n\r\na",
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            b"G(T / HTTP/1.1\r\nHost: x\r\n\r\n",                                         // bad method
            b"GET  / HTTP/1.1\r\nHost: x\r\n\r\n",                                       // double SP
            b"GET /a b HTTP/1.1\r\nHost: x\r\n\r\n",                                     // SP in target
            b"GET / HTTP/1.1\r\nHost: x\r\nA\x01: v\r\n\r\n",                            // CTL in name
            b"GET / HTTP/1.1\r\nHost: x\r\nA: v\x00\r\n\r\n",                            // NUL in value
            b"GET / HTTP/1.1\r\nHost: x\r\nA: v\x7f\r\n\r\n",                            // DEL in value
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",   // bad chunk size
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nabX0\r\n\r\n", // missing CRLF after data
        ];
        for (i, c) in cases.iter().enumerate() {
            assert_eq!(
                status(c),
                Some(400),
                "case {i}: {}",
                String::from_utf8_lossy(c)
            );
        }
        assert_eq!(
            status(b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"),
            Some(501)
        );

        // Missing/duplicate Host is recorded as raw metadata by pure parser rather than rejected.
        let Status::Complete(no_host, _) = parse_slice(b"GET / HTTP/1.1\r\n\r\n").unwrap() else {
            panic!("expected complete");
        };
        assert_eq!(no_host.head.header_host, None);
        assert!(!no_host.head.has_duplicate_host);

        let Status::Complete(dup_host, _) =
            parse_slice(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n").unwrap()
        else {
            panic!("expected complete");
        };
        assert!(dup_host.head.has_duplicate_host);
        assert_eq!(
            dup_host.head.header_host.map(|s| s.of(dup_host.raw_head)),
            Some(&b"a"[..])
        );
    }

    #[test]
    fn pure_target_forms_versions_and_methods_parse_cleanly() {
        // All 4 target forms parse purely without policy rejections.
        let Status::Complete(opt, _) =
            parse_slice(b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap()
        else {
            panic!("expected complete");
        };
        assert_eq!(opt.as_request().method(), Some(Method::Options));
        assert_eq!(opt.as_request().target_form(), TargetForm::Asterisk);
        assert_eq!(opt.as_request().path(), b"*");
        assert_eq!(opt.as_request().query(), b"");

        let Status::Complete(conn_req, _) =
            parse_slice(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
                .unwrap()
        else {
            panic!("expected complete");
        };
        assert_eq!(conn_req.as_request().method(), Some(Method::Connect));
        assert_eq!(conn_req.as_request().target_form(), TargetForm::Authority);
        assert_eq!(
            conn_req.as_request().authority_str(),
            Some("example.com:443")
        );

        // Extension methods (`PURGE`, `get`, long tokens) parse syntactically.
        for tok in ["PURGE", "get", &"X".repeat(24)] {
            let raw = format!("{tok} / HTTP/1.1\r\nHost: localhost\r\n\r\n");
            let Status::Complete(ext, _) = parse_slice(raw.as_bytes()).unwrap() else {
                panic!("expected complete for {tok}");
            };
            assert_eq!(ext.as_request().method(), None);
            assert_eq!(ext.as_request().method_bytes(), tok.as_bytes());
        }

        // Syntactically valid HTTP versions parse cleanly into WireVersion.
        let Status::Complete(h2, _) = parse_slice(b"PRI * HTTP/2.0\r\n\r\n").unwrap() else {
            panic!("expected complete for HTTP/2.0");
        };
        assert_eq!(h2.as_request().method_bytes(), b"PRI");
        assert_eq!(h2.as_request().target_form(), TargetForm::Asterisk);
        assert_eq!(
            h2.as_request().version(),
            WireVersion { major: 2, minor: 0 }
        );

        let Status::Complete(abs, _) =
            parse_slice(b"GET http://example.com/v1?x=1%202 HTTP/1.0\r\n\r\n").unwrap()
        else {
            panic!("expected complete");
        };
        assert_eq!(abs.as_request().target_form(), TargetForm::Absolute);
        assert_eq!(abs.as_request().path(), b"/v1");
        assert_eq!(abs.as_request().query(), b"x=1%202");
        assert_eq!(abs.as_request().authority_str(), Some("example.com"));
        assert_eq!(
            abs.head.host.map(|s| s.of(abs.raw_head)),
            Some(&b"example.com"[..])
        );

        let Status::Complete(root_abs, _) =
            parse_slice(b"GET http://example.com?a=1 HTTP/1.1\r\nHost: ignored.test\r\n\r\n")
                .unwrap()
        else {
            panic!("expected complete");
        };
        assert_eq!(root_abs.as_request().path(), b"/");
        assert_eq!(root_abs.as_request().query(), b"a=1");
        assert_eq!(root_abs.as_request().authority_str(), Some("example.com"));
        assert_eq!(
            root_abs.head.host.map(|s| s.of(root_abs.raw_head)),
            Some(&b"example.com"[..])
        );

        // Syntactically invalid request-targets / versions still return 400 in pure parser.
        for bad in [
            &b"GET /bad#frag HTTP/1.1\r\nHost: a\r\n\r\n"[..],
            &b"GET /bad%ZZ HTTP/1.1\r\nHost: a\r\n\r\n"[..],
            &b"GET foo HTTP/1.1\r\nHost: a\r\n\r\n"[..],
            &b"GET http://user@example.com/p HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &b"GET http://example.com:0/p HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &b"GET http://example.com:080/p HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &b"GET http://example.com:65536/p HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &b"CONNECT example.com:0 HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &b"GET / http/1.1\r\nHost: a\r\n\r\n"[..],
            &b"GET / GARBAGE\r\nHost: a\r\n\r\n"[..],
        ] {
            assert_eq!(status(bad), Some(400), "{}", String::from_utf8_lossy(bad));
        }

        // Expect: 100-continue triggers only when headers arrive without body bytes on HTTP/1.1,
        // while non-100-continue is recorded on Head without rejecting in the pure parser.
        let Status::Complete(unsup_expect, _) = parse_slice(
            b"POST /up HTTP/1.1\r\nHost: localhost\r\nExpect: bogus\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap() else {
            panic!("expected complete");
        };
        assert!(unsup_expect.head.has_unsupported_expect);

        let head_only = b"POST /up HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n";
        let mut conn = Conn::new();
        let mut rdr = io::Cursor::new(head_only);
        assert!(conn.fill(&mut rdr).unwrap() == head_only.len());
        assert!(conn.try_next_request().unwrap().is_none());
        assert!(conn.take_expect_100_continue());
        assert!(!conn.take_expect_100_continue());

        let partial_body = b"POST /up HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\nhe";
        let mut conn2 = Conn::new();
        let mut rdr2 = io::Cursor::new(partial_body);
        assert!(conn2.fill(&mut rdr2).unwrap() == partial_body.len());
        assert!(conn2.try_next_request().unwrap().is_none());
        assert!(!conn2.take_expect_100_continue());
    }

    #[test]
    fn transfer_encoding_chunk_ext_and_trailer_compliance() {
        // Transfer-Encoding: identity is deprecated (RFC 9112 §6.3) and rejected with 400.
        for bad_te in [
            &b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: identity\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: identity, chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"[..],
        ] {
            assert_eq!(parse_slice(bad_te).err(), Some(HttpStatus::BadRequest));
        }

        // Trailers containing obs-text bytes (0x80..=0xFF) are accepted just like h1 headers.
        let mut obs_trailer =
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Note: caf"
                .to_vec();
        obs_trailer.push(0xE9);
        obs_trailer.extend_from_slice(b"\r\n\r\n");
        let Status::Complete(req, consumed) = parse_slice(&obs_trailer).unwrap() else {
            panic!("expected complete");
        };
        assert!(req.as_request().body().is_empty());
        assert_eq!(consumed, obs_trailer.len());

        let quoted_ext = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=\"a\\\"b\";flag\r\nhello\r\n0\r\nX-Sum: 1\r\n\r\n";
        let Status::Complete(req, consumed) = parse_slice(quoted_ext).unwrap() else {
            panic!("expected complete");
        };
        assert_eq!(req.as_request().body(), b"hello");
        assert_eq!(consumed, quoted_ext.len());

        let bws_before_ext = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5 ;ext=1 ;flag\r\nhello\r\n0\r\n\r\n";
        let Status::Complete(req, consumed) = parse_slice(bws_before_ext).unwrap() else {
            panic!("expected complete");
        };
        assert_eq!(req.as_request().body(), b"hello");
        assert_eq!(consumed, bws_before_ext.len());

        // > 16 chunks exercises span cache spill path in slice decoder
        let mut many = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for _ in 0..20 {
            many.extend_from_slice(b"1\r\nx\r\n");
        }
        many.extend_from_slice(b"0\r\n\r\n");
        let Status::Complete(many_req, many_consumed) = parse_slice(&many).unwrap() else {
            panic!("expected complete");
        };
        assert_eq!(many_req.as_request().body(), &[b'x'; 20]);
        assert_eq!(many_consumed, many.len());

        // Malformed chunk extensions, invalid chunk-size whitespace & forbidden trailers -> 400
        for bad in [
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, identity\r\n\r\n0\r\n\r\n"
                [..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, chunked\r\n\r\n0\r\n\r\n"
                [..],
            &b"POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;\r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;a=\r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;bad name=1\r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5 \r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\t\r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0 \r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n 5\r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1 \r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=\"1\" \r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;flag \r\nhello\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nAuthorization: Bearer x\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nCookie: a=1\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nContent-Type: text/plain\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nBadTrailer\r\n\r\n"[..],
        ] {
            assert_eq!(
                status(bad),
                Some(400),
                "{}",
                String::from_utf8_lossy(bad)
            );
            assert_eq!(
                parse_slice(bad).err(),
                Some(HttpStatus::BadRequest),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }

        // Unknown transfer-encoding -> 501
        assert_eq!(
            status(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: xchunked\r\n\r\n0\r\n\r\n"),
            Some(501)
        );

        let mut oversized_ext =
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;".to_vec();
        oversized_ext.extend_from_slice(&[b'a'; 1025]);
        oversized_ext.extend_from_slice(b"\r\nhello\r\n0\r\n\r\n");
        assert_eq!(status(&oversized_ext), Some(400));
    }

    #[test]
    fn enforces_max_header_exact_boundary() {
        let req_line = b"GET / HTTP/1.1\r\n";
        let hdr_prefix = b"Host: localhost\r\nX-Pad: ";
        let hdr_suffix = b"\r\n\r\n";

        let exact_pad_len = REQUEST_HEADER_SIZE - hdr_prefix.len() - hdr_suffix.len();
        let expected_head_len = req_line.len() + REQUEST_HEADER_SIZE;
        let mut exact = Vec::with_capacity(expected_head_len);
        exact.extend_from_slice(req_line);
        exact.extend_from_slice(hdr_prefix);
        exact.extend(std::iter::repeat_n(b'a', exact_pad_len));
        exact.extend_from_slice(hdr_suffix);
        assert_eq!(exact.len(), expected_head_len);

        let Status::Complete(_, consumed) = parse_slice(&exact).unwrap() else {
            panic!("expected complete");
        };
        assert_eq!(consumed, expected_head_len);
        assert_eq!(run(&exact, 13).unwrap().len(), 1);

        let mut too_large = Vec::with_capacity(expected_head_len + 1);
        too_large.extend_from_slice(req_line);
        too_large.extend_from_slice(hdr_prefix);
        too_large.extend(std::iter::repeat_n(b'a', exact_pad_len + 1));
        too_large.extend_from_slice(hdr_suffix);
        assert_eq!(too_large.len(), expected_head_len + 1);
        assert_eq!(
            parse_slice(&too_large).err(),
            Some(HttpStatus::RequestHeaderFieldsTooLarge)
        );
        assert_eq!(status(&too_large), Some(431));
    }

    #[test]
    fn enforces_request_line_size_and_validates_request_line_first() {
        // 1. 100 KB valid-token method + single header -> 501 (never 431), buffer capped at REQUEST_LINE_SIZE.
        let mut huge_method = vec![b'A'; 100 * 1024];
        huge_method.extend_from_slice(b" / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(
            parse_slice(&huge_method).err(),
            Some(HttpStatus::NotImplemented)
        );
        assert_eq!(
            Head::new().parse(&huge_method).err(),
            Some(HttpStatus::NotImplemented)
        );
        assert_eq!(
            run(&huge_method, usize::MAX).err().and_then(|e| e.status()),
            Some(HttpStatus::NotImplemented)
        );
        assert_eq!(status(&huge_method), Some(501));
        {
            let mut conn = Conn::new();
            let mut src = Dribble {
                data: &huge_method,
                pos: 0,
                step: 512,
            };
            let err = conn.read_request(&mut src).unwrap_err();
            assert_eq!(err.status(), Some(HttpStatus::NotImplemented));
            assert!(conn.buffer_capacity() <= REQUEST_LINE_SIZE.max(REQUEST_BUFFER_SIZE));
        }

        // 2. 100 KB method with invalid token byte inside REQUEST_LINE_SIZE -> 400.
        let mut bad_huge_method = vec![b'A'; 100];
        bad_huge_method.push(b'(');
        bad_huge_method.extend(std::iter::repeat_n(b'A', 100 * 1024));
        bad_huge_method.extend_from_slice(b" / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(
            parse_slice(&bad_huge_method).err(),
            Some(HttpStatus::BadRequest)
        );
        assert_eq!(
            run(&bad_huge_method, usize::MAX)
                .err()
                .and_then(|e| e.status()),
            Some(HttpStatus::BadRequest)
        );
        assert_eq!(status(&bad_huge_method), Some(400));

        // 3. 100 KB URI + single header -> 414 URI Too Long (never 431).
        let mut huge_uri = b"GET /".to_vec();
        huge_uri.extend(std::iter::repeat_n(b'a', 100 * 1024));
        huge_uri.extend_from_slice(b" HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(parse_slice(&huge_uri).err(), Some(HttpStatus::UriTooLong));
        assert_eq!(
            Head::new().parse(&huge_uri).err(),
            Some(HttpStatus::UriTooLong)
        );
        assert_eq!(
            run(&huge_uri, usize::MAX).err().and_then(|e| e.status()),
            Some(HttpStatus::UriTooLong)
        );
        assert_eq!(status(&huge_uri), Some(414));
        {
            let mut conn = Conn::new();
            let mut src = Dribble {
                data: &huge_uri,
                pos: 0,
                step: 512,
            };
            let err = conn.read_request(&mut src).unwrap_err();
            assert_eq!(err.status(), Some(HttpStatus::UriTooLong));
            assert!(conn.buffer_capacity() <= REQUEST_LINE_SIZE.max(REQUEST_BUFFER_SIZE));
        }

        // 4. Exact REQUEST_LINE_SIZE + exact REQUEST_HEADER_SIZE succeeds together.
        let line_prefix = b"GET /";
        let line_suffix = b" HTTP/1.1\r\n";
        let uri_pad = REQUEST_LINE_SIZE - line_prefix.len() - line_suffix.len();
        let hdr_prefix = b"Host: localhost\r\nX-Pad: ";
        let hdr_suffix = b"\r\n\r\n";
        let hdr_pad = REQUEST_HEADER_SIZE - hdr_prefix.len() - hdr_suffix.len();

        let mut exact_both = Vec::with_capacity(REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE);
        exact_both.extend_from_slice(line_prefix);
        exact_both.extend(std::iter::repeat_n(b'u', uri_pad));
        exact_both.extend_from_slice(line_suffix);
        assert_eq!(exact_both.len(), REQUEST_LINE_SIZE);
        exact_both.extend_from_slice(hdr_prefix);
        exact_both.extend(std::iter::repeat_n(b'h', hdr_pad));
        exact_both.extend_from_slice(hdr_suffix);
        assert_eq!(exact_both.len(), REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE);

        let Status::Complete(_, consumed) = parse_slice(&exact_both).unwrap() else {
            panic!("expected exact double boundary to succeed");
        };
        assert_eq!(consumed, REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE);
        assert_eq!(run(&exact_both, usize::MAX).unwrap().len(), 1);
        assert_eq!(run(&exact_both, 13).unwrap().len(), 1);

        // 5. Exact REQUEST_LINE_SIZE + 1 (version straddling cap) -> 414.
        let mut line_plus_one = Vec::with_capacity(REQUEST_LINE_SIZE + 32);
        line_plus_one.extend_from_slice(line_prefix);
        line_plus_one.extend(std::iter::repeat_n(b'u', uri_pad + 1));
        line_plus_one.extend_from_slice(line_suffix);
        line_plus_one.extend_from_slice(b"Host: localhost\r\n\r\n");
        assert_eq!(
            parse_slice(&line_plus_one).err(),
            Some(HttpStatus::UriTooLong)
        );
        assert_eq!(
            run(&line_plus_one, usize::MAX)
                .err()
                .and_then(|e| e.status()),
            Some(HttpStatus::UriTooLong)
        );
        assert_eq!(status(&line_plus_one), Some(414));

        // 6. Exact REQUEST_LINE_SIZE + (REQUEST_HEADER_SIZE + 1) -> 431.
        let mut hdr_plus_one = Vec::with_capacity(REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE + 1);
        hdr_plus_one.extend_from_slice(&exact_both[..REQUEST_LINE_SIZE]);
        hdr_plus_one.extend_from_slice(hdr_prefix);
        hdr_plus_one.extend(std::iter::repeat_n(b'h', hdr_pad + 1));
        hdr_plus_one.extend_from_slice(hdr_suffix);
        assert_eq!(
            parse_slice(&hdr_plus_one).err(),
            Some(HttpStatus::RequestHeaderFieldsTooLarge)
        );
        assert_eq!(
            run(&hdr_plus_one, usize::MAX)
                .err()
                .and_then(|e| e.status()),
            Some(HttpStatus::RequestHeaderFieldsTooLarge)
        );
        assert_eq!(status(&hdr_plus_one), Some(431));

        // 7. Request-line syntactic validation always runs before header size / header syntax checks.
        let big_hdrs = format!("Host: a\r\nX-Big: {}\r\n\r\n", "x".repeat(20 * 1024));
        for (req, expected) in [
            (
                format!("GET /bad#frag HTTP/1.1\r\n{big_hdrs}"),
                HttpStatus::BadRequest,
            ),
            (
                "GET / GARBAGE\r\nHost: a\n\r\n\r\n".to_string(),
                HttpStatus::BadRequest,
            ),
        ] {
            let bytes = req.as_bytes();
            assert_eq!(parse_slice(bytes).err(), Some(expected));
            assert_eq!(
                run(bytes, usize::MAX).err().and_then(|e| e.status()),
                Some(expected)
            );
            assert_eq!(status(bytes), Some(expected.code()));
        }
    }

    #[test]
    fn eof_handling() {
        assert!(run(b"", 1).unwrap().is_empty()); // clean close
        assert!(matches!(run(&GET[..GET.len() - 1], 5), Err(Error::Eof)));
        let p = post(b"0123456789");
        assert!(matches!(run(&p[..p.len() - 1], 5), Err(Error::Eof)));
    }

    #[tokio::test]
    async fn async_conn_reads_pipelined_and_chunked() {
        let mut stream = Vec::new();
        stream.extend_from_slice(GET);
        stream.extend_from_slice(&post(b"async body"));
        stream.extend_from_slice(&chunked(&[b"hello ", b"async"]));

        let mut conn = Conn::new();
        let mut cursor = io::Cursor::new(stream);

        let f1 = conn.read_request_async(&mut cursor).await.unwrap().unwrap();
        assert_eq!(conn.request(f1).path(), b"/a");
        assert_eq!(conn.request(f1).query(), b"b=1");
        conn.consume(f1);

        let f2 = conn.read_request_async(&mut cursor).await.unwrap().unwrap();
        assert_eq!(conn.request(f2).body(), b"async body");
        conn.consume(f2);

        let f3 = conn.read_request_async(&mut cursor).await.unwrap().unwrap();
        assert_eq!(conn.request(f3).body(), b"hello async");
        conn.consume(f3);

        assert!(
            conn.read_request_async(&mut cursor)
                .await
                .unwrap()
                .is_none()
        );
    }

    // ── tiny PRNG so the property tests need no extra dev-dependencies ──
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn parse_head_with(
        buf: &[u8],
        backend: TestBackend,
    ) -> Result<Option<(usize, Vec<u8>)>, HttpStatus> {
        let mut h = Head::new();
        match h.parse_with_backend_for_test(buf, backend) {
            Ok(Some(len)) => {
                let mut summary = format!(
                    "{:?}:{:?}:{:?}:{}:{}:{}:{:?}:{:?}",
                    h.raw_method,
                    h.version,
                    h.target_form,
                    h.keep_alive,
                    h.expect_100_continue,
                    len,
                    h.body,
                    h.host
                )
                .into_bytes();
                for (n, v) in h.header_spans() {
                    summary.extend_from_slice(n.of(buf));
                    summary.push(b':');
                    summary.extend_from_slice(v.of(buf));
                    summary.push(b'\n');
                }
                summary.extend_from_slice(h.path.of(buf));
                summary.push(b'?');
                summary.extend_from_slice(h.query.of(buf));
                Ok(Some((len, summary)))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn assert_all_backends_agree(buf: &[u8]) {
        let scalar = parse_head_with(buf, TestBackend::Scalar);
        #[allow(unused_mut)]
        let mut backends = Vec::new();
        #[cfg(target_arch = "x86_64")]
        {
            backends.push(("sse2", TestBackend::Sse2));
            if std::is_x86_feature_detected!("avx2") {
                backends.push(("avx2", TestBackend::Avx2));
            }
            if std::is_x86_feature_detected!("avx512bw")
                && std::is_x86_feature_detected!("avx512vl")
            {
                backends.push(("avx512", TestBackend::Avx512));
            }
        }
        for (label, backend) in backends {
            let got = parse_head_with(buf, backend);
            assert_eq!(
                scalar,
                got,
                "backend={label} mismatch on {:?}",
                String::from_utf8_lossy(buf)
            );
        }
    }

    #[test]
    fn find_head_end_matches_reference() {
        fn ref_find_head_end(data: &[u8], from: usize) -> Result<Option<usize>, ()> {
            let mut i = from;
            while i < data.len() {
                let Some(off) = data[i..].iter().position(|&b| b == b'\n') else {
                    return Ok(None);
                };
                let lf = i + off;
                if lf == 0 || data[lf - 1] != b'\r' {
                    return Err(());
                }
                if lf >= 3 && data[lf - 3] == b'\r' && data[lf - 2] == b'\n' {
                    return Ok(Some(lf + 1));
                }
                i = lf + 1;
            }
            Ok(None)
        }

        let mut rng = Rng(0x0BAD_C0DE_F00D_1234);
        for round in 0..40_000 {
            let len = rng.below(300);
            let mut buf: Vec<u8> = (0..len)
                .map(|_| match rng.below(10) {
                    0..=2 => b'\r',
                    3..=5 => b'\n',
                    _ => b'a' + rng.below(3) as u8,
                })
                .collect();
            if round % 3 == 0 && len > 8 {
                let mut j = 0;
                while j + 6 < len && rng.below(8) != 0 {
                    buf[j] = b'x';
                    buf[j + 1] = b'\r';
                    buf[j + 2] = b'\n';
                    j += 3;
                }
                if j + 4 <= len {
                    buf[j..j + 4].copy_from_slice(b"\r\n\r\n");
                }
            }
            let from = rng.below(len + 1);
            if ref_find_head_end(&buf[..from], 0) != Ok(None) {
                continue;
            }
            assert_eq!(
                find_head_end(&buf, from),
                ref_find_head_end(&buf, from),
                "from={from}"
            );
        }
    }

    #[test]
    fn all_simd_backends_match_scalar_across_payloads_prefixes_and_bytes() {
        let minimal = b"GET / HTTP/1.0\r\n\r\n".to_vec();
        let short_api = b"GET /api/v2/users/42?fields=id,name HTTP/1.1\r\nHost: api.example.com\r\nAccept: application/json\r\n\r\n".to_vec();
        let browser = b"\
GET /wp-content/uploads/2010/03/hello-kitty-darth-vader-pink.jpg HTTP/1.1\r\n\
Host: www.kittyhell.com\r\n\
User-Agent: Mozilla/5.0 (Macintosh; U; Intel Mac OS X 10.6; ja-JP-mac; rv:1.9.2.3) Gecko/20100401 Firefox/3.6.3\r\n\
Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n\
Cookie: session=abcdef; theme=dark; padding=0123456789abcdef0123456789abcdef\r\n\r\n"
            .to_vec();
        let big_cookie = format!(
            "GET /big HTTP/1.1\r\nHost: x.test\r\nCookie: c={}\r\nAfter:  \t ok \t \r\n\r\n",
            "k".repeat(3000)
        )
        .into_bytes();
        let mut many_headers = b"POST /many HTTP/1.1\r\nHost: x.test\r\n".to_vec();
        for i in 0..42 {
            many_headers.extend_from_slice(format!("X-Hdr-{i}: value-{i}\r\n").as_bytes());
        }
        many_headers.extend_from_slice(b"\r\n");

        for payload in [
            minimal.as_slice(),
            GET,
            short_api.as_slice(),
            browser.as_slice(),
            big_cookie.as_slice(),
            many_headers.as_slice(),
            b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n",
            b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n",
            b"GET /bad\nHTTP/1.1\r\nHost: x\r\n\r\n",
        ] {
            assert_all_backends_agree(payload);
            for cut in 0..=payload.len().min(200) {
                assert_all_backends_agree(&payload[..cut]);
            }
        }

        // Sweep every byte 0x00..=0xFF across 0..66 byte lane offsets in URI, header name, and value.
        for v in 0..=255u8 {
            for lane in 0..66 {
                let mut uri_buf =
                    format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", "a".repeat(70)).into_bytes();
                uri_buf[5 + lane] = v;
                assert_all_backends_agree(&uri_buf);

                let mut name_buf =
                    format!("GET / HTTP/1.1\r\nHost: a\r\n{}: v\r\n\r\n", "X".repeat(70))
                        .into_bytes();
                name_buf[24 + lane] = v;
                assert_all_backends_agree(&name_buf);

                let mut val_buf =
                    format!("GET / HTTP/1.1\r\nHost: a\r\nX: {}\r\n\r\n", "v".repeat(70))
                        .into_bytes();
                val_buf[27 + lane] = v;
                assert_all_backends_agree(&val_buf);
            }
        }
    }

    #[test]
    fn chunked_u64_max_overflow_and_limits_regressions() {
        for hex in ["ffffffffffffffff", "fffffffffffffffe"] {
            let wire = format!(
                "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n{hex}\r\nhello"
            );
            assert_eq!(status(wire.as_bytes()), Some(413), "hex={hex}");
            assert_eq!(
                parse_slice(wire.as_bytes()).err(),
                Some(HttpStatus::PayloadTooLarge),
                "hex={hex}"
            );
        }

        // Chunk sizes overflowing u64 (> u64::MAX, 17+ hex digits) -> 400 Bad Request
        for overflow in [
            "10000000000000000",
            "10000000000000001",
            "fffffffffffffffff",
            "100000000000000000000",
            "10000000000000000;ext=1",
        ] {
            let wire = format!(
                "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n{overflow}\r\nhello"
            );
            assert_eq!(status(wire.as_bytes()), Some(400), "overflow={overflow}");
            assert_eq!(
                run(wire.as_bytes(), 1).unwrap_err().status(),
                Some(HttpStatus::BadRequest),
                "1-byte drip overflow={overflow}"
            );
            assert_eq!(
                parse_slice(wire.as_bytes()).err(),
                Some(HttpStatus::BadRequest),
                "slice overflow={overflow}"
            );
        }

        // Leading-zero > 16 hex digit DoS -> 400 (including values like 0x10 that fit in u64)
        for lz in [
            &b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n00000000000000001\r\na\r\n0\r\n\r\n"[..],
            &b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n00000000000000010\r\n0123456789abcdef\r\n0\r\n\r\n"[..],
        ] {
            assert_eq!(status(lz), Some(400));
            assert_eq!(parse_slice(lz).err(), Some(HttpStatus::BadRequest));
        }

        // Exact MAX_CHUNK_LINE (1024 bytes) without CRLF returns 400 immediately rather than Partial.
        let mut exact_chunk_line =
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n1;".to_vec();
        exact_chunk_line.extend(std::iter::repeat_n(b'a', 1022));
        assert_eq!(
            parse_slice(&exact_chunk_line).err(),
            Some(HttpStatus::BadRequest)
        );

        // Oversized trailer section (> 8 KiB) -> 431
        let mut big_trailers =
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".to_vec();
        for i in 0..120 {
            big_trailers.extend_from_slice(format!("X-T{i}: {}\r\n", "v".repeat(80)).as_bytes());
        }
        big_trailers.extend_from_slice(b"\r\n");
        assert_eq!(status(&big_trailers), Some(431));
        assert_eq!(
            parse_slice(&big_trailers).err(),
            Some(HttpStatus::RequestHeaderFieldsTooLarge)
        );
    }

    #[test]
    fn single_pass_parse_slice_matches_cold_error_and_boundary_cases() {
        // 1. Exact REQUEST_HEADER_SIZE boundary (excluding request line) WITH trailing body bytes.
        let req_line = b"POST /up HTTP/1.1\r\n";
        let hdr_prefix = b"Host: x\r\nContent-Length: 5\r\nX-Pad: ";
        let hdr_suffix = b"\r\n\r\n";
        let pad_len = REQUEST_HEADER_SIZE - hdr_prefix.len() - hdr_suffix.len();
        let expected_head_len = req_line.len() + REQUEST_HEADER_SIZE;
        let mut exact_with_body = Vec::with_capacity(expected_head_len + 5);
        exact_with_body.extend_from_slice(req_line);
        exact_with_body.extend_from_slice(hdr_prefix);
        exact_with_body.extend(std::iter::repeat_n(b'a', pad_len));
        exact_with_body.extend_from_slice(hdr_suffix);
        assert_eq!(exact_with_body.len(), expected_head_len);
        exact_with_body.extend_from_slice(b"he\nlo");

        // 2. Body containing bare `\n` after valid `\r\n\r\n` succeeds without error.
        let Status::Complete(req, consumed) = parse_slice(&exact_with_body).unwrap() else {
            panic!("expected complete request at exact REQUEST_HEADER_SIZE + body");
        };
        assert_eq!(req.raw_head.len(), expected_head_len);
        assert_eq!(req.as_request().body(), b"he\nlo");
        assert_eq!(consumed, exact_with_body.len());

        // 3. Byte-by-byte truncation (0..raw.len()) returns Ok(Status::Incomplete).
        for split in 0..GET.len() {
            assert!(
                matches!(parse_slice(&GET[..split]), Ok(Status::Incomplete)),
                "split at {split} must be incomplete"
            );
        }

        // 4. Request-line syntactic boundaries: incomplete request line is Incomplete, while complete
        //    HTTP/2.0 parses purely as WireVersion(2, 0).
        assert!(matches!(
            parse_slice(b"GET / HTTP/2.0\r"),
            Ok(Status::Incomplete)
        ));
        assert_eq!(
            parse_slice(b"GET / HTTP/2.0\r\nHost: a\n\r\n\r\n").err(),
            Some(HttpStatus::BadRequest)
        );
        let Status::Complete(h2_req, _) =
            parse_slice(b"GET / HTTP/2.0\r\nHost: a\r\n\r\n").unwrap()
        else {
            panic!("expected pure HTTP/2.0 head to parse");
        };
        assert_eq!(h2_req.head.version, WireVersion { major: 2, minor: 0 });

        // 5. Incomplete MAX_REQUEST_HEADERS + 1 vs complete MAX_REQUEST_HEADERS + 1 (< REQUEST_HEADER_SIZE).
        let mut many_incomplete = b"GET / HTTP/1.1\r\nHost: a\r\n".to_vec();
        for i in 0..MAX_REQUEST_HEADERS {
            many_incomplete.extend_from_slice(format!("H{i}: v\r\n").as_bytes());
        }
        assert!(many_incomplete.len() + 2 <= REQUEST_HEADER_SIZE);
        assert!(matches!(
            parse_slice(&many_incomplete),
            Ok(Status::Incomplete)
        ));
        let mut many_complete = many_incomplete;
        many_complete.extend_from_slice(b"\r\n");
        assert_eq!(
            parse_slice(&many_complete).err(),
            Some(HttpStatus::RequestHeaderFieldsTooLarge)
        );

        // 6. parse_slice_into reusing one Head across two pipelined requests.
        let mut pipelined = post(b"first");
        pipelined.extend_from_slice(GET);
        let mut head = Head::new();
        let Status::Complete((h1_len, b1), c1) = parse_slice_into(&pipelined, &mut head).unwrap()
        else {
            panic!("expected first pipelined request");
        };
        assert_eq!(b1.as_ref(), b"first");
        assert_eq!(h1_len + 5, c1);
        assert_eq!(head.method(), Some(Method::Post));

        let Status::Complete((h2_len, b2), c2) =
            parse_slice_into(&pipelined[c1..], &mut head).unwrap()
        else {
            panic!("expected second pipelined request");
        };
        assert!(b2.is_empty());
        assert_eq!(h2_len, GET.len());
        assert_eq!(c2, GET.len());
        assert_eq!(head.method(), Some(Method::Get));
    }

    #[test]
    fn extension_methods_parse_cleanly_and_malformed_methods_are_400() {
        for tok in ["PURGE".to_string(), "get".to_string(), "X".repeat(24)] {
            let req = format!("{tok} / HTTP/1.1\r\nHost: localhost\r\n\r\n");
            let Status::Complete(parsed, _) = parse_slice(req.as_bytes()).unwrap() else {
                panic!("expected pure parser to accept valid token method {tok}");
            };
            assert_eq!(parsed.as_request().method(), None);
            assert_eq!(parsed.as_request().method_bytes(), tok.as_bytes());
        }

        let bad_long = format!("{}X( / HTTP/1.1\r\nHost: localhost\r\n\r\n", "X".repeat(23));
        assert_eq!(
            parse_slice(bad_long.as_bytes()).err(),
            Some(HttpStatus::BadRequest)
        );
    }

    #[test]
    fn conn_uses_system_constants_and_grows_past_initial_body_buf() {
        assert_eq!(Conn::new().buffer_capacity(), REQUEST_BUFFER_SIZE);

        let large_cl = vec![b'b'; REQUEST_BODY_SIZE * 4];
        let cl_got = run(&post(&large_cl), 1024).unwrap();
        assert_eq!(cl_got.len(), 1);
        assert_eq!(cl_got[0].body, large_cl);

        let part = vec![b'c'; REQUEST_BODY_SIZE + 512];
        let chunked_got = run(&chunked(&[&part, &part]), 768).unwrap();
        assert_eq!(chunked_got.len(), 1);
        assert_eq!(chunked_got[0].body.len(), part.len() * 2);
    }

    #[test]
    fn mutated_input_never_panics_and_fragmentation_is_consistent() {
        let mut seed = Vec::new();
        seed.extend_from_slice(GET);
        seed.extend_from_slice(&post(b"hello"));
        seed.extend_from_slice(&chunked(&[b"ab", b"cdef"]));
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        for _ in 0..15_000 {
            let mut s = seed.clone();
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(s.len());
                match rng.below(4) {
                    0 => s[i] = rng.next() as u8,
                    1 => s[i] = b"\r\n: ,;0aZ"[rng.below(9)],
                    2 => {
                        s.remove(i);
                    }
                    _ => s.insert(i, b"\r\n: ,;0aZ"[rng.below(9)]),
                }
            }
            let whole = run(&s, usize::MAX);
            let drib = run(&s, 1 + rng.below(9));
            match (whole, drib) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (Err(a), Err(b)) => {
                    assert_eq!(
                        (std::mem::discriminant(&a), a.status()),
                        (std::mem::discriminant(&b), b.status()),
                        "{a:?} vs {b:?}"
                    )
                }
                (a, b) => panic!("fragmentation changed the outcome: {a:?} vs {b:?} for {s:?}"),
            }
        }
    }
}
