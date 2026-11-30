const fn const_min(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

const fn const_max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

const fn parse_env_usize(raw: Option<&'static str>, fallback: usize) -> usize {
    match raw {
        Some(val) => match usize::from_str_radix(val, 10) {
            Ok(v) if v > 0 => v,
            _ => fallback,
        },
        None => fallback,
    }
}

const RV_MAX_ROUTE_PARAMS: usize = 4;
/// Maximum number of route parameters per route.
///
/// Configured at compile time via `RV_MAX_ROUTE_PARAMS` (fallback: `4`).
pub const MAX_ROUTE_PARAMS: usize =
    parse_env_usize(option_env!("RV_MAX_ROUTE_PARAMS"), RV_MAX_ROUTE_PARAMS);

const RV_MAX_REQUEST_HEADERS: usize = 64;
/// Maximum number of header fields accepted per HTTP request.
///
/// Configured at compile time via `RV_MAX_REQUEST_HEADERS` (fallback: `64`).
pub const MAX_REQUEST_HEADERS: usize = parse_env_usize(
    option_env!("RV_MAX_REQUEST_HEADERS"),
    RV_MAX_REQUEST_HEADERS,
);

// Upper clamp for each independent head component (`REQUEST_LINE_SIZE` and `REQUEST_HEADER_SIZE`)
// so their combined maximum (`REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE`) statically fits in `u32`
// `Span` offsets without overflow.
const MAX_HEAD_COMPONENT_SIZE: usize = (u32::MAX / 2) as usize;

// Default compile-time fallback for `REQUEST_LINE_SIZE` (8 KiB, matching RFC 9112 §3's 8000-octet recommendation).
const RV_REQUEST_LINE_SIZE: usize = 8 * 1024;
/// Hard cap in bytes for the HTTP request line (`METHOD SP request-target SP HTTP/1.x\r\n`),
/// excluding headers; exceeding returns `501 Not Implemented` (oversized method),
/// `414 URI Too Long` (oversized target), or `400 Bad Request` (malformed syntax).
///
/// Configured at compile time via `RV_REQUEST_LINE_SIZE` (fallback: `8192` / 8 KiB, clamped to `<= u32::MAX / 2`).
pub const REQUEST_LINE_SIZE: usize = const_min(
    parse_env_usize(option_env!("RV_REQUEST_LINE_SIZE"), RV_REQUEST_LINE_SIZE),
    MAX_HEAD_COMPONENT_SIZE,
);

const RV_REQUEST_HEADER_SIZE: usize = 8 * 1024;
/// Hard cap in bytes for the HTTP header section (`*(field-line\r\n)\r\n`), excluding the
/// request line; exceeding returns `431 Request Header Fields Too Large`.
///
/// Configured at compile time via `RV_REQUEST_HEADER_SIZE` (fallback: `8192` / 8 KiB, clamped to `<= u32::MAX / 2`).
pub const REQUEST_HEADER_SIZE: usize = const_min(
    parse_env_usize(
        option_env!("RV_REQUEST_HEADER_SIZE"),
        RV_REQUEST_HEADER_SIZE,
    ),
    MAX_HEAD_COMPONENT_SIZE,
);

const RV_REQUEST_BODY_SIZE: usize = 4 * 1024;
/// Initial eager buffer hint in bytes reserved for the request body before geometric growth.
/// Unlike [`MAX_REQUEST_BODY_SIZE`], this controls eager body pre-allocation rather than the hard 413 cap.
///
/// Configured at compile time via `RV_REQUEST_BODY_SIZE` (fallback: `4096` / 4 KiB, clamped to `<= MAX_REQUEST_BODY_SIZE`).
pub const REQUEST_BODY_SIZE: usize = const_min(
    parse_env_usize(option_env!("RV_REQUEST_BODY_SIZE"), RV_REQUEST_BODY_SIZE),
    MAX_REQUEST_BODY_SIZE,
);

const RV_MAX_REQUEST_BODY_SIZE: usize = 2 * 1024 * 1024;
/// Hard cap in bytes for the decoded HTTP request body; exceeding returns `413 Payload Too Large`.
///
/// Configured at compile time via `RV_MAX_REQUEST_BODY_SIZE` (fallback: `2097152` / 2 MiB).
pub const MAX_REQUEST_BODY_SIZE: usize = parse_env_usize(
    option_env!("RV_MAX_REQUEST_BODY_SIZE"),
    RV_MAX_REQUEST_BODY_SIZE,
);

const RV_REQUEST_BUFFER_SIZE: usize = 4 * 1024;
/// Initial per-connection receive buffer size in bytes; grows as needed up to
/// [`REQUEST_LINE_SIZE`] + [`REQUEST_HEADER_SIZE`] / [`MAX_REQUEST_BODY_SIZE`] and shrinks back when idle.
///
/// Configured at compile time via `RV_REQUEST_BUFFER_SIZE` (fallback: `4096` / 4 KiB, clamped to `256..=max(REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE, 256)`).
pub const REQUEST_BUFFER_SIZE: usize = const_min(
    const_max(
        parse_env_usize(
            option_env!("RV_REQUEST_BUFFER_SIZE"),
            RV_REQUEST_BUFFER_SIZE,
        ),
        256,
    ),
    const_max(REQUEST_LINE_SIZE + REQUEST_HEADER_SIZE, 256),
);

const RV_RESPONSE_BUFFER_SIZE: usize = 4 * 1024;
/// Pre-allocated per-connection response buffer size in bytes.
///
/// Configured at compile time via `RV_RESPONSE_BUFFER_SIZE` (fallback: `4096` / 4 KiB).
pub const RESPONSE_BUFFER_SIZE: usize = parse_env_usize(
    option_env!("RV_RESPONSE_BUFFER_SIZE"),
    RV_RESPONSE_BUFFER_SIZE,
);

// Default compile-time fallback for `KEEP_ALIVE_TIMEOUT_SECS` (5 seconds).
const RV_KEEP_ALIVE_TIMEOUT_SECS: usize = 5;
/// Idle timeout in seconds for keep-alive connections waiting for the next request or
/// stalled mid-request (`0` disables the timeout).
///
/// Configured at compile time via `RV_KEEP_ALIVE_TIMEOUT_SECS` (fallback: `5`).
/// Can also be overridden at runtime via `ApplicationBuilder::keep_alive_timeout` or
/// `Application::set_keep_alive_timeout`.
pub const KEEP_ALIVE_TIMEOUT_SECS: usize = match option_env!("RV_KEEP_ALIVE_TIMEOUT_SECS") {
    Some(val) => match usize::from_str_radix(val, 10) {
        Ok(v) => v,
        Err(_) => RV_KEEP_ALIVE_TIMEOUT_SECS,
    },
    None => RV_KEEP_ALIVE_TIMEOUT_SECS,
};
