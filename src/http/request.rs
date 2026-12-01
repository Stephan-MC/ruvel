use crate::http::parser::{Status as ParseStatus, h1};
use crate::http::{Method, Status, Version};
use crate::routing::Params;

use super::headers::Headers;
use std::borrow::Cow;

#[derive(Debug)]
pub struct Request {
    pub method: Method,
    /// Origin path. The query string is stored separately so routing can match this field.
    pub path: Cow<'static, str>,
    /// Raw query string without the leading `?`. Empty when the target has no query.
    pub query: Cow<'static, str>,
    /// Wire HTTP protocol version negotiated/parsed for this request.
    pub version: Version,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub params: Params,
}

impl Request {
    pub fn new(method: Method, path: impl Into<Cow<'static, str>>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Cow::Borrowed(""),
            version: Version::Http1_1,
            headers: Headers::new(),
            body: Vec::new(),
            params: Params::new(),
        }
    }

    /// Capture one complete HTTP/1.x request from the leading bytes of `buf`
    /// using the pure HTTP/1.x parser and compile-time size limits
    /// ([`crate::constants::REQUEST_LINE_SIZE`], [`crate::constants::REQUEST_HEADER_SIZE`],
    /// and [`crate::constants::MAX_REQUEST_BODY_SIZE`]).
    ///
    /// Note: this performs pure parsing only; server-level protocol policies
    /// (rejecting `CONNECT`, unsupported HTTP versions, missing/invalid `Host`, etc.)
    /// are enforced separately by `http::server`.
    pub fn capture(buf: &[u8]) -> Result<ParseStatus<Self>, Status> {
        let mut head = h1::Head::new();
        match h1::parse_slice_into(buf, &mut head)? {
            ParseStatus::Complete((head_len, body), consumed) => {
                let raw = h1::Request::from_parts(&head, &buf[..head_len], &body);
                let mut req = Self::from_h1_head_only(&raw)?;
                req.body = match body {
                    Cow::Borrowed([]) => Vec::new(),
                    Cow::Borrowed(b) => b.to_vec(),
                    Cow::Owned(v) => v,
                };
                Ok(ParseStatus::Complete(req, consumed))
            }
            ParseStatus::Incomplete => Ok(ParseStatus::Incomplete),
        }
    }

    /// Materialize an owned [`Request`] from a zero-copy borrowed [`h1::Request`] view.
    pub fn from_h1(raw: h1::Request<'_>) -> Result<Self, Status> {
        let mut req = Self::from_h1_head_only(&raw)?;
        let body = raw.body();
        if !body.is_empty() {
            req.body = body.to_vec();
        }
        Ok(req)
    }

    /// Materializes request metadata and string headers from a validated `h1::Request`.
    ///
    /// Note: the raw `h1` layer permits RFC 9110 `obs-text` (`0x80..=0xFF`) in wire header values;
    /// `http::Request` enforces UTF-8 when materializing string headers (rejecting non-UTF-8 with
    /// `400 Bad Request`).
    fn from_h1_head_only(raw: &h1::Request<'_>) -> Result<Self, Status> {
        let method = raw.method().ok_or(Status::NotImplemented)?;

        let path_str = raw.path_str();
        let path = if path_str == "/" {
            Cow::Borrowed("/")
        } else {
            Cow::Owned(path_str.to_owned())
        };

        let query_str = raw.query_str();
        let query = if query_str.is_empty() {
            Cow::Borrowed("")
        } else {
            Cow::Owned(query_str.to_owned())
        };

        let mut headers = Headers::with_capacity(raw.header_count());
        let mut seen_singletons: u32 = 0;
        for (name_bytes, value_bytes) in raw.headers() {
            let (name, kind) = intern_header_name(name_bytes);
            let value = intern_common_header_value(value_bytes)?;
            let bit = match kind {
                HeaderKind::Multi => 0,
                HeaderKind::Single(bit) => bit,
                HeaderKind::Unknown => Headers::singleton_bit(&name),
            };
            if bit == 0 {
                headers.push_direct(name, value);
            } else if (seen_singletons & bit) == 0 {
                seen_singletons |= bit;
                headers.push_direct(name, value);
            } else {
                headers.insert(name, value);
            }
        }
        // RFC 9112 §3.2.2: authority from an `absolute-form` target takes precedence over `Host`.
        if raw.target_form() == h1::TargetForm::Absolute
            && let Some(authority) = raw.authority_str()
        {
            headers.set("Host", authority.to_owned());
        }

        let ver = raw.version();
        Ok(Self {
            method,
            path,
            query,
            version: Version::from_major_minor(ver.major, ver.minor),
            headers,
            body: Vec::new(),
            params: Params::new(),
        })
    }

    /// Retrieve a header value by key (case-insensitive).
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers.get(key)
    }

    /// Retrieve all headers as a slice of `(original_key, value)` pairs in insertion order.
    #[inline]
    pub fn headers(&self) -> &[(Cow<'static, str>, Cow<'static, str>)] {
        self.headers.all()
    }

    /// Retrieve a URL parameter by key (e.g., req.param("id")).
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params.get(key)
    }

    /// Retrieve an input value by key from the request body or query string.
    ///
    /// Checks parsed `application/json` objects or `application/x-www-form-urlencoded`
    /// form payloads first, then falls back to URL query parameters (`self.query`).
    /// Route parameters remain separate via [`Self::param`].
    pub fn input(&self, key: &str) -> Option<serde_json::Value> {
        if !self.body.is_empty()
            && let Some(content_type) = self.header("Content-Type")
        {
            let media_type = content_type_media_type(content_type);
            if is_json_media_type(media_type) {
                if let Some(val) = lookup_json_object_key(&self.body, key) {
                    return Some(val);
                }
            } else if media_type.eq_ignore_ascii_case("application/x-www-form-urlencoded")
                && let Ok(form) = std::str::from_utf8(&self.body)
                && let Some(val) = lookup_form_urlencoded(form, key)
            {
                return Some(serde_json::Value::String(val));
            }
        }

        if !self.query.is_empty()
            && let Some(val) = lookup_form_urlencoded(&self.query, key)
        {
            return Some(serde_json::Value::String(val));
        }

        None
    }

    fn parse_unsigned<T>(&self, key: &str) -> Option<T>
    where
        T: TryFrom<u64> + std::str::FromStr,
    {
        match self.input(key)? {
            serde_json::Value::Number(n) => n.as_u64().and_then(|v| T::try_from(v).ok()),
            serde_json::Value::String(s) => s.trim().parse::<T>().ok(),
            _ => None,
        }
    }

    fn parse_signed<T>(&self, key: &str) -> Option<T>
    where
        T: TryFrom<i64> + std::str::FromStr,
    {
        match self.input(key)? {
            serde_json::Value::Number(n) => n.as_i64().and_then(|v| T::try_from(v).ok()),
            serde_json::Value::String(s) => s.trim().parse::<T>().ok(),
            _ => None,
        }
    }

    /// Retrieve an input value parsed as `u8`, or `None` if missing or invalid.
    pub fn u8(&self, key: &str) -> Option<u8> {
        self.parse_unsigned(key)
    }

    /// Retrieve an input value parsed as `u16`, or `None` if missing or invalid.
    pub fn u16(&self, key: &str) -> Option<u16> {
        self.parse_unsigned(key)
    }

    /// Retrieve an input value parsed as `u32`, or `None` if missing or invalid.
    pub fn u32(&self, key: &str) -> Option<u32> {
        self.parse_unsigned(key)
    }

    /// Retrieve an input value parsed as `u64`, or `None` if missing or invalid.
    pub fn u64(&self, key: &str) -> Option<u64> {
        self.parse_unsigned(key)
    }

    /// Retrieve an input value parsed as `usize`, or `None` if missing or invalid.
    pub fn usize(&self, key: &str) -> Option<usize> {
        self.parse_unsigned(key)
    }

    /// Retrieve an input value parsed as `i8`, or `None` if missing or invalid.
    pub fn i8(&self, key: &str) -> Option<i8> {
        self.parse_signed(key)
    }

    /// Retrieve an input value parsed as `i16`, or `None` if missing or invalid.
    pub fn i16(&self, key: &str) -> Option<i16> {
        self.parse_signed(key)
    }

    /// Retrieve an input value parsed as `i32`, or `None` if missing or invalid.
    pub fn i32(&self, key: &str) -> Option<i32> {
        self.parse_signed(key)
    }

    /// Retrieve an input value parsed as `i64`, or `None` if missing or invalid.
    pub fn i64(&self, key: &str) -> Option<i64> {
        self.parse_signed(key)
    }

    /// Retrieve an input value parsed as `isize`, or `None` if missing or invalid.
    pub fn isize(&self, key: &str) -> Option<isize> {
        self.parse_signed(key)
    }

    /// Retrieve an input value parsed as finite `f32`, or `None` if missing or invalid.
    pub fn f32(&self, key: &str) -> Option<f32> {
        let val = match self.input(key)? {
            serde_json::Value::Number(n) => n.as_f64()? as f32,
            serde_json::Value::String(s) => s.trim().parse::<f32>().ok()?,
            _ => return None,
        };
        val.is_finite().then_some(val)
    }

    /// Retrieve an input value parsed as finite `f64`, or `None` if missing or invalid.
    pub fn f64(&self, key: &str) -> Option<f64> {
        let val = match self.input(key)? {
            serde_json::Value::Number(n) => n.as_f64()?,
            serde_json::Value::String(s) => s.trim().parse::<f64>().ok()?,
            _ => return None,
        };
        val.is_finite().then_some(val)
    }

    /// Retrieve an input value as `bool`, or `None` if missing or not a boolean representation.
    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.input(key)? {
            serde_json::Value::Bool(b) => Some(b),
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.eq_ignore_ascii_case("true")
                    || trimmed == "1"
                    || trimmed.eq_ignore_ascii_case("yes")
                    || trimmed.eq_ignore_ascii_case("on")
                {
                    Some(true)
                } else if trimmed.eq_ignore_ascii_case("false")
                    || trimmed == "0"
                    || trimmed.eq_ignore_ascii_case("no")
                    || trimmed.eq_ignore_ascii_case("off")
                {
                    Some(false)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Retrieve an input value as `String`, or `None` if missing or not a string value.
    pub fn string(&self, key: &str) -> Option<String> {
        match self.input(key)? {
            serde_json::Value::String(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderKind {
    Multi,
    Single(u32),
    Unknown,
}

/// Intern common exact-cased HTTP request header names directly from wire bytes without
/// UTF-8 re-scanning or allocation, reusing the canonical singleton bitmasks from [`super::headers`].
#[inline]
fn intern_header_name(name: &[u8]) -> (Cow<'static, str>, HeaderKind) {
    use super::headers::{
        SINGLE_AUTHORIZATION, SINGLE_CONTENT_LENGTH, SINGLE_CONTENT_TYPE, SINGLE_DATE, SINGLE_FROM,
        SINGLE_HOST, SINGLE_IF_MODIFIED_SINCE, SINGLE_IF_RANGE, SINGLE_IF_UNMODIFIED_SINCE,
        SINGLE_MAX_FORWARDS, SINGLE_ORIGIN, SINGLE_RANGE, SINGLE_REFERER, SINGLE_USER_AGENT,
    };

    debug_assert!(name.is_ascii());
    // SAFETY: `h1::head` validates every wire header name byte against ASCII `TOKEN_MAP`.
    let name_str = unsafe { std::str::from_utf8_unchecked(name) };

    macro_rules! match_headers {
        ($input:expr, $( ($title:literal, $lower:literal) => $kind:expr ),* $(,)?) => {
            match $input {
                $(
                    $title => (Cow::Borrowed($title), $kind),
                    $lower => (Cow::Borrowed($lower), $kind),
                )*
                other => (Cow::Owned(other.to_owned()), HeaderKind::Unknown),
            }
        };
    }

    match_headers!(
        name_str,
        ("TE", "te") => HeaderKind::Multi,
        ("Host", "host") => HeaderKind::Single(SINGLE_HOST),
        ("Date", "date") => HeaderKind::Single(SINGLE_DATE),
        ("From", "from") => HeaderKind::Single(SINGLE_FROM),
        ("Range", "range") => HeaderKind::Single(SINGLE_RANGE),
        ("Accept", "accept") => HeaderKind::Multi,
        ("Cookie", "cookie") => HeaderKind::Multi,
        ("Origin", "origin") => HeaderKind::Single(SINGLE_ORIGIN),
        ("Expect", "expect") => HeaderKind::Multi,
        ("Pragma", "pragma") => HeaderKind::Multi,
        ("Referer", "referer") => HeaderKind::Single(SINGLE_REFERER),
        ("Upgrade", "upgrade") => HeaderKind::Multi,
        ("If-Match", "if-match") => HeaderKind::Multi,
        ("If-Range", "if-range") => HeaderKind::Single(SINGLE_IF_RANGE),
        ("X-Real-IP", "x-real-ip") => HeaderKind::Multi,
        ("Forwarded", "forwarded") => HeaderKind::Multi,
        ("User-Agent", "user-agent") => HeaderKind::Single(SINGLE_USER_AGENT),
        ("Connection", "connection") => HeaderKind::Multi,
        ("Keep-Alive", "keep-alive") => HeaderKind::Multi,
        ("Content-Type", "content-type") => HeaderKind::Single(SINGLE_CONTENT_TYPE),
        ("X-Request-Id", "x-request-id") => HeaderKind::Multi,
        ("Max-Forwards", "max-forwards") => HeaderKind::Single(SINGLE_MAX_FORWARDS),
        ("Authorization", "authorization") => HeaderKind::Single(SINGLE_AUTHORIZATION),
        ("Cache-Control", "cache-control") => HeaderKind::Multi,
        ("If-None-Match", "if-none-match") => HeaderKind::Multi,
        ("Content-Length", "content-length") => HeaderKind::Single(SINGLE_CONTENT_LENGTH),
        ("Sec-Fetch-Mode", "sec-fetch-mode") => HeaderKind::Multi,
        ("Sec-Fetch-Site", "sec-fetch-site") => HeaderKind::Multi,
        ("Sec-Fetch-Dest", "sec-fetch-dest") => HeaderKind::Multi,
        ("Sec-Fetch-User", "sec-fetch-user") => HeaderKind::Multi,
        ("Accept-Encoding", "accept-encoding") => HeaderKind::Multi,
        ("Accept-Language", "accept-language") => HeaderKind::Multi,
        ("X-Forwarded-For", "x-forwarded-for") => HeaderKind::Multi,
        ("X-Requested-With", "x-requested-with") => HeaderKind::Multi,
        ("X-Forwarded-Host", "x-forwarded-host") => HeaderKind::Multi,
        ("Content-Encoding", "content-encoding") => HeaderKind::Multi,
        ("Proxy-Connection", "proxy-connection") => HeaderKind::Multi,
        ("If-Modified-Since", "if-modified-since") => HeaderKind::Single(SINGLE_IF_MODIFIED_SINCE),
        ("Transfer-Encoding", "transfer-encoding") => HeaderKind::Multi,
        ("X-Forwarded-Proto", "x-forwarded-proto") => HeaderKind::Multi,
        ("If-Unmodified-Since", "if-unmodified-since") => HeaderKind::Single(SINGLE_IF_UNMODIFIED_SINCE),
    )
}

/// Intern a small set of exact, high-frequency immutable header values directly from wire bytes
/// without UTF-8 re-scanning or allocation; validates UTF-8 on unlisted values.
#[inline]
fn intern_common_header_value(value: &[u8]) -> Result<Cow<'static, str>, Status> {
    Ok(match value {
        b"keep-alive" => Cow::Borrowed("keep-alive"),
        b"close" => Cow::Borrowed("close"),
        b"*/*" => Cow::Borrowed("*/*"),
        b"application/json" => Cow::Borrowed("application/json"),
        b"text/plain" => Cow::Borrowed("text/plain"),
        b"no-cache" => Cow::Borrowed("no-cache"),
        b"gzip, deflate, br" => Cow::Borrowed("gzip, deflate, br"),
        b"gzip, deflate" => Cow::Borrowed("gzip, deflate"),
        b"0" => Cow::Borrowed("0"),
        _ => {
            let value_str = std::str::from_utf8(value).map_err(|_| Status::BadRequest)?;
            Cow::Owned(value_str.to_owned())
        }
    })
}

#[inline]
fn content_type_media_type(header: &str) -> &str {
    header.split(';').next().unwrap_or(header).trim()
}

#[inline]
fn is_json_media_type(media_type: &str) -> bool {
    let bytes = media_type.as_bytes();
    media_type.eq_ignore_ascii_case("application/json")
        || (bytes.len() > b"application/+json".len()
            && bytes[..12].eq_ignore_ascii_case(b"application/")
            && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b"+json"))
}

/// Stream-parse a JSON object body for a single `key` without allocating a DOM for other fields.
fn lookup_json_object_key(body: &[u8], key: &str) -> Option<serde_json::Value> {
    use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};

    struct KeyLookup<'a>(&'a str);

    impl<'de> DeserializeSeed<'de> for KeyLookup<'_> {
        type Value = Option<serde_json::Value>;

        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            struct ObjectVisitor<'a>(&'a str);

            impl<'de> Visitor<'de> for ObjectVisitor<'_> {
                type Value = Option<serde_json::Value>;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object")
                }

                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut found = None;
                    while let Some(k) = map.next_key::<Cow<'de, str>>()? {
                        if k == self.0 {
                            found = Some(map.next_value::<serde_json::Value>()?);
                        } else {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(found)
                }
            }

            deserializer.deserialize_map(ObjectVisitor(self.0))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(body);
    let val = KeyLookup(key).deserialize(&mut de).ok()?;
    de.end().ok()?;
    val
}

