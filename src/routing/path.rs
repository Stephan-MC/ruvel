use crate::contracts::support::Responsable;
use crate::http::{HandlerFn, Request};
use std::future::Future;
use std::sync::Arc;

/// Internal sentinel path key for asterisk-form `*` routes, keeping `*` distinct from `/*`.
pub(crate) const ASTERISK_PATH_KEY: &str = "\0*";

/// Wrap an async route handler returning any [`Responsable`] into a boxed [`HandlerFn`].
pub(crate) fn wrap_handler<F, Fut, R>(handler: F) -> HandlerFn
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'static,
    R: Responsable,
{
    Arc::new(move |req| {
        let fut = handler(req);
        Box::pin(async move { fut.await.to_response() })
    })
}

/// Join optional route `prefix`, primary `path`, and optional `suffix` into a normalized
/// registration path without redundant trailing slashes.
///
/// Preserves bare asterisk-form `"*"` when neither prefix nor suffix is present.
pub(crate) fn join_route_path(prefix: Option<&str>, path: &str, suffix: Option<&str>) -> String {
    let trimmed_prefix = prefix
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty());
    let trimmed_suffix = suffix
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());

    if trimmed_prefix.is_none() && trimmed_suffix.is_none() && path == "*" {
        return "*".to_string();
    }

    let trimmed_path = path.trim_matches('/');
    let mut out = String::new();
    for part in [
        trimmed_prefix,
        (!trimmed_path.is_empty()).then_some(trimmed_path),
        trimmed_suffix,
    ]
    .into_iter()
    .flatten()
    {
        out.push('/');
        out.push_str(part);
    }

    if out.is_empty() { "/".to_string() } else { out }
}

/// Normalize an incoming request path for lookup without collapsing multiple slashes.
///
/// - `"*"` maps to [`ASTERISK_PATH_KEY`], keeping it distinct from `"/*"`.
/// - `""` and `"/"` map to `""` (root).
/// - At most one leading `/` and at most one trailing `/` are stripped; `"//"`, `"///"`,
///   `"//ping"`, and `"/ping//"` return `None` (404).
#[inline]
pub(crate) fn normalize_dispatch_path(raw: &str) -> Option<&str> {
    if raw == "*" {
        return Some(ASTERISK_PATH_KEY);
    }
    if raw.is_empty() || raw == "/" {
        return Some("");
    }
    if raw.starts_with("//") || raw.ends_with("//") {
        return None;
    }
    let s = raw.strip_prefix('/').unwrap_or(raw);
    let s = s.strip_suffix('/').unwrap_or(s);
    Some(s)
}

/// Validate and ASCII-lowercase a route domain constraint.
///
/// Enforces normal DNS domain or subdomain syntax (RFC 1035/1123):
/// - Total length `1..=253` ASCII bytes, no scheme/port/path/whitespace.
/// - At least two dot-separated labels (e.g., `example.com`, `api.example.com`).
/// - Each label is `1..=63` ASCII `[a-zA-Z0-9-]` bytes, not starting or ending with `-`.
/// - The final TLD label has length `>= 2` and contains at least one ASCII letter
///   (rejecting raw IPv4 literals like `127.0.0.1`).
///
/// Panics at registration time if `domain` is invalid.
pub(crate) fn validate_and_normalize_domain(domain: &str) -> Box<str> {
    assert!(
        !domain.is_empty() && domain.len() <= 253,
        "Invalid route domain `{domain}`: must be a normal domain or subdomain (1..=253 ASCII characters)"
    );

    let mut label_count = 0usize;
    let mut last_label = "";

    for label in domain.split('.') {
        assert!(
            !label.is_empty() && label.len() <= 63,
            "Invalid route domain `{domain}`: each dot-separated label must be 1..=63 characters"
        );
        let bytes = label.as_bytes();
        assert!(
            bytes[0] != b'-' && bytes[bytes.len() - 1] != b'-',
            "Invalid route domain `{domain}`: labels cannot start or end with `-`"
        );
        assert!(
            bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-'),
            "Invalid route domain `{domain}`: labels may only contain ASCII letters, digits, and `-`"
        );
        label_count += 1;
        last_label = label;
    }

    assert!(
        label_count >= 2
            && last_label.len() >= 2
            && last_label.bytes().any(|b| b.is_ascii_alphabetic()),
        "Invalid route domain `{domain}`: must be a normal domain or subdomain with a valid TLD (e.g., `example.com` or `api.example.com`)"
    );

    domain.to_ascii_lowercase().into_boxed_str()
}

/// Check whether `name` is a valid route parameter identifier (non-empty ASCII `[a-zA-Z0-9_-]+`).
#[inline]
pub(crate) fn is_valid_param_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parse a route segment as `{param}`, panicking fail-fast on malformed brace syntax
/// such as `{}`, `{{id}}`, `{a}-{b}`, `prefix{id}`, or `{ id }`.
#[inline]
pub(crate) fn parse_param_name(segment: &str) -> Option<&str> {
    if !segment.contains('{') && !segment.contains('}') {
        return None;
    }
    let inner = segment
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .filter(|name| is_valid_param_name(name))
        .unwrap_or_else(|| {
            panic!(
                "Invalid route parameter segment `{segment}`: parameters must be `{{name}}` with ASCII alphanumeric, `_`, or `-` characters"
            )
        });
    Some(inner)
}
