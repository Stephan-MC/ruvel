//! In-place and slice-backed HTTP/1.1 `Transfer-Encoding: chunked` decoder
//! powered by a `HEX_LUT` + 16-hex-digit + SWAR chunk-size scanner with full
//! RFC 9112 §7.1.1 chunk-extension and §7.1.2 trailer validation.

#![forbid(unsafe_code)]

use core::mem::MaybeUninit;

use crate::constants::MAX_REQUEST_BODY_SIZE;
use crate::http::Status as HttpStatus;
use crate::http::parser::semantics;

use super::head::{ParseStatus, Span, TOKEN_MAP, parse_headers_only};

pub(crate) const MAX_CHUNK_LINE: usize = 1024;
pub(crate) const MAX_CHUNK_EXT_BYTES: usize = 1024;
pub(crate) const MAX_TRAILER: usize = 8 * 1024;
const MAX_TRAILER_HEADERS: usize = 32;
const INLINE_CHUNK_SPANS: usize = 16;

const HEX_LUT: [u8; 256] = const {
    let mut lut = [0xFFu8; 256];
    let mut b = b'0';
    while b <= b'9' {
        lut[b as usize] = b - b'0';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'f' {
        lut[b as usize] = b - b'a' + 10;
        b += 1;
    }
    let mut b = b'A';
    while b <= b'F' {
        lut[b as usize] = b - b'A' + 10;
        b += 1;
    }
    lut
};

#[derive(Clone, Copy, Debug)]
enum CState {
    Size,
    Data(usize),
    DataCr,
    DataLf,
    Trailer,
    Done,
}

/// Decodes `Transfer-Encoding: chunked` inside the receive buffer. Decoded bytes are
/// written at `w`, raw bytes are read at `r >= w`; after each call the gap is squeezed
/// shut, so the body is contiguous and whatever follows it (a pipelined request)
/// directly follows the body.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dechunker {
    st: CState,
    pub(crate) w: usize,
    remaining_body_budget: u64,
}

impl Dechunker {
    pub(crate) fn new() -> Self {
        Dechunker {
            st: CState::Size,
            w: 0,
            remaining_body_budget: MAX_REQUEST_BODY_SIZE as u64,
        }
    }

    /// `data` = raw bytes from the start of the body region (`data[..self.w]` is already
    /// decoded payload; `data[self.w..]` is unconsumed wire data).
    /// Returns `(done, new_data_len)`.
    #[inline]
    pub(crate) fn advance(&mut self, data: &mut [u8]) -> Result<(bool, usize), HttpStatus> {
        let total = data.len();
        let mut w = self.w;
        let mut r = w;

        let done = loop {
            match self.st {
                CState::Size => match parse_chunk_size(&data[r..])? {
                    ParseStatus::Partial => break false,
                    ParseStatus::Complete((consumed, 0)) => {
                        r += consumed;
                        if data[r..].starts_with(b"\r\n") {
                            r += 2;
                            self.st = CState::Done;
                            break true;
                        }
                        self.st = CState::Trailer;
                    }
                    ParseStatus::Complete((consumed, chunk_len)) => {
                        if chunk_len > self.remaining_body_budget {
                            return Err(HttpStatus::PayloadTooLarge);
                        }
                        self.remaining_body_budget -= chunk_len;
                        r += consumed;
                        let avail = total - r;
                        if avail >= 2 && ((avail - 2) as u64) >= chunk_len {
                            let clen = chunk_len as usize;
                            let data_end = r + clen;
                            if data[data_end..].starts_with(b"\r\n") {
                                if w != r {
                                    data.copy_within(r..data_end, w);
                                }
                                w += clen;
                                r = data_end + 2;
                                continue;
                            }
                            return Err(HttpStatus::BadRequest);
                        }
                        self.st = CState::Data(chunk_len as usize);
                    }
                },
                CState::Data(rem) => {
                    let avail = total - r;
                    if avail == 0 {
                        break false;
                    }
                    let take = avail.min(rem);
                    if w != r {
                        data.copy_within(r..r + take, w);
                    }
                    r += take;
                    w += take;
                    let new_rem = rem - take;
                    if new_rem == 0 {
                        if total - r >= 2 {
                            if data[r..].starts_with(b"\r\n") {
                                r += 2;
                                self.st = CState::Size;
                            } else {
                                return Err(HttpStatus::BadRequest);
                            }
                        } else {
                            self.st = CState::DataCr;
                        }
                    } else {
                        self.st = CState::Data(new_rem);
                        break false;
                    }
                }
                CState::DataCr => {
                    if r >= total {
                        break false;
                    }
                    if data[r] != b'\r' {
                        return Err(HttpStatus::BadRequest);
                    }
                    r += 1;
                    self.st = CState::DataLf;
                }
                CState::DataLf => {
                    if r >= total {
                        break false;
                    }
                    if data[r] != b'\n' {
                        return Err(HttpStatus::BadRequest);
                    }
                    r += 1;
                    self.st = CState::Size;
                }
                CState::Trailer => match parse_trailer_section(&data[r..])? {
                    ParseStatus::Complete(consumed) => {
                        r += consumed;
                        self.st = CState::Done;
                        break true;
                    }
                    ParseStatus::Partial => break false,
                },
                CState::Done => break true,
            }
        };

        // Squeeze out consumed framing bytes so decoded payload sits contiguously in `..w`
        // followed directly by any remaining partial chunk or pipelined request bytes.
        if w != r {
            data.copy_within(r..total, w);
        }
        self.w = w;
        Ok((done, w + (total - r)))
    }
}

