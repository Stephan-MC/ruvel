use std::borrow::Cow;

/// A lightweight, low-allocation case-insensitive HTTP header map.
///
/// Header field names are case-insensitive according to RFC 9110 (Section 5.1).
/// Backed by a flat `Vec` whose keys and values can be borrowed (`Cow::Borrowed`)
/// or owned (`Cow::Owned`), avoiding unnecessary heap allocations on parse and lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    // Stores (original_key, value)
    entries: Vec<(Cow<'static, str>, Cow<'static, str>)>,
}

impl Headers {
    /// Create a new, empty `Headers`.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Create a new `Headers` with pre-allocated capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
        }
    }

    /// Create a `Headers` with a single initial entry, avoiding over-allocation and
    /// duplicate-key scanning when constructing standard responses.
    pub(crate) fn with_single(
        key: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            entries: vec![(key.into(), value.into())],
        }
    }

    /// Insert a header name-value pair while preserving the original header name casing.
    ///
    /// Singleton headers (`Host`, `Content-Type`, `Content-Length`, `Authorization`, etc.) overwrite
    /// any existing case-insensitive match; multi-value headers (`Set-Cookie`, `Cookie`,
    /// `Connection`, `X-*`, etc.) append additional entries.
    pub fn insert(
        &mut self,
        key: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
    ) {
        let key = key.into();
        let value = value.into();

        if is_single_value_header(&key)
            && let Some(entry) = self
                .entries
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(&key))
        {
            entry.0 = key;
            entry.1 = value;
            return;
        }

        self.entries.push((key, value));
    }

    /// Push a header pair directly without duplicate scanning.
    #[inline]
    pub(crate) fn push_direct(&mut self, key: Cow<'static, str>, value: Cow<'static, str>) {
        self.entries.push((key, value));
    }

    /// Returns a unique non-zero bitmask for singleton headers, or `0` for multi-value headers.
    #[inline]
    pub(crate) fn singleton_bit(name: &str) -> u32 {
        singleton_header_bit(name)
    }

    /// Replace all existing entries for `key` (case-insensitive) with a single `(key, value)` entry
    /// while preserving `key`'s exact casing.
    pub fn set(&mut self, key: impl Into<Cow<'static, str>>, value: impl Into<Cow<'static, str>>) {
        let mut replacement = Some((key.into(), value.into()));
        let mut match_idx = 0usize;
        let mut write = 0usize;
        for read in 0..self.entries.len() {
            let matches = match &replacement {
                Some((k, _)) => self.entries[read].0.eq_ignore_ascii_case(k),
                None => self.entries[read]
                    .0
                    .eq_ignore_ascii_case(&self.entries[match_idx].0),
            };
            if matches {
                if let Some(pair) = replacement.take() {
                    match_idx = write;
                    self.entries[write] = pair;
                    write += 1;
                }
            } else {
                if write != read {
                    self.entries.swap(write, read);
                }
                write += 1;
            }
        }
        self.entries.truncate(write);
        if let Some(pair) = replacement {
            self.entries.push(pair);
        }
    }

    /// Get the first header value matching `key` (case-insensitive).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_ref())
    }

    /// Iterate over all header values matching `key` (case-insensitive) in insertion order.
    pub fn get_all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        self.entries
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_ref())
    }

    /// Check if a header exists (case-insensitive).
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(key))
    }

    /// Remove all entries matching `key` (case-insensitive) and return the first removed value.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        let mut removed: Option<String> = None;
        let mut write = 0usize;
        for read in 0..self.entries.len() {
            if self.entries[read].0.eq_ignore_ascii_case(key) {
                if removed.is_none() {
                    let (_, val) = std::mem::replace(
                        &mut self.entries[read],
                        (Cow::Borrowed(""), Cow::Borrowed("")),
                    );
                    removed = Some(val.into_owned());
                }
            } else {
                if write != read {
                    self.entries.swap(write, read);
                }
                write += 1;
            }
        }
        self.entries.truncate(write);
        removed
    }

    /// Return the number of header entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the map contains no headers.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return all stored `(original_key, value)` header entries in insertion order.
    #[inline]
    pub fn all(&self) -> &[(Cow<'static, str>, Cow<'static, str>)] {
        &self.entries
    }

    /// Iterator over `(&original_key, &value)`.
    pub fn iter(&self) -> HeadersIter<'_> {
        HeadersIter {
            inner: self.entries.iter(),
        }
    }
}

/// Zero-allocation borrowing iterator over [`Headers`] entries.
pub struct HeadersIter<'a> {
    inner: std::slice::Iter<'a, (Cow<'static, str>, Cow<'static, str>)>,
}

