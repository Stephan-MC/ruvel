//! Span-based HTTP/1.x request head parser backed by runtime-dispatched
//! SIMD (`AVX-512BW+VL` / `AVX2` / `SSE2`) and scalar parsers writing 16-byte
//! `(Span, Span)` offsets directly into reusable [`Head`] storage.

use core::hint::assert_unchecked;
use core::mem::MaybeUninit;
#[cfg(target_arch = "x86_64")]
use core::sync::atomic::{AtomicU8, Ordering};

use crate::constants::{MAX_REQUEST_HEADERS, REQUEST_HEADER_SIZE, REQUEST_LINE_SIZE};
use crate::http::Method;
use crate::http::Status as HttpStatus;
use crate::http::parser::semantics;

#[cfg(target_arch = "x86_64")]
mod cpu_tier {
    use super::{AtomicU8, Ordering};

    pub(super) const SSE2: u8 = 1;
    pub(super) const AVX2: u8 = 2;
    pub(super) const AVX512: u8 = 3;

    static TIER: AtomicU8 = AtomicU8::new(0);

    #[inline(always)]
    pub(super) fn get() -> u8 {
        let tier = TIER.load(Ordering::Relaxed);
        if tier != 0 {
            return tier;
        }
        init()
    }

    #[cold]
    #[inline(never)]
    fn init() -> u8 {
        let tier = if std::is_x86_feature_detected!("avx512bw")
            && std::is_x86_feature_detected!("avx512vl")
        {
            AVX512
        } else if std::is_x86_feature_detected!("avx2") {
            AVX2
        } else {
            SSE2
        };
        TIER.store(tier, Ordering::Relaxed);
        tier
    }
}

/// Byte range `[start..end)` inside the raw request head slice.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    #[inline]
    pub fn of(self, raw: &[u8]) -> &[u8] {
        &raw[self.start as usize..self.end as usize]
    }

    /// Borrow `self` from `raw` without bounds checking.
    ///
    /// # Safety
    /// Callers must ensure `self.start <= self.end` and `(self.end as usize) <= raw.len()`.
    #[inline(always)]
    pub(crate) unsafe fn of_unchecked(self, raw: &[u8]) -> &[u8] {
        debug_assert!((self.end as usize) <= raw.len() && self.start <= self.end);
        unsafe { raw.get_unchecked(self.start as usize..self.end as usize) }
    }

    #[inline]
    pub const fn len(self) -> usize {
        (self.end - self.start) as usize
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }
}

#[inline(always)]
pub(crate) fn span(a: usize, b: usize) -> Span {
    Span {
        start: a as u32,
        end: b as u32,
    }
}

#[inline(always)]
unsafe fn span_ptrs(base: *const u8, start: *const u8, end: *const u8) -> Span {
    unsafe {
        assert_unchecked(start >= base && end >= start);
        Span {
            start: start.offset_from(base) as u32,
            end: end.offset_from(base) as u32,
        }
    }
}

/// Body framing determined from validated HTTP/1.x headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    None,
    Length(usize),
    Chunked,
}

/// Low-level parse completion/partial status returned by the syntactic head/trailer scanners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParseStatus<T> {
    Complete(T),
    Partial,
}

/// Slice-backed sink writing 16-byte `(Span, Span)` header offsets directly into caller storage.
pub(crate) struct SpanSink<'a> {
    slots: &'a mut [MaybeUninit<(Span, Span)>],
}

impl<'a> SpanSink<'a> {
    #[inline(always)]
    pub(crate) fn new(slots: &'a mut [MaybeUninit<(Span, Span)>]) -> Self {
        Self { slots }
    }

    #[inline(always)]
    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// # Safety
    /// Caller must ensure `index < self.slots.len()` and valid pointer ordering from `base`.
    #[inline(always)]
    pub(crate) unsafe fn write_header(
        &mut self,
        index: usize,
        base: *const u8,
        name_start: *const u8,
        name_end: *const u8,
        val_start: *const u8,
        val_end: *const u8,
    ) {
        debug_assert!(index < self.slots.len());
        unsafe {
            assert_unchecked(index < self.slots.len());
            self.slots.get_unchecked_mut(index).write((
                span_ptrs(base, name_start, name_end),
                span_ptrs(base, val_start, val_end),
            ));
        }
    }

    /// # Safety
    /// Caller must ensure `count <= self.slots.len()` and `self.slots[..count]` are initialized.
    #[inline(always)]
    pub(crate) unsafe fn into_init(self, count: usize) -> &'a [(Span, Span)] {
        debug_assert!(count <= self.slots.len());
        unsafe {
            assert_unchecked(count <= self.slots.len());
            core::slice::from_raw_parts(self.slots.as_ptr().cast::<(Span, Span)>(), count)
        }
    }
}

/// Raw offsets returned by the SIMD/scalar request-head scanner.
pub(crate) struct ParsedHead {
    pub method: Method,
    pub target: Span,
    pub path: Span,
    pub query: Span,
    pub authority: Option<Span>,
    pub version: u8,
    pub headers_len: usize,
    pub consumed: usize,
}

/// Result of bounded head parsing on a potentially incomplete buffer.
pub(crate) enum HeadScan {
    /// Complete, validated head of `usize` bytes.
    Complete(usize),
    /// Incomplete head within limits; `line_len` is `0` while still reading the request line
    /// or the exact byte offset where headers begin once the request line has been validated.
    Incomplete { line_len: usize, scanned: usize },
}

// RFC 9110 tchar lookup table shared with `http::Method` (1 = valid tchar, 0 = invalid).
pub(crate) use crate::http::parser::semantics::TOKEN_MAP;