/// Decode a chunked body from an immutable slice without allocating on `Ok(None)` (incomplete).
/// Returns `Ok(Some((decoded_body, wire_bytes_consumed)))` when complete.
#[cold]
#[inline(never)]
pub(crate) fn decode_chunked_slice(src: &[u8]) -> Result<Option<(Vec<u8>, usize)>, HttpStatus> {
    let mut pos = 0usize;
    let mut decoded_len = 0usize;
    let mut remaining_budget = MAX_REQUEST_BODY_SIZE as u64;
    let mut chunk_count = 0usize;
    let mut spans = [(0usize, 0usize); INLINE_CHUNK_SPANS];
    let len = src.len();

    let wire_consumed = loop {
        let (line_consumed, chunk_len) = match parse_chunk_size(&src[pos..])? {
            ParseStatus::Complete(v) => v,
            ParseStatus::Partial => return Ok(None),
        };
        let data_start = pos + line_consumed;

        if chunk_len == 0 {
            match parse_trailer_section(&src[data_start..])? {
                ParseStatus::Complete(consumed) => break data_start + consumed,
                ParseStatus::Partial => return Ok(None),
            }
        }

        if chunk_len > remaining_budget {
            return Err(HttpStatus::PayloadTooLarge);
        }
        remaining_budget -= chunk_len;

        let clen = chunk_len as usize;
        let avail = len - data_start;
        if avail < 2 || avail - 2 < clen {
            // Reject missing/corrupt `\r` early if payload already ended before `\r\n`
            if avail > clen && src[data_start + clen] != b'\r' {
                return Err(HttpStatus::BadRequest);
            }
            return Ok(None);
        }
        let data_end = data_start + clen;
        if !src[data_end..].starts_with(b"\r\n") {
            return Err(HttpStatus::BadRequest);
        }

        if chunk_count < INLINE_CHUNK_SPANS {
            spans[chunk_count] = (data_start, data_end);
        }
        chunk_count += 1;
        decoded_len += clen;
        pos = data_end + 2;
    };

    if decoded_len == 0 {
        return Ok(Some((Vec::new(), wire_consumed)));
    }

    let mut out = Vec::with_capacity(decoded_len);
    let cached = chunk_count.min(INLINE_CHUNK_SPANS);
    for &(start, end) in &spans[..cached] {
        out.extend_from_slice(&src[start..end]);
    }
    if chunk_count > INLINE_CHUNK_SPANS {
        let mut spill_pos = spans[INLINE_CHUNK_SPANS - 1].1 + 2;
        while let ParseStatus::Complete((line_consumed, chunk_len)) =
            parse_chunk_size(&src[spill_pos..])?
        {
            if chunk_len == 0 {
                break;
            }
            let data_start = spill_pos + line_consumed;
            let data_end = data_start + chunk_len as usize;
            out.extend_from_slice(&src[data_start..data_end]);
            spill_pos = data_end + 2;
        }
    }

    Ok(Some((out, wire_consumed)))
}

