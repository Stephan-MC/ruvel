use crate::constants::MAX_ROUTE_PARAMS;
use crate::http::Method;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use super::params::ParamBuf;
use super::path::parse_param_name;
use super::route::Route;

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
