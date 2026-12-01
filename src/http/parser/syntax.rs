//! RFC 9110 / RFC 9112 byte lookup tables and syntactic validators.

/// RFC 9110 §5.6.2 `tchar` lookup table (1 = valid tchar, 0 = invalid).
pub(crate) const TOKEN_MAP: [u8; 256] = const {
    let mut map = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        if matches!(
            b,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_'
                | b'`' | b'|' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
        ) {
            map[i] = 1;
        }
        i += 1;
    }
    map
};

/// Returns `true` if `bytes` is a non-empty RFC 9110 `token` (`1*tchar`).
#[inline]
pub(crate) const fn is_valid_token(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if TOKEN_MAP[bytes[i] as usize] == 0 {
            return false;
        }
        i += 1;
    }
    true
}

/// 256-entry lookup table for visible US-ASCII bytes permitted in wire `request-target` (no `#`).
const URI_BYTE_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut b = 0usize;
    while b < 256 {
        let ch = b as u8;
        lut[b] = ch >= 0x21
            && ch <= 0x7E
            && !matches!(
                ch,
                b'#' | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'\\' | b'^' | b'`'
            );
        b += 1;
    }
    lut
};

/// 256-entry lookup table for RFC 3986 `unreserved / sub-delims` characters permitted
/// directly inside a `reg-name` host (excluding `%`, `:`, `[`, `]`).
const HOST_PLAIN_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut b = 0usize;
    while b < 256 {
        let ch = b as u8;
        lut[b] = ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        b += 1;
    }
    lut
};

/// 256-entry lookup table for bytes permitted inside an IPv6 address literal (`HEXDIG`, `:`, `.`).
const IPV6_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut b = 0usize;
    while b < 256 {
        let ch = b as u8;
        lut[b] = ch.is_ascii_hexdigit() || ch == b':' || ch == b'.';
        b += 1;
    }
    lut
};

#[inline]
pub(crate) const fn is_valid_uri_byte(b: u8) -> bool {
    URI_BYTE_LUT[b as usize]
}

#[inline]
pub(crate) fn is_valid_scheme(scheme: &[u8]) -> bool {
    let Some((&first, rest)) = scheme.split_first() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && rest
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Validate a `Host` / `:authority` byte slice in a single pass (`uri-host [ ":" port ]`).
///
/// Handles both plain `reg-name` and `reg-name:port` inline on the hot path, deferring only
/// percent-encoded hostnames and bracketed IP-literals to [`validate_host_slow`].
#[inline]
pub(crate) fn is_valid_host_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0usize;
    while i < bytes.len() && HOST_PLAIN_LUT[bytes[i] as usize] {
        i += 1;
    }
    if i == bytes.len() {
        return true;
    }
    if bytes[i] == b':' {
        return i > 0 && parse_valid_port(&bytes[i + 1..]).is_some();
    }
    validate_host_slow(bytes, i)
}

/// Validate an RFC 9112 §3.2.3 `authority-form` target (`uri-host ":" port`).
#[inline]
pub(crate) fn is_valid_authority_bytes(bytes: &[u8]) -> bool {
    if !is_valid_host_bytes(bytes) {
        return false;
    }
    if bytes.starts_with(b"[") {
        let Some(close) = bytes.iter().position(|&b| b == b']') else {
            return false;
        };
        bytes.get(close + 1) == Some(&b':')
    } else {
        bytes.contains(&b':')
    }
}

#[cold]
#[inline(never)]
fn validate_host_slow(bytes: &[u8], mut i: usize) -> bool {
    if i == 0 && bytes[0] == b'[' {
        let Some(close) = bytes[1..].iter().position(|&b| b == b']').map(|p| p + 1) else {
            return false;
        };
        let literal = &bytes[1..close];
        if !is_valid_ip_literal(literal) {
            return false;
        }
        let rest = &bytes[close + 1..];
        if rest.is_empty() {
            return true;
        }
        return rest[0] == b':' && parse_valid_port(&rest[1..]).is_some();
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b == b':' {
            return i > 0 && parse_valid_port(&bytes[i + 1..]).is_some();
        }
        if b == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return false;
            }
            i += 3;
            continue;
        }
        if !HOST_PLAIN_LUT[b as usize] {
            return false;
        }
        i += 1;
    }

    true
}