/// Parse the trailing section immediately following a `0 [chunk-ext] \r\n` terminating chunk line.
#[inline]
fn parse_trailer_section(trailer_slice: &[u8]) -> Result<ParseStatus<usize>, HttpStatus> {
    if trailer_slice.starts_with(b"\r\n") {
        return Ok(ParseStatus::Complete(2));
    }
    if trailer_slice.is_empty() {
        return Ok(ParseStatus::Partial);
    }
    if trailer_slice[0] == b'\r' {
        return if trailer_slice.len() < 2 {
            Ok(ParseStatus::Partial)
        } else {
            Err(HttpStatus::BadRequest)
        };
    }

    let cap_slice = &trailer_slice[..trailer_slice.len().min(MAX_TRAILER)];
    let mut storage = [const { MaybeUninit::<(Span, Span)>::uninit() }; MAX_TRAILER_HEADERS];
    match parse_headers_only(cap_slice, &mut storage)? {
        ParseStatus::Complete((trailers, consumed)) => {
            for &(n_span, v_span) in trailers {
                if semantics::is_forbidden_trailer(n_span.of(cap_slice))
                    || std::str::from_utf8(v_span.of(cap_slice)).is_err()
                {
                    return Err(HttpStatus::BadRequest);
                }
            }
            Ok(ParseStatus::Complete(consumed))
        }
        ParseStatus::Partial => {
            if trailer_slice.len() >= MAX_TRAILER {
                Err(HttpStatus::RequestHeaderFieldsTooLarge)
            } else {
                Ok(ParseStatus::Partial)
            }
        }
    }
}

/// Parses one `<1*HEXDIG> [ chunk-ext ] \r\n` chunk-size line using `HEX_LUT` and a 16-digit
/// bound, delegating BWS / extensions / incomplete checks to [`finish_chunk_size_line`].
#[inline]
fn parse_chunk_size(buf: &[u8]) -> Result<ParseStatus<(usize, u64)>, HttpStatus> {
    let Some(&first) = buf.first() else {
        return Ok(ParseStatus::Partial);
    };

    let d0 = HEX_LUT[first as usize];
    if d0 == 0xFF {
        return Err(HttpStatus::BadRequest);
    }
    let mut size: u64 = u64::from(d0);
    let mut i = 1usize;

    let fast_end = buf.len().min(16);
    while i < fast_end {
        let d = HEX_LUT[buf[i] as usize];
        if d < 16 {
            size = (size << 4) | u64::from(d);
            i += 1;
        } else {
            if buf[i..].starts_with(b"\r\n") {
                return Ok(ParseStatus::Complete((i + 2, size)));
            }
            return finish_chunk_size_line(buf, i, size);
        }
    }

    if i == buf.len() {
        return Ok(ParseStatus::Partial);
    }

    if buf[i..].starts_with(b"\r\n") {
        return Ok(ParseStatus::Complete((i + 2, size)));
    }
    finish_chunk_size_line(buf, i, size)
}

#[cold]
#[inline(never)]
fn finish_chunk_size_line(
    buf: &[u8],
    mut i: usize,
    size: u64,
) -> Result<ParseStatus<(usize, u64)>, HttpStatus> {
    let max_end = buf.len().min(MAX_CHUNK_LINE);
    let mut b = buf[i];

    // A 17th hex digit exceeds 64 bits (413 on non-zero overflow, 400 on leading-zero DoS).
    if i == 16 && HEX_LUT[b as usize] < 16 {
        return Err(if size > 0 {
            HttpStatus::PayloadTooLarge
        } else {
            HttpStatus::BadRequest
        });
    }

    // Optional BWS is permitted by RFC 9112 §7.1.1 only before `;`, never directly before `\r\n`.
    if b == b' ' || b == b'\t' {
        i += 1;
        while i < max_end {
            b = buf[i];
            if b != b' ' && b != b'\t' {
                break;
            }
            i += 1;
        }
        if i == max_end {
            return if max_end < buf.len() {
                Err(HttpStatus::BadRequest)
            } else {
                Ok(ParseStatus::Partial)
            };
        }
        if b != b';' {
            return Err(HttpStatus::BadRequest);
        }
    }

    // Optional chunk-extension starting with ';'
    if b == b';' {
        let ext_start = i;
        i += 1;

        const CR_BROADCAST: u64 = 0x0D0D_0D0D_0D0D_0D0D;
        const LF_BROADCAST: u64 = 0x0A0A_0A0A_0A0A_0A0A;
        let (chunks, _) = buf[i..max_end].as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_le_bytes(*chunk);
            let x = word ^ CR_BROADCAST;
            let has_cr = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            let xl = word ^ LF_BROADCAST;
            let has_lf = xl.wrapping_sub(0x0101_0101_0101_0101) & !xl & 0x8080_8080_8080_8080;
            if has_cr != 0 {
                let cr_pos = (has_cr.trailing_zeros() >> 3) as usize;
                if has_lf != 0 && ((has_lf.trailing_zeros() >> 3) as usize) < cr_pos {
                    return Err(HttpStatus::BadRequest);
                }
                i += cr_pos;
                break;
            }
            if has_lf != 0 {
                return Err(HttpStatus::BadRequest);
            }
            i += 8;
        }

        while i < max_end {
            b = buf[i];
            if b == b'\r' {
                break;
            }
            if b == b'\n' {
                return Err(HttpStatus::BadRequest);
            }
            i += 1;
        }
        if i == max_end {
            return if max_end < buf.len() {
                Err(HttpStatus::BadRequest)
            } else {
                Ok(ParseStatus::Partial)
            };
        }

        validate_chunk_extensions(&buf[ext_start..i])?;
        b = buf[i];
    }

    if b == b'\r' {
        let rem = buf.len() - i;
        if rem < 2 {
            return Ok(ParseStatus::Partial);
        }
        if i + 2 > MAX_CHUNK_LINE {
            return Err(HttpStatus::BadRequest);
        }
        if buf[i..].starts_with(b"\r\n") {
            return Ok(ParseStatus::Complete((i + 2, size)));
        }
        return Err(HttpStatus::BadRequest);
    }

    Err(HttpStatus::BadRequest)
}