fn lookup_form_urlencoded(raw: &str, key: &str) -> Option<String> {
    // Iterate from the back so last-write-wins short-circuits immediately on the first match.
    for pair in raw.rsplit('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        if raw_key.is_empty() {
            continue;
        }

        let is_match = if !raw_key.as_bytes().iter().any(|&b| b == b'%' || b == b'+') {
            raw_key == key
        } else {
            percent_decode(raw_key) == key
        };

        if is_match {
            return Some(percent_decode(raw_val));
        }
    }

    None
}

#[inline]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    if !bytes.iter().any(|&b| b == b'%' || b == b'+') {
        return input.to_owned();
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }

    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interned_header_kinds_match_single_value_rules_and_have_unique_bits() {
        let interned_names = [
            ("TE", "te"),
            ("Host", "host"),
            ("Date", "date"),
            ("From", "from"),
            ("Range", "range"),
            ("Accept", "accept"),
            ("Cookie", "cookie"),
            ("Origin", "origin"),
            ("Expect", "expect"),
            ("Pragma", "pragma"),
            ("Referer", "referer"),
            ("Upgrade", "upgrade"),
            ("If-Match", "if-match"),
            ("If-Range", "if-range"),
            ("X-Real-IP", "x-real-ip"),
            ("Forwarded", "forwarded"),
            ("User-Agent", "user-agent"),
            ("Connection", "connection"),
            ("Keep-Alive", "keep-alive"),
            ("Content-Type", "content-type"),
            ("X-Request-Id", "x-request-id"),
            ("Max-Forwards", "max-forwards"),
            ("Authorization", "authorization"),
            ("Cache-Control", "cache-control"),
            ("If-None-Match", "if-none-match"),
            ("Content-Length", "content-length"),
            ("Sec-Fetch-Mode", "sec-fetch-mode"),
            ("Sec-Fetch-Site", "sec-fetch-site"),
            ("Sec-Fetch-Dest", "sec-fetch-dest"),
            ("Sec-Fetch-User", "sec-fetch-user"),
            ("Accept-Encoding", "accept-encoding"),
            ("Accept-Language", "accept-language"),
            ("X-Forwarded-For", "x-forwarded-for"),
            ("X-Requested-With", "x-requested-with"),
            ("X-Forwarded-Host", "x-forwarded-host"),
            ("Content-Encoding", "content-encoding"),
            ("Proxy-Connection", "proxy-connection"),
            ("If-Modified-Since", "if-modified-since"),
            ("Transfer-Encoding", "transfer-encoding"),
            ("X-Forwarded-Proto", "x-forwarded-proto"),
            ("If-Unmodified-Since", "if-unmodified-since"),
        ];

        let mut seen_bits = 0u32;
        let mut singleton_count = 0usize;

        for (title, lower) in interned_names {
            let (cow_t, kind_t) = intern_header_name(title.as_bytes());
            let (cow_l, kind_l) = intern_header_name(lower.as_bytes());
            assert!(
                matches!(cow_t, Cow::Borrowed(_)),
                "{title} must be borrowed"
            );
            assert!(
                matches!(cow_l, Cow::Borrowed(_)),
                "{lower} must be borrowed"
            );
            assert_eq!(kind_t, kind_l, "pair ({title}, {lower}) kind mismatch");
            assert_ne!(kind_t, HeaderKind::Unknown, "{title} must not be Unknown");

            let expected_bit = Headers::singleton_bit(title);
            assert_eq!(expected_bit, Headers::singleton_bit(lower));
            match kind_t {
                HeaderKind::Multi => assert_eq!(expected_bit, 0, "{title} should be Single"),
                HeaderKind::Single(bit) => {
                    assert_eq!(bit, expected_bit, "{title} bit mismatch with headers.rs");
                    assert_eq!(bit.count_ones(), 1, "{title} bit {bit:#x} not single-bit");
                    assert_eq!(
                        seen_bits & bit,
                        0,
                        "{title} collides with an existing singleton bit {bit:#x}"
                    );
                    seen_bits |= bit;
                    singleton_count += 1;
                }
                HeaderKind::Unknown => unreachable!(),
            }
        }

        assert_eq!(singleton_count, 14);
        assert_eq!(intern_header_name(b"X-Unlisted").1, HeaderKind::Unknown);
    }

    #[test]
    fn duplicate_singleton_headers_in_request_overwrite_in_place() {
        for raw in [
            &b"GET / HTTP/1.1\r\nHost: localhost\r\nUser-Agent: first\r\nuser-agent: second\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: localhost\r\nUSER-AGENT: first\r\nUser-Agent: second\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\nHost: localhost\r\nUser-Agent: first\r\nUSER-AGENT: second\r\n\r\n"[..],
        ] {
            let ParseStatus::Complete(req, _) = Request::capture(raw).unwrap() else {
                panic!("expected complete");
            };
            assert_eq!(req.headers.get_all("user-agent").collect::<Vec<_>>(), vec!["second"]);
            assert_eq!(req.headers().len(), 2);
        }
    }
}