/// Validate RFC 3986 §3.2.2 `IP-literal` interior (`IPv6address / IPvFuture`).
fn is_valid_ip_literal(literal: &[u8]) -> bool {
    if literal.is_empty() {
        return false;
    }
    if matches!(literal[0], b'v' | b'V') {
        // IPvFuture = "v" 1*HEXDIG "." 1*( unreserved / sub-delims / ":" )
        let Some(dot) = literal[1..].iter().position(|&b| b == b'.').map(|p| p + 1) else {
            return false;
        };
        let ver = &literal[1..dot];
        let body = &literal[dot + 1..];
        return !ver.is_empty()
            && ver.iter().all(u8::is_ascii_hexdigit)
            && !body.is_empty()
            && body
                .iter()
                .all(|&b| HOST_PLAIN_LUT[b as usize] || b == b':');
    }
    // IPv6 address literal: must contain at least one `:` and only `HEXDIG`, `:`, `.`.
    let mut has_colon = false;
    for &b in literal {
        if !IPV6_LUT[b as usize] {
            return false;
        }
        if b == b':' {
            has_colon = true;
        }
    }
    has_colon
}

/// Validate and parse a canonical TCP port (`1..=65535`, no leading zeros).
#[inline]
fn parse_valid_port(port: &[u8]) -> Option<u16> {
    if port.is_empty() || port.len() > 5 || port[0] == b'0' {
        return None;
    }

    let mut val = 0u32;
    for &b in port {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + u32::from(b - b'0');
    }

    u16::try_from(val).ok()
}

/// Returns true if `name` is forbidden in trailer fields per RFC 9110 §6.5.1 / RFC 9112 §7.1.2.
#[inline]
pub(crate) fn is_forbidden_trailer(name: &[u8]) -> bool {
    match name.len() {
        2 => name.eq_ignore_ascii_case(b"te"),
        3 => name.eq_ignore_ascii_case(b"age"),
        4 => {
            name.eq_ignore_ascii_case(b"host")
                || name.eq_ignore_ascii_case(b"date")
                || name.eq_ignore_ascii_case(b"vary")
        }
        5 => name.eq_ignore_ascii_case(b"range"),
        6 => {
            name.eq_ignore_ascii_case(b"cookie")
                || name.eq_ignore_ascii_case(b"expect")
                || name.eq_ignore_ascii_case(b"pragma")
        }
        7 => {
            name.eq_ignore_ascii_case(b"trailer")
                || name.eq_ignore_ascii_case(b"upgrade")
                || name.eq_ignore_ascii_case(b"warning")
                || name.eq_ignore_ascii_case(b"expires")
        }
        8 => {
            name.eq_ignore_ascii_case(b"location")
                || name.eq_ignore_ascii_case(b"if-match")
                || name.eq_ignore_ascii_case(b"if-range")
        }
        10 => {
            name.eq_ignore_ascii_case(b"set-cookie")
                || name.eq_ignore_ascii_case(b"connection")
                || name.eq_ignore_ascii_case(b"keep-alive")
        }
        11 => name.eq_ignore_ascii_case(b"retry-after"),
        12 => {
            name.eq_ignore_ascii_case(b"content-type") || name.eq_ignore_ascii_case(b"max-forwards")
        }
        13 => {
            name.eq_ignore_ascii_case(b"authorization")
                || name.eq_ignore_ascii_case(b"cache-control")
                || name.eq_ignore_ascii_case(b"content-range")
                || name.eq_ignore_ascii_case(b"if-none-match")
        }
        14 => name.eq_ignore_ascii_case(b"content-length"),
        16 => {
            name.eq_ignore_ascii_case(b"content-encoding")
                || name.eq_ignore_ascii_case(b"www-authenticate")
                || name.eq_ignore_ascii_case(b"proxy-connection")
        }
        17 => {
            name.eq_ignore_ascii_case(b"transfer-encoding")
                || name.eq_ignore_ascii_case(b"if-modified-since")
        }
        18 => name.eq_ignore_ascii_case(b"proxy-authenticate"),
        19 => {
            name.eq_ignore_ascii_case(b"proxy-authorization")
                || name.eq_ignore_ascii_case(b"if-unmodified-since")
        }
        _ => false,
    }
}
