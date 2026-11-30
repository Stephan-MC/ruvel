use crate::constants::MAX_ROUTE_PARAMS;
use crate::contracts::support::Responsable;
pub use crate::http::HandlerFn;
use crate::http::{Method, Request};
use crate::routing::pipeline::Pipeline;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::mem::MaybeUninit;
use std::sync::{Arc, Mutex, OnceLock};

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

// TODO: Optimize route params storage method
/// Fixed-capacity, inline route parameter storage to avoid heap HashMap allocations per match.
pub struct Params {
    len: usize,
    entries: [MaybeUninit<(Cow<'static, str>, Cow<'static, str>)>; MAX_ROUTE_PARAMS],
}

impl Default for Params {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Params {
    fn drop(&mut self) {
        for i in 0..self.len {
            // SAFETY: `entries[..self.len]` are always initialized before `len` is incremented.
            unsafe { self.entries[i].assume_init_drop() };
        }
    }
}

impl Clone for Params {
    fn clone(&self) -> Self {
        let mut out = Self::new();
        for i in 0..self.len {
            // SAFETY: `entries[i]` is initialized for all `i < self.len`.
            let cloned = unsafe { self.entries[i].assume_init_ref() }.clone();
            out.entries[i].write(cloned);
            out.len += 1;
        }
        out
    }
}

impl std::fmt::Debug for Params {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Params")
            .field("len", &self.len)
            .field("entries", &self.as_slice())
            .finish()
    }
}

impl Params {
    pub const fn new() -> Self {
        Self {
            len: 0,
            entries: [const { MaybeUninit::uninit() }; MAX_ROUTE_PARAMS],
        }
    }

    #[inline]
    fn as_slice(&self) -> &[(Cow<'static, str>, Cow<'static, str>)] {
        // SAFETY: `entries[..self.len]` are always initialized via `insert` or `clone`.
        unsafe { std::slice::from_raw_parts(self.entries.as_ptr().cast(), self.len) }
    }