// Fast request-target byte table (`0x21..=0x7E`); semantic URI rules are enforced after scanning.
pub(crate) const URI_MAP: [u8; 256] = const {
    let mut map = [0u8; 256];
    let mut i = 0x21usize;
    while i <= 0x7E {
        map[i] = 1;
        i += 1;
    }
    map
};

// RFC 9110 field-content bytes: HTAB (0x09), SP (0x20), VCHAR (0x21..=0x7E), obs-text (0x80..=0xFF)
pub(crate) const HEADER_VALUE_MAP: [u8; 256] = const {
    let mut map = [0u8; 256];
    map[0x09] = 1;
    let mut i = 0x20usize;
    while i <= 0x7E {
        map[i] = 1;
        i += 1;
    }
    let mut j = 0x80usize;
    while j <= 0xFF {
        map[j] = 1;
        j += 1;
    }
    map
};

// Origin-form target character classifier:
//   0 = plain valid VCHAR, 1 = '?', 2 = '%', 3 = forbidden (# < > " { } | \ ^ ` or CTL/non-ASCII)
const ORIGIN_CLASS: [u8; 256] = const {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        if !semantics::is_valid_uri_byte(b) {
            t[i] = 3;
        } else if b == b'?' {
            t[i] = 1;
        } else if b == b'%' {
            t[i] = 2;
        }
        i += 1;
    }
    t
};

/// Fast-path HTTP method parser using little-endian unaligned word loads (with scalar fallback).
/// Returns `(Method, ptr_after_space)`.
#[inline(always)]
pub(crate) unsafe fn parse_method(
    mut ptr: *const u8,
    end: *const u8,
) -> Result<Option<(Method, *const u8)>, HttpStatus> {
    #[cfg(target_endian = "little")]
    {
        let rem = unsafe { end.offset_from(ptr) as usize };
        if rem >= 8 {
            let word = unsafe { (ptr as *const u64).read_unaligned() };
            let w4 = word as u32;
            if w4 == u32::from_le_bytes(*b"GET ") {
                return Ok(Some((Method::Get, unsafe { ptr.add(4) })));
            }
            if (word & 0x00FF_FFFF_FFFF) == u64::from_le_bytes(*b"POST \0\0\0") {
                return Ok(Some((Method::Post, unsafe { ptr.add(5) })));
            }
            if w4 == u32::from_le_bytes(*b"PUT ") {
                return Ok(Some((Method::Put, unsafe { ptr.add(4) })));
            }
            if (word & 0x00FF_FFFF_FFFF) == u64::from_le_bytes(*b"HEAD \0\0\0") {
                return Ok(Some((Method::Head, unsafe { ptr.add(5) })));
            }
            if (word & 0x00FF_FFFF_FFFF_FFFF) == u64::from_le_bytes(*b"DELETE \0") {
                return Ok(Some((Method::Delete, unsafe { ptr.add(7) })));
            }
            if word == u64::from_le_bytes(*b"OPTIONS ") {
                return Ok(Some((Method::Options, unsafe { ptr.add(8) })));
            }
            if (word & 0x0000_FFFF_FFFF_FFFF) == u64::from_le_bytes(*b"PATCH \0\0") {
                return Ok(Some((Method::Patch, unsafe { ptr.add(6) })));
            }
            if (word & 0x0000_FFFF_FFFF_FFFF) == u64::from_le_bytes(*b"TRACE \0\0") {
                return Ok(Some((Method::Trace, unsafe { ptr.add(6) })));
            }
        }
    }

    let start = ptr;
    while ptr < end {
        let b = unsafe { *ptr };
        if b == b' ' {
            if ptr == start {
                return Err(HttpStatus::BadRequest);
            }
            let slice =
                unsafe { core::slice::from_raw_parts(start, ptr.offset_from(start) as usize) };
            let method = Method::from_bytes(slice)?;
            return Ok(Some((method, unsafe { ptr.add(1) })));
        }
        if TOKEN_MAP[b as usize] == 0 {
            return Err(HttpStatus::BadRequest);
        }
        ptr = unsafe { ptr.add(1) };
    }
    Ok(None)
}

#[inline]
fn is_valid_version_prefix(s: &[u8]) -> bool {
    const PREFIX: &[u8] = b"HTTP/";
    let n = s.len();
    for i in 0..n.min(5) {
        if s[i] != PREFIX[i] {
            return false;
        }
    }
    if n <= 5 {
        return true;
    }
    if !s[5].is_ascii_digit() {
        return false;
    }
    if n == 6 {
        return true;
    }
    if (s[5] == b'2' || s[5] == b'3') && s[6] == b'\r' {
        return n == 7;
    }
    if s[6] != b'.' {
        return false;
    }
    if n == 7 {
        return true;
    }
    if !s[7].is_ascii_digit() {
        return false;
    }
    if n == 8 {
        return true;
    }
    s[8] == b'\r'
}

/// Strict HTTP version parser (`"HTTP/1.1\r\n"` or `"HTTP/1.0\r\n"`).
#[inline(always)]
pub(crate) unsafe fn parse_version(
    ptr: *const u8,
    end: *const u8,
) -> Result<Option<(u8, *const u8)>, HttpStatus> {
    const CRLF: u16 = u16::from_ne_bytes(*b"\r\n");
    let rem = unsafe { end.offset_from(ptr) as usize };
    if rem >= 10 {
        let v8 = unsafe { (ptr as *const u64).read_unaligned() };
        let crlf = unsafe { (ptr.add(8) as *const u16).read_unaligned() };
        if crlf == CRLF {
            if v8 == u64::from_ne_bytes(*b"HTTP/1.1") {
                return Ok(Some((1, unsafe { ptr.add(10) })));
            }
            if v8 == u64::from_ne_bytes(*b"HTTP/1.0") {
                return Ok(Some((0, unsafe { ptr.add(10) })));
            }
        }
    }
    unsafe { parse_version_cold(ptr, rem) }
}

