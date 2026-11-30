use std::str::FromStr;

use crate::http::Status;
use crate::http::parser::semantics::is_valid_token;

/// Standard HTTP request method (`1` byte, `Copy`, zero heap allocation).
///
/// Discriminants are stable `0..=8` and are used directly as slot indices by the router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Method {
    Get = 0,
    Post = 1,
    Put = 2,
    Delete = 3,
    Patch = 4,
    Head = 5,
    Options = 6,
    Trace = 7,
    Connect = 8,
}

impl Method {
    /// Number of supported HTTP methods.
    pub const COUNT: usize = 9;

    /// All [`Method`] variants in discriminant order (`0..Method::COUNT`).
    pub const ALL: [Self; Self::COUNT] = [
        Self::Get,
        Self::Post,
        Self::Put,
        Self::Delete,
        Self::Patch,
        Self::Head,
        Self::Options,
        Self::Trace,
        Self::Connect,
    ];

    /// Parse an HTTP [`Method`] from raw wire bytes (case-sensitive, RFC 9110 §9.1).
    ///
    /// - Returns `Ok(Method)` for the 8 supported uppercase HTTP methods (`GET`, `HEAD`, `POST`,
    ///   `PUT`, `DELETE`, `PATCH`, `OPTIONS`, `TRACE`).
    /// - Returns `Err(Status::MethodNotAllowed)` (`405`) for `CONNECT` (not supported by this server).
    /// - Returns `Err(Status::BadRequest)` (`400`) if `bytes` is empty, contains non-token bytes,
    ///   or is the reserved HTTP/2 connection preface pseudo-method `PRI` (RFC 9113 §3.4 / §11.6).
    /// - Returns `Err(Status::NotImplemented)` (`501`) for any other valid RFC 9110 token (`1*tchar`).
    #[inline]
    pub const fn from_bytes(bytes: &[u8]) -> Result<Self, Status> {
        match bytes {
            b"GET" => Ok(Self::Get),
            b"HEAD" => Ok(Self::Head),
            b"POST" => Ok(Self::Post),
            b"PUT" => Ok(Self::Put),
            b"DELETE" => Ok(Self::Delete),
            b"PATCH" => Ok(Self::Patch),
            b"OPTIONS" => Ok(Self::Options),
            b"TRACE" => Ok(Self::Trace),
            b"CONNECT" => Err(Status::MethodNotAllowed),
            b"PRI" => Err(Status::BadRequest),
            _ if is_valid_token(bytes) => Err(Status::NotImplemented),
            _ => Err(Status::BadRequest),
        }
    }

    /// Returns the HTTP method token as `&'static str`.
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
            Self::Connect => "CONNECT",
        }
    }

    /// Returns the HTTP method token as raw wire bytes.
    #[inline]
    pub const fn as_bytes(&self) -> &'static [u8] {
        self.as_str().as_bytes()
    }
}

impl std::fmt::Display for Method {
    #[inline]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Method {
    type Err = Status;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_bytes(s.as_bytes())
    }
}

impl TryFrom<&[u8]> for Method {
    type Error = Status;

    #[inline]
    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        Self::from_bytes(bytes)
    }
}

impl TryFrom<&str> for Method {
    type Error = Status;

    #[inline]
    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Self::from_bytes(s.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_methods_round_trip_and_discriminants_are_stable() {
        assert_eq!(Method::ALL.len(), Method::COUNT);
        assert_eq!(std::mem::size_of::<Method>(), 1);
        for (idx, m) in Method::ALL.into_iter().enumerate() {
            assert_eq!(m as usize, idx);
            assert_eq!(m.to_string(), m.as_str());
            if m == Method::Connect {
                assert_eq!(
                    Method::from_bytes(m.as_bytes()),
                    Err(Status::MethodNotAllowed)
                );
                assert_eq!(m.as_str().parse::<Method>(), Err(Status::MethodNotAllowed));
                assert_eq!(Method::try_from(m.as_str()), Err(Status::MethodNotAllowed));
            } else {
                assert_eq!(Method::from_bytes(m.as_bytes()), Ok(m));
                assert_eq!(m.as_str().parse::<Method>(), Ok(m));
                assert_eq!(Method::try_from(m.as_str()), Ok(m));
            }
        }
    }

    #[test]
    fn unknown_tokens_are_501_and_invalid_tokens_are_400() {
        for tok in [&b"PURGE"[..], b"get", b"BREW", &[b'A'; 24]] {
            assert_eq!(Method::from_bytes(tok), Err(Status::NotImplemented));
        }
        for bad in [&b""[..], b"G(T", b"GET ", b"G\x00T", b"GE\xFFT", b"PRI"] {
            assert_eq!(Method::from_bytes(bad), Err(Status::BadRequest));
        }
    }
}
