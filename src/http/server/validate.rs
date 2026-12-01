//! Server-level HTTP/1.x protocol policy enforced at request-head boundaries before
//! buffering bodies or dispatching into the kernel.

use crate::http::parser::h1::{Head, HeadPolicy, ParsedMethod, TargetForm, WireVersion};
use crate::http::parser::syntax;
use crate::http::{Method, Status};

pub(crate) const SUPPORTED_METHODS_ALLOW: &str =
    "GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE";

/// Non-syntactic HTTP/1.x server protocol policy applied by [`super::Server`].
pub(crate) struct ServerPolicy;

impl HeadPolicy for ServerPolicy {
    #[inline]
    fn validate_request_line(
        raw: &[u8],
        method: ParsedMethod,
        target_form: TargetForm,
        version: WireVersion,
    ) -> Result<(), Status> {
        match method {
            ParsedMethod::Standard(Method::Connect) => return Err(Status::MethodNotAllowed),
            ParsedMethod::Standard(_) => {}
            ParsedMethod::Extension(span) => {
                if span.of(raw) == b"PRI" {
                    return Err(Status::BadRequest);
                }
                return Err(Status::NotImplemented);
            }
        }

        if version != (WireVersion { major: 1, minor: 0 })
            && version != (WireVersion { major: 1, minor: 1 })
        {
            return Err(Status::HttpVersionNotSupported);
        }

        match target_form {
            TargetForm::Asterisk => {
                if method != ParsedMethod::Standard(Method::Options) {
                    return Err(Status::BadRequest);
                }
            }
            TargetForm::Authority => return Err(Status::BadRequest),
            TargetForm::Origin | TargetForm::Absolute => {}
        }

        Ok(())
    }

    #[inline]
    fn validate_head(raw: &[u8], head: &Head) -> Result<(), Status> {
        if head.has_duplicate_host {
            return Err(Status::BadRequest);
        }
        if head.version.minor == 1 && head.header_host.is_none() {
            return Err(Status::BadRequest);
        }
        if let Some(host_span) = head.header_host
            && !syntax::is_valid_host_bytes(host_span.of(raw))
        {
            return Err(Status::BadRequest);
        }

        if head.has_unsupported_expect {
            return Err(Status::ExpectationFailed);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::parser::h1::Conn;
    use std::io::Cursor;

    fn run_server_policy(raw: &[u8]) -> Result<(), Status> {
        let mut conn = Conn::new();
        let mut cursor = Cursor::new(raw);
        let mut filled = 0usize;
        loop {
            match conn.try_next_request_with::<ServerPolicy>() {
                Ok(Some(_frame)) => return Ok(()),
                Ok(None) => {
                    conn.prepare_read();
                    let read_n = conn.fill(&mut cursor).unwrap();
                    filled += read_n;
                    if read_n == 0 {
                        if filled == 0 || conn.is_idle() {
                            return Ok(());
                        }
                        return Err(Status::BadRequest);
                    }
                }
                Err(status) => return Err(status),
            }
        }
    }

    #[test]
    fn request_line_policy_precedence_and_status_codes() {
        let big_hdrs = format!("Host: a\r\nX-Big: {}\r\n\r\n", "x".repeat(20 * 1024));

        // 1. PRI connection preface -> 400
        assert_eq!(
            run_server_policy(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"),
            Err(Status::BadRequest)
        );
        assert_eq!(
            run_server_policy(b"PRI * HTTP/2.0\r\n"),
            Err(Status::BadRequest)
        );

        // 2. Unknown extension method -> 501 (even with oversized/corrupt headers)
        assert_eq!(
            run_server_policy(format!("PURGE / HTTP/1.1\r\n{big_hdrs}").as_bytes()),
            Err(Status::NotImplemented)
        );
        assert_eq!(
            run_server_policy(b"get / HTTP/1.1\r\nHost: localhost\r\n\r\n"),
            Err(Status::NotImplemented)
        );

        // 3. CONNECT -> 405 on all targets
        assert_eq!(
            run_server_policy(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n"),
            Err(Status::MethodNotAllowed)
        );
        assert_eq!(
            run_server_policy(b"CONNECT * HTTP/1.1\r\nHost: a\r\n\r\n"),
            Err(Status::MethodNotAllowed)
        );

        // 4. Unsupported HTTP version -> 505 before header size/syntax
        assert_eq!(
            run_server_policy(format!("GET / HTTP/2.0\r\n{big_hdrs}").as_bytes()),
            Err(Status::HttpVersionNotSupported)
        );
        assert_eq!(
            run_server_policy(b"GET / HTTP/2.0\r\nHost: a\n\r\n\r\n"),
            Err(Status::HttpVersionNotSupported)
        );
        assert_eq!(
            run_server_policy(b"GET / HTTP/2\r\nHost: a\r\n\r\n"),
            Err(Status::HttpVersionNotSupported)
        );

        // 5. Non-OPTIONS * -> 400 (and OPTIONS * -> Ok)
        assert_eq!(
            run_server_policy(b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n"),
            Ok(())
        );
        for method in ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "TRACE"] {
            let req = format!("{method} * HTTP/1.1\r\n{big_hdrs}");
            assert_eq!(
                run_server_policy(req.as_bytes()),
                Err(Status::BadRequest),
                "{method}"
            );
            let bare_lf = format!("{method} * HTTP/1.1\r\nHost: a\n\r\n\r\n");
            assert_eq!(
                run_server_policy(bare_lf.as_bytes()),
                Err(Status::BadRequest),
                "{method}"
            );
        }

        // 6. authority-form on non-CONNECT -> 400
        assert_eq!(
            run_server_policy(b"GET example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n"),
            Err(Status::BadRequest)
        );
    }

    #[test]
    fn host_and_expect_header_policies() {
        // Valid IPv6, IPvFuture, percent-encoded reg-name Host headers
        for ok_host in [
            &b"GET / HTTP/1.1\r\nHost: [::1]:8080\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: [2001:db8::1]\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: [v1.fe80::a+en1]\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: ex%20ample.com:80\r\n\r\n"[..],
            &b"GET / HTTP/1.0\r\n\r\n"[..],
        ] {
            assert_eq!(
                run_server_policy(ok_host),
                Ok(()),
                "{}",
                String::from_utf8_lossy(ok_host)
            );
        }

        // Missing, duplicate, or syntactically invalid Host -> 400
        for bad_host in [
            &b"GET / HTTP/1.1\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: example.com:0\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: bad^host\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: bad|host\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: bad%ZZ.com\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: [zzzz]\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: [::1:bad]\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: [v.abc]\r\n\r\n"[..],
        ] {
            assert_eq!(
                run_server_policy(bad_host),
                Err(Status::BadRequest),
                "{}",
                String::from_utf8_lossy(bad_host)
            );
        }

        // Unsupported Expect -> 417
        for bad_expect in [
            &b"POST /up HTTP/1.1\r\nHost: localhost\r\nExpect: bogus\r\nContent-Length: 5\r\n\r\n"
                [..],
            &b"POST /up HTTP/1.1\r\nHost: localhost\r\nExpect:\r\nContent-Length: 5\r\n\r\n"[..],
        ] {
            assert_eq!(
                run_server_policy(bad_expect),
                Err(Status::ExpectationFailed)
            );
        }
    }
}