#[cold]
#[inline(never)]
unsafe fn parse_version_cold(
    ptr: *const u8,
    rem: usize,
) -> Result<Option<(u8, *const u8)>, HttpStatus> {
    let s = unsafe { core::slice::from_raw_parts(ptr, rem) };

    if matches!(
        s.get(..10),
        Some([
            b'H',
            b'T',
            b'T',
            b'P',
            b'/',
            b'0'..=b'9',
            b'.',
            b'0'..=b'9',
            b'\r',
            b'\n'
        ])
    ) || matches!(s.get(..8), Some(b"HTTP/2\r\n" | b"HTTP/3\r\n"))
    {
        return Err(HttpStatus::HttpVersionNotSupported);
    }

    if rem < 10 && is_valid_version_prefix(s) {
        return Ok(None);
    }

    Err(HttpStatus::BadRequest)
}

pub(crate) type ParsedHeaders<'a> = (&'a [(Span, Span)], usize);

/// Parses standalone HTTP headers (chunked trailers) into 16-byte `(Span, Span)` offsets
/// with strict `\r\n` enforcement.
#[inline]
pub(crate) fn parse_headers_only<'a>(
    buf: &[u8],
    headers: &'a mut [MaybeUninit<(Span, Span)>],
) -> Result<ParseStatus<ParsedHeaders<'a>>, HttpStatus> {
    let mut sink = SpanSink::new(headers);
    let base = buf.as_ptr();
    let end = unsafe { base.add(buf.len()) };
    match unsafe { dispatch_parse_headers(base, base, end, &mut sink)? } {
        ParseStatus::Complete((count, next_ptr)) => {
            let consumed = unsafe { next_ptr.offset_from(base) as usize };
            // SAFETY: `dispatch_parse_headers` guarantees `count <= headers.len()` and
            // initialized all `headers[..count]` slots via `SpanSink::write_header`.
            let init = unsafe { sink.into_init(count) };
            Ok(ParseStatus::Complete((init, consumed)))
        }
        ParseStatus::Partial => Ok(ParseStatus::Partial),
    }
}

/// Skip `':'` (with unaligned `": "` fast-path) and any leading OWS (`' '` or `'\t'`).
///
/// # Safety
/// Caller must ensure `ptr < end` and `*ptr == b':'`.
#[inline(always)]
pub(crate) unsafe fn skip_colon_and_ows(mut ptr: *const u8, end: *const u8) -> *const u8 {
    const COLON_SPACE: u16 = u16::from_ne_bytes(*b": ");
    if unsafe { end.offset_from(ptr) } >= 2
        && unsafe { (ptr as *const u16).read_unaligned() } == COLON_SPACE
    {
        ptr = unsafe { ptr.add(2) };
    } else {
        ptr = unsafe { ptr.add(1) };
    }
    while ptr < end {
        let b = unsafe { *ptr };
        if b != b' ' && b != b'\t' {
            break;
        }
        ptr = unsafe { ptr.add(1) };
    }
    ptr
}

/// Trim trailing OWS (`' '` or `'\t'`) from `val_start..val_end`.
///
/// # Safety
/// Caller must ensure `val_start <= val_end` within the same allocated object.
#[inline(always)]
pub(crate) unsafe fn trim_trailing_ows(val_start: *const u8, mut val_end: *const u8) -> *const u8 {
    while val_end > val_start {
        let prev = unsafe { *val_end.sub(1) };
        if prev != b' ' && prev != b'\t' {
            break;
        }
        val_end = unsafe { val_end.sub(1) };
    }
    val_end
}

/// Strictly verify and advance past `\r\n` at `ptr < end`.
///
/// # Safety
/// Caller must ensure `ptr < end` within the same allocated object.
#[inline(always)]
pub(crate) unsafe fn consume_crlf(
    ptr: *const u8,
    end: *const u8,
) -> Result<ParseStatus<*const u8>, HttpStatus> {
    const CRLF: u16 = u16::from_ne_bytes(*b"\r\n");
    if unsafe { end.offset_from(ptr) } >= 2
        && unsafe { (ptr as *const u16).read_unaligned() } == CRLF
    {
        Ok(ParseStatus::Complete(unsafe { ptr.add(2) }))
    } else if unsafe { *ptr } == b'\r' && unsafe { ptr.add(1) } >= end {
        Ok(ParseStatus::Partial)
    } else {
        Err(HttpStatus::BadRequest)
    }
}

/// Scalar header-name scan up to `':'`, shared by `parse_headers_scalar` and SIMD tails.
#[inline(always)]
pub(crate) unsafe fn scan_header_name_scalar(
    mut ptr: *const u8,
    end: *const u8,
) -> Result<ParseStatus<*const u8>, HttpStatus> {
    while ptr < end {
        let b = unsafe { *ptr };
        if TOKEN_MAP[b as usize] == 0 {
            if b == b':' {
                return Ok(ParseStatus::Complete(ptr));
            }
            return Err(HttpStatus::BadRequest);
        }
        ptr = unsafe { ptr.add(1) };
    }
    Ok(ParseStatus::Partial)
}

/// Scalar header-value scan up to `'\r'`, shared by `parse_headers_scalar` and SIMD tails.
#[inline(always)]
pub(crate) unsafe fn scan_header_value_scalar(
    mut ptr: *const u8,
    end: *const u8,
) -> Result<ParseStatus<*const u8>, HttpStatus> {
    while ptr < end {
        let b = unsafe { *ptr };
        if HEADER_VALUE_MAP[b as usize] == 0 {
            if b == b'\r' {
                return Ok(ParseStatus::Complete(ptr));
            }
            return Err(HttpStatus::BadRequest);
        }
        ptr = unsafe { ptr.add(1) };
    }
    Ok(ParseStatus::Partial)
}

