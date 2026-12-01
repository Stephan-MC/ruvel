use crate::constants::MAX_ROUTE_PARAMS;
use std::borrow::Cow;
use std::mem::MaybeUninit;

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
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn push(&mut self, name: &'static str, value: &'p str) {
        if self.len < MAX_ROUTE_PARAMS {
            self.entries[self.len].write((name, value));
            self.len += 1;
        }
    }

    #[inline]
    pub(crate) fn truncate(&mut self, len: usize) {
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
