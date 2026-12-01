/// Protocol version detected or negotiated by a parser.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Version {
    Http1_0,
    Http1_1,
    Http2,
    Http3,
    Unknown,
}

impl Version {
    /// Convert an HTTP `(major, minor)` wire version pair into [`Version`].
    #[inline]
    pub const fn from_major_minor(major: u8, minor: u8) -> Self {
        match (major, minor) {
            (1, 0) => Self::Http1_0,
            (1, 1) => Self::Http1_1,
            (2, 0) => Self::Http2,
            (3, 0) => Self::Http3,
            _ => Self::Unknown,
        }
    }

    /// Convert an HTTP/1.`minor` version number into [`Version`].
    #[inline]
    pub const fn from_h1_minor(minor: u8) -> Self {
        Self::from_major_minor(1, minor)
    }
}

impl From<&str> for Version {
    fn from(value: &str) -> Self {
        match value {
            "HTTP/1.0" => Self::Http1_0,
            "HTTP/1.1" => Self::Http1_1,
            "HTTP/2" | "HTTP/2.0" => Self::Http2,
            "HTTP/3" => Self::Http3,
            _ => Self::Unknown,
        }
    }
}