/// Strict `\r\n` scalar header loop writing spans into [`SpanSink`].
#[inline]
unsafe fn parse_headers_scalar(
    base: *const u8,
    mut ptr: *const u8,
    end: *const u8,
    sink: &mut SpanSink<'_>,
) -> Result<ParseStatus<(usize, *const u8)>, HttpStatus> {
    let cap = sink.capacity();
    let mut count = 0usize;

    loop {
        if ptr >= end {
            return Ok(ParseStatus::Partial);
        }
        let b0 = unsafe { *ptr };
        if b0 == b'\r' {
            if unsafe { ptr.add(1) } >= end {
                return Ok(ParseStatus::Partial);
            }
            if unsafe { *ptr.add(1) } == b'\n' {
                ptr = unsafe { ptr.add(2) };
                break;
            }
            return Err(HttpStatus::BadRequest);
        }

        let name_start = ptr;
        ptr = match unsafe { scan_header_name_scalar(ptr, end)? } {
            ParseStatus::Complete(p) => p,
            ParseStatus::Partial => return Ok(ParseStatus::Partial),
        };
        if ptr == name_start {
            return Err(HttpStatus::BadRequest);
        }
        let name_end = ptr;
        ptr = unsafe { skip_colon_and_ows(ptr, end) };

        let val_start = ptr;
        ptr = match unsafe { scan_header_value_scalar(ptr, end)? } {
            ParseStatus::Complete(p) => p,
            ParseStatus::Partial => return Ok(ParseStatus::Partial),
        };

        let val_end = unsafe { trim_trailing_ows(val_start, ptr) };
        ptr = match unsafe { consume_crlf(ptr, end)? } {
            ParseStatus::Complete(next) => next,
            ParseStatus::Partial => return Ok(ParseStatus::Partial),
        };

        if count >= cap {
            return Err(HttpStatus::RequestHeaderFieldsTooLarge);
        }
        unsafe { sink.write_header(count, base, name_start, name_end, val_start, val_end) };
        count += 1;
    }

    Ok(ParseStatus::Complete((count, ptr)))
}

enum LineParse {
    Complete {
        method: Method,
        target: Span,
        path: Span,
        query: Span,
        authority: Option<Span>,
        version: u8,
        next_off: usize,
    },
    PartialMethod,
    PartialTargetOrVersion,
}

/// Scalar HTTP/1.x request-line parser (`METHOD SP target SP HTTP/1.x\r\n` + target validation).
///
/// Shared by `parse_request_scalar`, `validate_request_line`, and `classify_oversized_request_line`.
#[inline]
unsafe fn parse_request_line_scalar(buf: &[u8]) -> Result<LineParse, HttpStatus> {
    const SLASH_SPACE: u16 = u16::from_ne_bytes(*b"/ ");
    let base = buf.as_ptr();
    let end = unsafe { base.add(buf.len()) };

    let (method, mut ptr) = match unsafe { parse_method(base, end)? } {
        Some(v) => v,
        None => return Ok(LineParse::PartialMethod),
    };

    let path_start_off: usize;
    let path_end_off: usize;
    if unsafe { end.offset_from(ptr) } >= 2
        && unsafe { (ptr as *const u16).read_unaligned() } == SLASH_SPACE
    {
        path_start_off = unsafe { ptr.offset_from(base) as usize };
        path_end_off = path_start_off + 1;
        ptr = unsafe { ptr.add(2) };
    } else {
        let path_start = ptr;
        while ptr < end {
            let b = unsafe { *ptr };
            if URI_MAP[b as usize] == 0 {
                if b == b' ' {
                    break;
                }
                return Err(HttpStatus::BadRequest);
            }
            ptr = unsafe { ptr.add(1) };
        }
        if ptr == end {
            return Ok(LineParse::PartialTargetOrVersion);
        }
        if ptr == path_start {
            return Err(HttpStatus::BadRequest);
        }
        path_start_off = unsafe { path_start.offset_from(base) as usize };
        path_end_off = unsafe { ptr.offset_from(base) as usize };
        ptr = unsafe { ptr.add(1) }; // skip ' '
    }

    let (version, next_ptr) = match unsafe { parse_version(ptr, end)? } {
        Some(v) => v,
        None => return Ok(LineParse::PartialTargetOrVersion),
    };

    let (path, query, authority) = validate_target(buf, path_start_off, path_end_off, method)?;
    let next_off = unsafe { next_ptr.offset_from(base) as usize };
    Ok(LineParse::Complete {
        method,
        target: span(path_start_off, path_end_off),
        path,
        query,
        authority,
        version,
        next_off,
    })
}

/// Core scalar request parser (fallback on non-`x86_64` and `< 16`-byte inputs).
#[inline]
unsafe fn parse_request_scalar(
    buf: &[u8],
    sink: &mut SpanSink<'_>,
) -> Result<ParseStatus<ParsedHead>, HttpStatus> {
    let line_limit = buf.len().min(REQUEST_LINE_SIZE);
    let (method, target, path, query, authority, version, next_off) =
        match unsafe { parse_request_line_scalar(&buf[..line_limit])? } {
            LineParse::Complete {
                method,
                target,
                path,
                query,
                authority,
                version,
                next_off,
            } => (method, target, path, query, authority, version, next_off),
            LineParse::PartialMethod | LineParse::PartialTargetOrVersion => {
                return Ok(ParseStatus::Partial);
            }
        };

    let base = buf.as_ptr();
    let next_ptr = unsafe { base.add(next_off) };
    let hdr_end = unsafe { next_ptr.add((buf.len() - next_off).min(REQUEST_HEADER_SIZE)) };

    match unsafe { parse_headers_scalar(base, next_ptr, hdr_end, sink)? } {
        ParseStatus::Complete((headers_len, final_ptr)) => {
            let consumed = unsafe { final_ptr.offset_from(base) as usize };
            Ok(ParseStatus::Complete(ParsedHead {
                method,
                target,
                path,
                query,
                authority,
                version,
                headers_len,
                consumed,
            }))
        }
        ParseStatus::Partial => Ok(ParseStatus::Partial),
    }
}