    pub fn insert(
        &mut self,
        key: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
    ) {
        let key_cow = key.into();
        let val_cow = value.into();

        for i in 0..self.len {
            // SAFETY: `entries[i]` is initialized for all `i < self.len`.
            let entry = unsafe { self.entries[i].assume_init_mut() };
            if entry.0 == key_cow {
                entry.1 = val_cow;
                return;
            }
        }

        if self.len < MAX_ROUTE_PARAMS {
            self.entries[self.len].write((key_cow, val_cow));
            self.len += 1;
        } else {
            // TODO: add an appropriate error when maximum route params exceeded
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        for (k, v) in self.as_slice() {
            if k == key {
                return Some(v.as_ref());
            }
        }
        None
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

static INTERNED_PARAM_NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();

/// Intern a route parameter name to `'static` once at registration time, avoiding per-request
/// heap allocations when populating `Request::params`. Memory is bounded by distinct param names.
fn intern_param_name(name: &str) -> &'static str {
    let set = INTERNED_PARAM_NAMES.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = guard.get(name) {
        return existing;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    guard.insert(leaked);
    leaked
}

/// Fast non-cryptographic `BuildHasher` (FxHash) for static routing tables.
///
/// Table keys are fixed route literals defined at startup, so SipHash HashDoS protection is
/// unnecessary on these maps.
#[derive(Clone, Default)]
pub struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher { hash: 0 }
    }
}

/// 64-bit FxHash hasher used by [`FxBuildHasher`].
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517cc1b727220a95;

    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
            self.add_to_hash(u64::from_ne_bytes(*chunk));
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<4>() {
            self.add_to_hash(u64::from(u32::from_ne_bytes(*chunk)));
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<2>() {
            self.add_to_hash(u64::from(u16::from_ne_bytes(*chunk)));
            bytes = rest;
        }
        if let Some(&b) = bytes.first() {
            self.add_to_hash(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }
}

pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;

/// Represents a registered route definition including its pre-composed execution chain
/// and metadata (name, domain, parameter constraints).
#[derive(Clone)]
pub struct Route {
    /// Pre-composed middleware + handler chain built once at registration.
    pub(crate) chain: HandlerFn,
    pub(crate) name: Option<String>,
    pub(crate) domain: Option<Box<str>>,
    pub(crate) wheres: HashMap<String, String>,
}

impl Route {
    pub(crate) fn with_details(
        handler: HandlerFn,
        middleware: &Pipeline,
        name: Option<String>,
        domain: Option<Box<str>>,
        wheres: HashMap<String, String>,
    ) -> Self {
        let chain = middleware.compose(handler);
        Self {
            chain,
            name,
            domain,
            wheres,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    pub fn wheres(&self) -> &HashMap<String, String> {
        &self.wheres
    }
}

/// Pre-compiled parameter constraint evaluated during route matching.
#[derive(Clone, Debug)]
pub enum Constraint {
    Digits,
    Alpha,
    AlphaNum,
    Regex(regex::Regex),
}

impl PartialEq for Constraint {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Digits, Self::Digits)
            | (Self::Alpha, Self::Alpha)
            | (Self::AlphaNum, Self::AlphaNum) => true,
            (Self::Regex(a), Self::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl Constraint {
    /// Compile a constraint pattern once at route registration, failing fast on invalid regexes.
    pub fn compile(pattern: &str) -> Self {
        match pattern {
            "[0-9]+" | "^[0-9]+$" | r"\d+" | r"^\d+$" => Self::Digits,
            "[a-zA-Z]+" | "^[a-zA-Z]+$" => Self::Alpha,
            "[a-zA-Z0-9]+" | "^[a-zA-Z0-9]+$" => Self::AlphaNum,
            _ => {
                let anchored = format!(r"\A(?:{pattern})\z");
                let re = regex::Regex::new(&anchored).unwrap_or_else(|err| {
                    panic!("Invalid route parameter constraint pattern `{pattern}`: {err}")
                });
                Self::Regex(re)
            }
        }
    }

    #[inline]
    pub fn matches(&self, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        match self {
            Self::Digits => value.bytes().all(|b| b.is_ascii_digit()),
            Self::Alpha => value.bytes().all(|b| b.is_ascii_alphabetic()),
            Self::AlphaNum => value.bytes().all(|b| b.is_ascii_alphanumeric()),
            Self::Regex(re) => re.is_match(value),
        }
    }
}

/// Format a `MethodSlots` allowed-method bitmask into a canonical HTTP `Allow` header value.
pub(crate) fn format_allow_header(mask: u16) -> String {
    let mut out = String::new();
    for method in Method::ALL {
        if (mask & (1u16 << (method as u8))) != 0 {
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(method.as_str());
        }
    }
    out
}

/// Compact inline storage for routes keyed by HTTP method at a terminal path or segment.
///
/// Indexed directly by the `#[repr(u8)]` [`Method`] discriminant, with a pre-computed
/// `u16` bitmask for single-pass `405 Method Not Allowed` `Allow` header generation.
#[derive(Clone, Default)]
pub struct MethodSlots {
    standard: [Option<Arc<Route>>; Method::COUNT],
    allowed_mask: u16,
}

impl MethodSlots {
    #[inline]
    pub fn insert(&mut self, method: Method, route: Arc<Route>) {
        self.standard[method as usize] = Some(route);
        self.allowed_mask |= 1u16 << (method as u8);
    }

    #[inline]
    pub fn get(&self, method: &Method) -> Option<&Route> {
        self.standard[*method as usize].as_deref()
    }

    #[inline]
    pub fn allowed_mask(&self) -> u16 {
        self.allowed_mask
    }
}

/// Stack-allocated buffer for matched route parameter slices during trie traversal.
pub struct ParamBuf<'p> {
    len: usize,
    entries: [MaybeUninit<(&'static str, &'p str)>; MAX_ROUTE_PARAMS],
}

impl<'p> Default for ParamBuf<'p> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'p> ParamBuf<'p> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            len: 0,
            entries: [const { MaybeUninit::uninit() }; MAX_ROUTE_PARAMS],
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn push(&mut self, name: &'static str, value: &'p str) {
        if self.len < MAX_ROUTE_PARAMS {
            self.entries[self.len].write((name, value));
            self.len += 1;
        }
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        debug_assert!(len <= self.len);
        self.len = len;
    }

    #[inline]
    pub fn as_slice(&self) -> &[(&'static str, &'p str)] {
        // SAFETY: `entries[..self.len]` are always initialized via `push` before `len` is
        // incremented, and `(&'static str, &'p str)` is `Copy` without drop glue when `truncate` runs.
        unsafe { std::slice::from_raw_parts(self.entries.as_ptr().cast(), self.len) }
    }
}

/// A parameterized route segment in the segment routing tree (e.g. `{id}`).
#[derive(Clone, Default)]
pub struct Param {
    /// Interned parameter name (e.g. `"id"` for `"{id}"`).
    pub name: &'static str,
    /// Optional pre-compiled constraint.
    pub constraint: Option<Constraint>,
    /// The nested continuation of the trie under this parameter segment.
    pub segment: Segment,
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

/// A node in the segment-based routing trie.
///
/// Each `Segment` corresponds to a `/`-delimited token in a URI.
#[derive(Clone, Default)]
pub struct Segment {
    /// Literal static segment children (e.g., "users", "posts", "v1").
    pub static_children: FxHashMap<String, Segment>,
    /// Parameterized children (e.g., "{id}", "{slug}").
    pub param_children: Vec<Param>,
    /// Terminal route handlers registered at this segment level, keyed by HTTP Method.
    pub routes: MethodSlots,
}

impl Segment {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert_arc(&mut self, method: Method, segments: &[&str], route: Arc<Route>) {
        let param_count = segments
            .iter()
            .filter(|s| parse_param_name(s).is_some())
            .count();
        // TODO: add an appropriate error when maximum route params exceeded
        assert!(
            param_count <= MAX_ROUTE_PARAMS,
            "Route defines {param_count} parameters, which exceeds the maximum of {MAX_ROUTE_PARAMS}"
        );

        self.insert_inner(method, segments, route);
    }

    fn insert_inner(&mut self, method: Method, segments: &[&str], route: Arc<Route>) {
        if segments.is_empty() {
            self.routes.insert(method, route);
            return;
        }

        let segment_str = segments[0];
        let remaining = &segments[1..];

        if let Some(param_name) = parse_param_name(segment_str) {
            let constraint = route.wheres.get(param_name).map(|p| Constraint::compile(p));

            if let Some(pos) = self
                .param_children
                .iter()
                .position(|p| p.name == param_name && p.constraint == constraint)
            {
                self.param_children[pos]
                    .segment
                    .insert_inner(method, remaining, route);
            } else {
                let mut param = Param {
                    name: intern_param_name(param_name),
                    constraint,
                    segment: Segment::default(),
                };
                param.segment.insert_inner(method, remaining, route);

                // Keep constrained parameters before unconstrained ones while preserving registration order.
                if param.constraint.is_some() {
                    let insert_at = self
                        .param_children
                        .iter()
                        .position(|p| p.constraint.is_none())
                        .unwrap_or(self.param_children.len());
                    self.param_children.insert(insert_at, param);
                } else {
                    self.param_children.push(param);
                }
            }
        } else {
            let child = self
                .static_children
                .entry(segment_str.to_string())
                .or_default();
            child.insert_inner(method, remaining, route);
        }
    }

    /// Look up a route matching the given HTTP method and normalized URI path in a single pass.
    ///
    /// Expects `path` with leading/trailing `/` already normalized. Whenever a matching path node
    /// exists for another HTTP method, its allowed-method bitmask is ORed into `allowed_mask`
    /// so `405 Method Not Allowed` needs no second trie walk.
    pub fn lookup<'r, 'p>(
        &'r self,
        method: &Method,
        path: &'p str,
        params: &mut ParamBuf<'p>,
        allowed_mask: &mut u16,
    ) -> Option<&'r Route> {
        if path.is_empty() {
            if let Some(route) = self.routes.get(method) {
                return Some(route);
            }
            *allowed_mask |= self.routes.allowed_mask();
            return None;
        }

        let (segment, remaining) = path.split_once('/').unwrap_or((path, ""));
        if segment.is_empty() {
            return None;
        }

        // 1. Static match first (highest precedence)
        if let Some(child) = self.static_children.get(segment)
            && let Some(route) = child.lookup(method, remaining, params, allowed_mask)
        {
            return Some(route);
        }

        // 2. Parameter match (in order of priority, with length-preserving backtracking)
        for param in &self.param_children {
            if let Some(ref constraint) = param.constraint
                && !constraint.matches(segment)
            {
                continue;
            }

            let saved = params.len();
            params.push(param.name, segment);
            if let Some(route) = param
                .segment
                .lookup(method, remaining, params, allowed_mask)
            {
                return Some(route);
            }
            params.truncate(saved);
        }

        None
    }
}
