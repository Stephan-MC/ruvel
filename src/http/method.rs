use std::fmt;
use std::str::FromStr;

/// Error returned when parsing a [`Method`] from bytes or a string that does not
/// match one of the 9 standard HTTP methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidMethod;

impl fmt::Display for InvalidMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid or unsupported HTTP method")
    }
}

impl std::error::Error for InvalidMethod {}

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
    /// Number of standard HTTP methods represented by [`Method`].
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

    /// Parse a standard HTTP [`Method`] from raw ASCII wire bytes (case-sensitive, RFC 9110 §9.1).
    ///
    /// Returns `Some(Method)` for all 9 standard RFC 9110 methods (`GET`, `HEAD`, `POST`, `PUT`,
    /// `DELETE`, `PATCH`, `OPTIONS`, `TRACE`, `CONNECT`), and `None` for anything else.
    #[inline]
    pub const fn from_bytes(bytes: &[u8]) -> Option<Self> {
        match bytes {
            b"GET" => Some(Self::Get),
            b"HEAD" => Some(Self::Head),
            b"POST" => Some(Self::Post),
            b"PUT" => Some(Self::Put),
            b"DELETE" => Some(Self::Delete),
            b"PATCH" => Some(Self::Patch),
            b"OPTIONS" => Some(Self::Options),
            b"TRACE" => Some(Self::Trace),
            b"CONNECT" => Some(Self::Connect),
            _ => None,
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

impl fmt::Display for Method {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Method {
    type Err = InvalidMethod;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_bytes(s.as_bytes()).ok_or(InvalidMethod)
    }
}

impl TryFrom<&[u8]> for Method {
    type Error = InvalidMethod;

    #[inline]
    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        Self::from_bytes(bytes).ok_or(InvalidMethod)
    }
}

impl TryFrom<&str> for Method {
    type Error = InvalidMethod;

    #[inline]
    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Self::from_bytes(s.as_bytes()).ok_or(InvalidMethod)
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
            assert_eq!(Method::from_bytes(m.as_bytes()), Some(m));
            assert_eq!(m.as_str().parse::<Method>(), Ok(m));
            assert_eq!(Method::try_from(m.as_str()), Ok(m));
            assert_eq!(Method::try_from(m.as_bytes()), Ok(m));
        }
    }

    #[test]
    fn non_standard_and_invalid_methods_return_none() {
        for tok in [
            &b"PURGE"[..],
            b"get",
            b"BREW",
            b"PRI",
            b"",
            b"G(T",
            b"GET ",
            b"G\x00T",
            &[b'A'; 24],
        ] {
            assert_eq!(Method::from_bytes(tok), None);
            assert_eq!(Method::try_from(tok), Err(InvalidMethod));
        }
    }
}