#[inline(always)]
unsafe fn dispatch_parse(
    buf: &[u8],
    sink: &mut SpanSink<'_>,
) -> Result<ParseStatus<ParsedHead>, HttpStatus> {
    #[cfg(target_arch = "x86_64")]
    {
        if buf.len() >= 32 {
            return match cpu_tier::get() {
                cpu_tier::AVX512 => unsafe { super::simd::parse_request_avx512(buf, sink) },
                cpu_tier::AVX2 => unsafe { super::simd::parse_request_avx2(buf, sink) },
                _ => unsafe { super::simd::parse_request_sse2(buf, sink) },
            };
        }
        if buf.len() >= 16 {
            return unsafe { super::simd::parse_request_sse2(buf, sink) };
        }
    }
    unsafe { parse_request_scalar(buf, sink) }
}

#[inline(always)]
unsafe fn dispatch_parse_headers(
    base: *const u8,
    ptr: *const u8,
    end: *const u8,
    sink: &mut SpanSink<'_>,
) -> Result<ParseStatus<(usize, *const u8)>, HttpStatus> {
    #[cfg(target_arch = "x86_64")]
    {
        let rem = unsafe { end.offset_from(ptr) as usize };
        if rem >= 32 {
            return match cpu_tier::get() {
                cpu_tier::AVX512 => unsafe {
                    super::simd::parse_headers_avx512_from(base, ptr, end, sink)
                },
                cpu_tier::AVX2 => unsafe {
                    super::simd::parse_headers_avx2_from(base, ptr, end, sink)
                },
                _ => unsafe { super::simd::parse_headers_sse2_from(base, ptr, end, sink) },
            };
        }
        if rem >= 16 {
            return unsafe { super::simd::parse_headers_sse2_from(base, ptr, end, sink) };
        }
    }
    unsafe { parse_headers_scalar(base, ptr, end, sink) }
}

/// Find the offset immediately after the next `\r\n` starting from byte `from`, rejecting bare `\n`.
#[allow(clippy::result_unit_err)]
fn find_next_crlf(data: &[u8], from: usize) -> Result<Option<usize>, ()> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;

    if from >= data.len() {
        return Ok(None);
    }
    let mut lf = None;
    let mut j = from;
    let (chunks, rem) = data[from..].as_chunks::<8>();
    for chunk in chunks {
        let v = u64::from_le_bytes(*chunk);
        let x = v ^ 0x0A0A_0A0A_0A0A_0A0A;
        let m = x.wrapping_sub(LO) & !x & HI;
        if m != 0 {
            lf = Some(j + (m.trailing_zeros() >> 3) as usize);
            break;
        }
        j += 8;
    }
    let lf = match lf {
        Some(pos) => pos,
        None => match rem.iter().position(|&b| b == b'\n') {
            Some(p) => j + p,
            None => return Ok(None),
        },
    };
    if lf == 0 || data[lf - 1] != b'\r' {
        return Err(());
    }
    Ok(Some(lf + 1))
}

/// Find the end of the HTTP head (`\r\n\r\n`) starting from byte `from`, rejecting bare `\n`.
///
/// Used only on fragmented heads (`scanned > 0`) and on the cold error classification path.
#[allow(clippy::result_unit_err)]
pub(crate) fn find_head_end(data: &[u8], from: usize) -> Result<Option<usize>, ()> {
    let mut i = from;
    while let Some(next) = find_next_crlf(data, i)? {
        if next >= 4 && data[next - 4] == b'\r' && data[next - 3] == b'\n' {
            return Ok(Some(next));
        }
        i = next;
    }
    Ok(None)
}

/// Validate a complete `\r\n`-terminated request line (`<= REQUEST_LINE_SIZE`).
#[cold]
#[inline(never)]
fn validate_request_line(line: &[u8]) -> Result<(), HttpStatus> {
    match unsafe { parse_request_line_scalar(line)? } {
        LineParse::Complete { next_off, .. } if next_off == line.len() => Ok(()),
        _ => Err(HttpStatus::BadRequest),
    }
}

/// Classify an oversized request line that did not terminate with `\r\n` within `REQUEST_LINE_SIZE`.
#[cold]
#[inline(never)]
fn classify_oversized_request_line(prefix: &[u8]) -> HttpStatus {
    match unsafe { parse_request_line_scalar(prefix) } {
        Err(status) => status,
        Ok(LineParse::PartialMethod) => HttpStatus::NotImplemented,
        Ok(LineParse::PartialTargetOrVersion) => HttpStatus::UriTooLong,
        Ok(LineParse::Complete { .. }) => HttpStatus::BadRequest,
    }
}

/// Advance two-stage head framing from `(line_len, scanned)`:
/// 1. Request line up to `REQUEST_LINE_SIZE`, validated immediately on `\r\n` or cap.
/// 2. Header section up to `REQUEST_HEADER_SIZE`, starting at `line_len`.
#[cold]
#[inline(never)]
fn advance_head_framing(
    data: &[u8],
    line_len: &mut usize,
    scanned: &mut usize,
) -> Result<Option<usize>, HttpStatus> {
    if *line_len == 0 {
        let line_limit = data.len().min(REQUEST_LINE_SIZE);
        match find_next_crlf(&data[..line_limit], *scanned) {
            Err(()) => return Err(HttpStatus::BadRequest),
            Ok(None) => {
                if data.len() >= REQUEST_LINE_SIZE {
                    return Err(classify_oversized_request_line(&data[..REQUEST_LINE_SIZE]));
                }
                *scanned = line_limit;
                return Ok(None);
            }
            Ok(Some(end)) => {
                validate_request_line(&data[..end])?;
                *line_len = end;
                *scanned = end;
            }
        }
    }

    let head_cap = *line_len + REQUEST_HEADER_SIZE;
    let scan_limit = data.len().min(head_cap);
    match find_head_end(&data[..scan_limit], *scanned) {
        Err(()) => Err(HttpStatus::BadRequest),
        Ok(None) => {
            if data.len() >= head_cap {
                Err(HttpStatus::RequestHeaderFieldsTooLarge)
            } else {
                *scanned = scan_limit;
                Ok(None)
            }
        }
        Ok(Some(head_len)) => Ok(Some(head_len)),
    }
}