impl<'a> Iterator for HeadersIter<'a> {
    type Item = (&'a str, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, v)| (k.as_ref(), v.as_ref()))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl ExactSizeIterator for HeadersIter<'_> {}

impl<'a> IntoIterator for &'a Headers {
    type Item = (&'a str, &'a str);
    type IntoIter = HeadersIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for Headers {
    type Item = (Cow<'static, str>, Cow<'static, str>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<K: Into<Cow<'static, str>>, V: Into<Cow<'static, str>>> FromIterator<(K, V)> for Headers {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let mut map = Headers::with_capacity(iter.size_hint().0);
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

pub(crate) const SINGLE_AGE: u32 = 1 << 0;
pub(crate) const SINGLE_HOST: u32 = 1 << 1;
pub(crate) const SINGLE_DATE: u32 = 1 << 2;
pub(crate) const SINGLE_ETAG: u32 = 1 << 3;
pub(crate) const SINGLE_FROM: u32 = 1 << 4;
pub(crate) const SINGLE_RANGE: u32 = 1 << 5;
pub(crate) const SINGLE_ORIGIN: u32 = 1 << 6;
pub(crate) const SINGLE_SERVER: u32 = 1 << 7;
pub(crate) const SINGLE_EXPIRES: u32 = 1 << 8;
pub(crate) const SINGLE_REFERER: u32 = 1 << 9;
pub(crate) const SINGLE_IF_RANGE: u32 = 1 << 10;
pub(crate) const SINGLE_LOCATION: u32 = 1 << 11;
pub(crate) const SINGLE_USER_AGENT: u32 = 1 << 12;
pub(crate) const SINGLE_RETRY_AFTER: u32 = 1 << 13;
pub(crate) const SINGLE_CONTENT_TYPE: u32 = 1 << 14;
pub(crate) const SINGLE_MAX_FORWARDS: u32 = 1 << 15;
pub(crate) const SINGLE_AUTHORIZATION: u32 = 1 << 16;
pub(crate) const SINGLE_CONTENT_RANGE: u32 = 1 << 17;
pub(crate) const SINGLE_LAST_MODIFIED: u32 = 1 << 18;
pub(crate) const SINGLE_CONTENT_LENGTH: u32 = 1 << 19;
pub(crate) const SINGLE_IF_MODIFIED_SINCE: u32 = 1 << 20;
pub(crate) const SINGLE_IF_UNMODIFIED_SINCE: u32 = 1 << 21;
pub(crate) const SINGLE_PROXY_AUTHORIZATION: u32 = 1 << 22;
pub(crate) const SINGLE_CONTENT_DISPOSITION: u32 = 1 << 23;

#[inline]
pub(crate) fn singleton_header_bit(name: &str) -> u32 {
    match name.len() {
        3 if name.eq_ignore_ascii_case("age") => SINGLE_AGE,
        4 => {
            if name.eq_ignore_ascii_case("host") {
                SINGLE_HOST
            } else if name.eq_ignore_ascii_case("date") {
                SINGLE_DATE
            } else if name.eq_ignore_ascii_case("etag") {
                SINGLE_ETAG
            } else if name.eq_ignore_ascii_case("from") {
                SINGLE_FROM
            } else {
                0
            }
        }
        5 if name.eq_ignore_ascii_case("range") => SINGLE_RANGE,
        6 => {
            if name.eq_ignore_ascii_case("origin") {
                SINGLE_ORIGIN
            } else if name.eq_ignore_ascii_case("server") {
                SINGLE_SERVER
            } else {
                0
            }
        }
        7 => {
            if name.eq_ignore_ascii_case("expires") {
                SINGLE_EXPIRES
            } else if name.eq_ignore_ascii_case("referer") {
                SINGLE_REFERER
            } else {
                0
            }
        }
        8 => {
            if name.eq_ignore_ascii_case("if-range") {
                SINGLE_IF_RANGE
            } else if name.eq_ignore_ascii_case("location") {
                SINGLE_LOCATION
            } else {
                0
            }
        }
        10 if name.eq_ignore_ascii_case("user-agent") => SINGLE_USER_AGENT,
        11 if name.eq_ignore_ascii_case("retry-after") => SINGLE_RETRY_AFTER,
        12 => {
            if name.eq_ignore_ascii_case("content-type") {
                SINGLE_CONTENT_TYPE
            } else if name.eq_ignore_ascii_case("max-forwards") {
                SINGLE_MAX_FORWARDS
            } else {
                0
            }
        }
        13 => {
            if name.eq_ignore_ascii_case("authorization") {
                SINGLE_AUTHORIZATION
            } else if name.eq_ignore_ascii_case("content-range") {
                SINGLE_CONTENT_RANGE
            } else if name.eq_ignore_ascii_case("last-modified") {
                SINGLE_LAST_MODIFIED
            } else {
                0
            }
        }
        14 if name.eq_ignore_ascii_case("content-length") => SINGLE_CONTENT_LENGTH,
        17 if name.eq_ignore_ascii_case("if-modified-since") => SINGLE_IF_MODIFIED_SINCE,
        19 => {
            if name.eq_ignore_ascii_case("if-unmodified-since") {
                SINGLE_IF_UNMODIFIED_SINCE
            } else if name.eq_ignore_ascii_case("proxy-authorization") {
                SINGLE_PROXY_AUTHORIZATION
            } else if name.eq_ignore_ascii_case("content-disposition") {
                SINGLE_CONTENT_DISPOSITION
            } else {
                0
            }
        }
        _ => 0,
    }
}

#[inline]
fn is_single_value_header(name: &str) -> bool {
    singleton_header_bit(name) != 0
}