/// Enforce `chunk-ext = *( BWS ";" BWS chunk-ext-name [ BWS "=" BWS ( token / quoted-string ) ] )`
/// per RFC 9112 §7.1.1 and cap extension bytes at [`MAX_CHUNK_EXT_BYTES`].
#[inline]
fn validate_chunk_extensions(ext: &[u8]) -> Result<(), HttpStatus> {
    if ext.len() > MAX_CHUNK_EXT_BYTES {
        return Err(HttpStatus::BadRequest);
    }
    let mut i = 0usize;
    let n = ext.len();

    while i < n {
        let bws_start = i;
        while i < n && (ext[i] == b' ' || ext[i] == b'\t') {
            i += 1;
        }
        if i == n {
            return if i > bws_start {
                Err(HttpStatus::BadRequest)
            } else {
                Ok(())
            };
        }
        if ext[i] != b';' {
            return Err(HttpStatus::BadRequest);
        }
        i += 1;

        while i < n && (ext[i] == b' ' || ext[i] == b'\t') {
            i += 1;
        }

        let name_start = i;
        while i < n && TOKEN_MAP[ext[i] as usize] != 0 {
            i += 1;
        }
        if i == name_start {
            return Err(HttpStatus::BadRequest);
        }

        let before_bws = i;
        while i < n && (ext[i] == b' ' || ext[i] == b'\t') {
            i += 1;
        }

        if i < n && ext[i] == b'=' {
            i += 1;
            while i < n && (ext[i] == b' ' || ext[i] == b'\t') {
                i += 1;
            }
            if i == n {
                return Err(HttpStatus::BadRequest);
            }
            if ext[i] == b'"' {
                i += 1;
                let mut closed = false;
                while i < n {
                    let c = ext[i];
                    if c == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    } else if c == b'\\' {
                        i += 1;
                        if i == n {
                            return Err(HttpStatus::BadRequest);
                        }
                        let esc = ext[i];
                        if !(esc == b'\t' || (0x20..=0x7E).contains(&esc) || esc >= 0x80) {
                            return Err(HttpStatus::BadRequest);
                        }
                        i += 1;
                    } else if c == b'\t'
                        || c == b' '
                        || c == 0x21
                        || (0x23..=0x5B).contains(&c)
                        || (0x5D..=0x7E).contains(&c)
                        || c >= 0x80
                    {
                        i += 1;
                    } else {
                        return Err(HttpStatus::BadRequest);
                    }
                }
                if !closed {
                    return Err(HttpStatus::BadRequest);
                }
            } else {
                let val_start = i;
                while i < n && TOKEN_MAP[ext[i] as usize] != 0 {
                    i += 1;
                }
                if i == val_start {
                    return Err(HttpStatus::BadRequest);
                }
            }
        } else if i == n && i > before_bws {
            return Err(HttpStatus::BadRequest);
        }
    }

    Ok(())
}