/// Cold classification path for `Head::parse_bounded` on partial or syntactically failed heads.
#[cold]
#[inline(never)]
fn classify_cold(data: &[u8], err: Option<HttpStatus>) -> Result<HeadScan, HttpStatus> {
    let mut line_len = 0;
    let mut scanned = 0;
    match advance_head_framing(data, &mut line_len, &mut scanned)? {
        Some(_) => Err(err.unwrap_or(HttpStatus::BadRequest)),
        None => Ok(HeadScan::Incomplete { line_len, scanned }),
    }
}

/// Parsed request head. Lives inside [`super::Conn`] and is reused for every request:
/// no per-request initialization of the header table, no heap allocation.
pub struct Head {
    pub method: Method,
    /// HTTP/1.`minor` (`0` or `1`)
    pub minor: u8,
    pub target: Span,
    pub path: Span,
    pub query: Span,
    /// Authority from an RFC 9112 §3.2.2 `absolute-form` target, if present.
    pub authority: Option<Span>,
    pub keep_alive: bool,
    pub expect_100_continue: bool,
    pub body: Body,
    pub host: Option<Span>,
    len: usize,
    hdrs: [MaybeUninit<(Span, Span)>; MAX_REQUEST_HEADERS],
}

impl Default for Head {
    #[inline]
    fn default() -> Self {
        Head::new()
    }
}

impl Head {
    /// Creates an empty [`Head`] without zero-initializing the backing header span table.
    #[inline]
    pub const fn new() -> Head {
        Head {
            method: Method::Get,
            minor: 1,
            target: Span { start: 0, end: 0 },
            path: Span { start: 0, end: 0 },
            query: Span { start: 0, end: 0 },
            authority: None,
            keep_alive: true,
            expect_100_continue: false,
            body: Body::None,
            host: None,
            len: 0,
            hdrs: [const { MaybeUninit::uninit() }; MAX_REQUEST_HEADERS],
        }
    }

    #[inline]
    pub fn header_count(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn header_spans(&self) -> &[(Span, Span)] {
        // SAFETY: `self.hdrs[..self.len]` are initialized by `SpanSink::write_header`
        // and `self.len <= MAX_REQUEST_HEADERS`.
        unsafe { std::slice::from_raw_parts(self.hdrs.as_ptr().cast(), self.len) }
    }

    /// Parse a complete HTTP/1.x request head.
    ///
    /// `b` must be exactly the head, including the final `\r\n\r\n`.
    #[inline]
    pub fn parse(&mut self, b: &[u8]) -> Result<(), HttpStatus> {
        match self.parse_bounded(b)? {
            HeadScan::Complete(len) if len == b.len() => Ok(()),
            _ => Err(HttpStatus::BadRequest),
        }
    }

    /// Parse a complete HTTP/1.x request head from the leading prefix of `b`.
    ///
    /// Stops at the terminating `\r\n\r\n` and returns the head length in bytes,
    /// leaving any trailing body or pipelined bytes untouched.
    #[inline]
    pub fn parse_prefix(&mut self, b: &[u8]) -> Result<usize, HttpStatus> {
        match self.parse_bounded(b)? {
            HeadScan::Complete(len) => Ok(len),
            HeadScan::Incomplete { .. } => Err(HttpStatus::BadRequest),
        }
    }

    /// Single-pass bounded head parse enforcing `REQUEST_LINE_SIZE` on the request line first
    /// and `REQUEST_HEADER_SIZE` strictly on the header section.
    #[inline]
    pub(crate) fn parse_bounded(&mut self, data: &[u8]) -> Result<HeadScan, HttpStatus> {
        let mut sink = SpanSink::new(&mut self.hdrs);
        match unsafe { dispatch_parse(data, &mut sink) } {
            Ok(ParseStatus::Complete(parsed)) => {
                self.finalize_parsed(data, parsed).map(HeadScan::Complete)
            }
            Ok(ParseStatus::Partial) => classify_cold(data, None),
            Err(status) => classify_cold(data, Some(status)),
        }
    }

    /// Resumable head parse for connections whose head arrived across multiple reads.
    #[cold]
    #[inline(never)]
    pub(crate) fn parse_fragmented(
        &mut self,
        data: &[u8],
        line_len: &mut usize,
        scanned: &mut usize,
    ) -> Result<Option<usize>, HttpStatus> {
        let Some(head_len) = advance_head_framing(data, line_len, scanned)? else {
            return Ok(None);
        };
        self.parse(&data[..head_len])?;
        Ok(Some(head_len))
    }

    #[inline]
    fn finalize_parsed(&mut self, b: &[u8], parsed: ParsedHead) -> Result<usize, HttpStatus> {
        // Clear previous header count before validating so a failed parse never leaves
        // `self.header_spans()` referencing spans from an earlier buffer.
        self.len = 0;

        let minor = parsed.version;
        // Only what framing and RFC 9112 semantics need is interpreted eagerly; switch on length first.
        let mut host: Option<Span> = None;
        let mut expect_100_continue = false;
        let mut content_length: Option<usize> = None;
        let mut saw_te = false;
        let mut chunked = false;
        let (mut close, mut ka) = (false, false);

        // SAFETY: `dispatch_parse` guarantees `parsed.headers_len <= MAX_REQUEST_HEADERS` and
        // every initialized slot holds in-bounds `Span`s into `b`.
        let spans = unsafe {
            std::slice::from_raw_parts(
                self.hdrs.as_ptr().cast::<(Span, Span)>(),
                parsed.headers_len,
            )
        };
        for &(n_span, v_span) in spans {
            match n_span.len() {
                4 if unsafe { n_span.of_unchecked(b) }.eq_ignore_ascii_case(b"host") => {
                    let val = unsafe { v_span.of_unchecked(b) };
                    if host.is_some() || !semantics::is_valid_host_bytes(val) {
                        return Err(HttpStatus::BadRequest);
                    }
                    host = Some(v_span);
                }
                6 if unsafe { n_span.of_unchecked(b) }.eq_ignore_ascii_case(b"expect") => {
                    let val = unsafe { v_span.of_unchecked(b) };
                    parse_expect(minor, val, &mut expect_100_continue)?;
                }
                10 if unsafe { n_span.of_unchecked(b) }.eq_ignore_ascii_case(b"connection") => {
                    let val = unsafe { v_span.of_unchecked(b) };
                    if val.eq_ignore_ascii_case(b"keep-alive") {
                        ka = true;
                    } else if val.eq_ignore_ascii_case(b"close") {
                        close = true;
                    } else {
                        parse_connection_slow(val, &mut close, &mut ka);
                    }
                }
                14 if unsafe { n_span.of_unchecked(b) }.eq_ignore_ascii_case(b"content-length") => {
                    let val = unsafe { v_span.of_unchecked(b) };
                    let n = parse_decimal(val).ok_or(HttpStatus::BadRequest)?;
                    if content_length.is_some_and(|prev| prev != n) {
                        return Err(HttpStatus::BadRequest);
                    }
                    content_length = Some(n);
                }
                17 if unsafe { n_span.of_unchecked(b) }
                    .eq_ignore_ascii_case(b"transfer-encoding") =>
                {
                    let val = unsafe { v_span.of_unchecked(b) };
                    if minor == 1 && !saw_te && val.eq_ignore_ascii_case(b"chunked") {
                        chunked = true;
                        saw_te = true;
                    } else {
                        parse_transfer_encoding_slow(minor, val, &mut saw_te, &mut chunked)?;
                    }
                }
                _ => {}
            }
        }

        // ── request-smuggling guards and framing (RFC 9112 §6.3) ──
        if saw_te && (!chunked || content_length.is_some() || minor == 0) {
            return Err(HttpStatus::BadRequest);
        }
        if minor == 1 && host.is_none() {
            return Err(HttpStatus::BadRequest);
        }

        // Commit all parsed head fields atomically only after every validation check succeeds.
        self.len = parsed.headers_len;
        self.minor = minor;
        self.method = parsed.method;
        self.target = parsed.target;
        self.path = parsed.path;
        self.query = parsed.query;
        self.authority = parsed.authority;
        // RFC 9112 §3.2.2: absolute-form target authority takes precedence over Host.
        self.host = parsed.authority.or(host);
        self.expect_100_continue = expect_100_continue;
        self.keep_alive = if minor == 1 { !close } else { ka && !close };
        self.body = if chunked {
            Body::Chunked
        } else if let Some(n) = content_length {
            Body::Length(n)
        } else {
            Body::None
        };

        Ok(parsed.consumed)
    }

    #[cfg(test)]
    pub(crate) fn parse_with_backend_for_test(
        &mut self,
        b: &[u8],
        backend: TestBackend,
    ) -> Result<Option<usize>, HttpStatus> {
        let mut sink = SpanSink::new(&mut self.hdrs);
        let res = match backend {
            TestBackend::Scalar => unsafe { parse_request_scalar(b, &mut sink) },
            #[cfg(target_arch = "x86_64")]
            TestBackend::Sse2 => unsafe { super::simd::parse_request_sse2(b, &mut sink) },
            #[cfg(target_arch = "x86_64")]
            TestBackend::Avx2 => unsafe { super::simd::parse_request_avx2(b, &mut sink) },
            #[cfg(target_arch = "x86_64")]
            TestBackend::Avx512 => unsafe { super::simd::parse_request_avx512(b, &mut sink) },
        };
        let parsed = match res? {
            ParseStatus::Complete(p) => p,
            ParseStatus::Partial => return Ok(None),
        };
        self.finalize_parsed(b, parsed).map(Some)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum TestBackend {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    #[cfg(target_arch = "x86_64")]
    Avx2,
    #[cfg(target_arch = "x86_64")]
    Avx512,
}

#[inline(always)]
pub(crate) fn validate_target(
    b: &[u8],
    t0: usize,
    t1: usize,
    method: Method,
) -> Result<(Span, Span, Option<Span>), HttpStatus> {
    debug_assert!(t0 < t1 && t1 <= b.len());
    // SAFETY: Callers guarantee non-empty in-bounds target offsets `[t0..t1)` inside `b`.
    if unsafe { *b.get_unchecked(t0) } == b'/' {
        let (path, query) = validate_origin_target(b, t0, t1)?;
        Ok((path, query, None))
    } else {
        validate_non_origin_target(b, t0, t1, method)
    }
}

#[inline]
fn validate_origin_target(b: &[u8], t0: usize, t1: usize) -> Result<(Span, Span), HttpStatus> {
    debug_assert!(t0 < t1 && t1 <= b.len() && b[t0] == b'/');
    if t1 - t0 == 1 {
        return Ok((span(t0, t1), Span::default()));
    }
    // SAFETY: Caller verified `b[t0] == b'/'` and `t0 < t1 <= b.len()`.
    let target = unsafe { b.get_unchecked(t0..t1) };
    let mut i = 1usize;
    let mut question_pos: Option<usize> = None;
    while i < target.len() {
        match ORIGIN_CLASS[target[i] as usize] {
            0 => i += 1,
            1 => {
                if question_pos.is_none() {
                    question_pos = Some(i);
                }
                i += 1;
            }
            2 => {
                if i + 2 >= target.len()
                    || !target[i + 1].is_ascii_hexdigit()
                    || !target[i + 2].is_ascii_hexdigit()
                {
                    return Err(HttpStatus::BadRequest);
                }
                i += 3;
            }
            _ => return Err(HttpStatus::BadRequest),
        }
    }
    Ok(match question_pos {
        Some(q) => (span(t0, t0 + q), span(t0 + q + 1, t1)),
        None => (span(t0, t1), Span::default()),
    })
}

/// Validate non-origin RFC 9112 §3.2 `request-target` forms (`*`, `absolute-form`),
/// returning `(path_span, query_span, authority_span)`.
#[cold]
#[inline(never)]
fn validate_non_origin_target(
    b: &[u8],
    t0: usize,
    t1: usize,
    method: Method,
) -> Result<(Span, Span, Option<Span>), HttpStatus> {
    let target = &b[t0..t1];

    if target == b"*" {
        return if method == Method::Options {
            Ok((span(t0, t1), Span::default(), None))
        } else {
            Err(HttpStatus::MethodNotAllowed)
        };
    }

    let mut question_pos: Option<usize> = None;
    let mut scheme_sep: Option<usize> = None;
    let mut i = 0usize;

    while i < target.len() {
        let c = target[i];
        if !semantics::is_valid_uri_byte(c) {
            return Err(HttpStatus::BadRequest);
        }
        if c == b'%' {
            if i + 2 >= target.len()
                || !target[i + 1].is_ascii_hexdigit()
                || !target[i + 2].is_ascii_hexdigit()
            {
                return Err(HttpStatus::BadRequest);
            }
            i += 3;
            continue;
        }
        if c == b'?' && question_pos.is_none() {
            question_pos = Some(i);
        } else if c == b':'
            && scheme_sep.is_none()
            && question_pos.is_none()
            && i + 2 < target.len()
            && target[i + 1] == b'/'
            && target[i + 2] == b'/'
        {
            scheme_sep = Some(i);
        }
        i += 1;
    }

    if let Some(colon) = scheme_sep {
        if !semantics::is_valid_scheme(&target[..colon]) {
            return Err(HttpStatus::BadRequest);
        }

        let after_scheme_start = colon + 3;
        let query_end = question_pos.unwrap_or(target.len());
        if after_scheme_start >= query_end {
            return Err(HttpStatus::BadRequest);
        }

        let after_scheme = &target[after_scheme_start..query_end];
        let (authority, authority_span, path_span) =
            match after_scheme.iter().position(|&c| c == b'/') {
                Some(slash) => (
                    &after_scheme[..slash],
                    span(t0 + after_scheme_start, t0 + after_scheme_start + slash),
                    span(t0 + after_scheme_start + slash, t0 + query_end),
                ),
                None => (
                    after_scheme,
                    span(t0 + after_scheme_start, t0 + query_end),
                    // Points to the first `/` in `://`, yielding `b"/"` without allocation.
                    span(t0 + colon + 1, t0 + colon + 2),
                ),
            };

        if !semantics::is_valid_host_bytes(authority) {
            return Err(HttpStatus::BadRequest);
        }

        let query_span = match question_pos {
            Some(q) => span(t0 + q + 1, t1),
            None => Span::default(),
        };
        return Ok((path_span, query_span, Some(authority_span)));
    }

    Err(HttpStatus::BadRequest)
}

#[cold]
#[inline(never)]
fn parse_expect(minor: u8, val: &[u8], expect_100_continue: &mut bool) -> Result<(), HttpStatus> {
    if val.eq_ignore_ascii_case(b"100-continue") {
        if minor == 1 {
            *expect_100_continue = true;
        }
        Ok(())
    } else {
        Err(HttpStatus::ExpectationFailed)
    }
}

#[cold]
#[inline(never)]
fn parse_connection_slow(val: &[u8], close: &mut bool, ka: &mut bool) {
    for tok in val.split(|&c| c == b',') {
        let t = trim_ows(tok);
        if t.eq_ignore_ascii_case(b"close") {
            *close = true;
        } else if t.eq_ignore_ascii_case(b"keep-alive") {
            *ka = true;
        }
    }
}

#[cold]
#[inline(never)]
fn parse_transfer_encoding_slow(
    minor: u8,
    val: &[u8],
    saw_te: &mut bool,
    chunked: &mut bool,
) -> Result<(), HttpStatus> {
    if minor == 0 || val.is_empty() {
        return Err(HttpStatus::BadRequest);
    }
    for part in val.split(|&c| c == b',') {
        let coding = trim_ows(part);
        if coding.is_empty() || !coding.iter().all(|&c| TOKEN_MAP[c as usize] != 0) {
            return Err(HttpStatus::BadRequest);
        }
        if *chunked {
            return Err(HttpStatus::BadRequest);
        }
        if coding.eq_ignore_ascii_case(b"chunked") {
            *chunked = true;
        } else if coding.eq_ignore_ascii_case(b"identity") {
            return Err(HttpStatus::BadRequest);
        } else {
            return Err(HttpStatus::NotImplemented);
        }
    }
    *saw_te = true;
    Ok(())
}

#[inline]
fn parse_decimal(v: &[u8]) -> Option<usize> {
    if v.is_empty() {
        return None;
    }
    let mut n: usize = 0;
    for &c in v {
        let d = c.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(d as usize)?;
    }
    Some(n)
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}
