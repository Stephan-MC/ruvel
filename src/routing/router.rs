use crate::contracts::support::Responsable;
use crate::http::server::validate::SUPPORTED_METHODS_ALLOW;
use crate::http::{BoxFuture, Controller, Method, Middleware, Request, Response, Status};
use crate::routing::pipeline::Pipeline;
use arc_swap::ArcSwap;
use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use super::into_middleware::{IntoMiddleware, MiddlewareItem, MiddlewareOp};
use super::params::ParamBuf;
use super::path::{normalize_dispatch_path, parse_param_name};
use super::pending_resource_registrar::PendingResourceRegistration;
use super::pending_route_registrar::PendingRouteRegistrar;
pub use super::route::HandlerFn;
use super::route::Route;
use super::route_registrar::RouteRegistrar;
use super::tree::{FxHashMap, MethodSlots, Segment, format_allow_header};

type MiddlewareList = Vec<Arc<dyn Middleware>>;
type MiddlewareGroupMap = HashMap<String, MiddlewareList>;
type MiddlewareAliasMap = HashMap<String, Arc<dyn Middleware>>;

/// Partitioned static + trie routing table for either domain-agnostic routes or a single domain.
#[derive(Clone, Default)]
struct RouteTable {
    options_asterisk: Option<Arc<Route>>,
    static_routes: FxHashMap<Box<str>, MethodSlots>,
    routes: Segment,
}

impl RouteTable {
    fn insert_arc(&mut self, methods: &[Method], path: &str, route: Arc<Route>) {
        assert!(
            !methods.contains(&Method::Connect),
            "CONNECT method is not supported"
        );
        if path == "*" {
            assert!(
                methods.iter().all(|&m| m == Method::Options),
                "Asterisk-form route `*` is only supported for the OPTIONS method"
            );
            if !methods.is_empty() {
                self.options_asterisk = Some(route);
            }
            return;
        }

        let trimmed = path.trim_matches('/');

        if trimmed.is_empty() {
            let slots = self.static_routes.entry(Box::from("")).or_default();
            for &method in methods {
                slots.insert(method, Arc::clone(&route));
                self.routes.insert_arc(method, &[], Arc::clone(&route));
            }
            return;
        }

        let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        let is_static = segments.iter().all(|s| parse_param_name(s).is_none());

        if is_static {
            let key: Box<str> = if !trimmed.contains("//") {
                Box::from(trimmed)
            } else {
                Box::from(segments.join("/"))
            };
            let slots = self.static_routes.entry(key).or_default();
            for &method in methods {
                slots.insert(method, Arc::clone(&route));
            }
        }

        for &method in methods {
            self.routes
                .insert_arc(method, &segments, Arc::clone(&route));
        }
    }

    #[inline]
    fn lookup<'r, 'p>(
        &'r self,
        method: &Method,
        path: &'p str,
        params: &mut ParamBuf<'p>,
        allowed_mask: &mut u16,
    ) -> Option<&'r Route> {
        // Tier 1: O(1) static fast-path. If the path exists in the static map for another method,
        // fall through to the trie so dynamic parameter routes can still match (and allowed_mask
        // is populated uniformly from the trie).
        if let Some(slots) = self.static_routes.get(path)
            && let Some(route) = slots.get(method)
        {
            return Some(route);
        }

        // Tier 2: Single-pass segment trie lookup with accumulated allowed_mask.
        self.routes.lookup(method, path, params, allowed_mask)
    }
}

/// Extract and ASCII-lowercase the domain portion of a `Host` header value without heap
/// allocation, stripping an optional `:port` suffix.
#[inline]
fn normalize_host_domain<'a>(raw_host: &'a str, buf: &'a mut [u8; 253]) -> Option<&'a str> {
    if raw_host.is_empty() || raw_host.starts_with('[') {
        return None;
    }
    let host = match raw_host.split_once(':') {
        Some((h, _port)) => h,
        None => raw_host,
    };
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    if !host.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some(host);
    }
    let dst = &mut buf[..host.len()];
    for (d, &b) in dst.iter_mut().zip(host.as_bytes()) {
        *d = b.to_ascii_lowercase();
    }
    std::str::from_utf8(dst).ok()
}

pub struct Router {
    default_routes: RouteTable,
    domain_routes: FxHashMap<Box<str>, RouteTable>,
    middlewares: ArcSwap<MiddlewareList>,
    middleware_groups: RwLock<MiddlewareGroupMap>,
    aliases: RwLock<MiddlewareAliasMap>,

    // Cached 404 Fallback and default `OPTIONS *` (204) chains with pre-composed global middleware
    fallback_handler: HandlerFn,
    fallback_chain: ArcSwap<HandlerFn>,
    options_asterisk_handler: HandlerFn,
    options_asterisk_chain: ArcSwap<HandlerFn>,
    has_global_middlewares: AtomicBool,
}

impl Clone for Router {
    fn clone(&self) -> Self {
        let middlewares = (**self.middlewares.load()).clone();
        let groups = self.middleware_groups.read().unwrap().clone();
        let aliases = self.aliases.read().unwrap().clone();
        let fallback_chain = (**self.fallback_chain.load()).clone();
        let options_asterisk_chain = (**self.options_asterisk_chain.load()).clone();
        let has_global = self.has_global_middlewares.load(Ordering::Acquire);

        Self {
            default_routes: self.default_routes.clone(),
            domain_routes: self.domain_routes.clone(),
            middlewares: ArcSwap::from_pointee(middlewares),
            middleware_groups: RwLock::new(groups),
            aliases: RwLock::new(aliases),
            fallback_handler: Arc::clone(&self.fallback_handler),
            fallback_chain: ArcSwap::from_pointee(fallback_chain),
            options_asterisk_handler: Arc::clone(&self.options_asterisk_handler),
            options_asterisk_chain: ArcSwap::from_pointee(options_asterisk_chain),
            has_global_middlewares: AtomicBool::new(has_global),
        }
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl Router {
    pub fn new() -> Self {
        // Allocate the default 404 and `OPTIONS *` handlers ONCE at application boot
        let fallback_handler: HandlerFn = Arc::new(|_req| {
            Box::pin(async {
                Response::with_body(
                    Status::NotFound,
                    "text/plain; charset=utf-8",
                    b"404 Not Found".to_vec(),
                )
            })
        });
        let fallback_chain = ArcSwap::from_pointee(Arc::clone(&fallback_handler));

        let options_asterisk_handler: HandlerFn = Arc::new(|_req| {
            Box::pin(async { Response::no_content().header("Allow", SUPPORTED_METHODS_ALLOW) })
        });
        let options_asterisk_chain = ArcSwap::from_pointee(Arc::clone(&options_asterisk_handler));

        Self {
            default_routes: RouteTable::default(),
            domain_routes: FxHashMap::default(),
            middlewares: ArcSwap::from_pointee(Vec::new()),
            middleware_groups: RwLock::new(HashMap::new()),
            aliases: RwLock::new(HashMap::new()),
            fallback_handler,
            fallback_chain,
            options_asterisk_handler,
            options_asterisk_chain,
            has_global_middlewares: AtomicBool::new(false),
        }
    }

    fn rebuild_default_chains(&self, global: &[Arc<dyn Middleware>]) {
        if global.is_empty() {
            self.fallback_chain
                .store(Arc::new(Arc::clone(&self.fallback_handler)));
            self.options_asterisk_chain
                .store(Arc::new(Arc::clone(&self.options_asterisk_handler)));
            self.has_global_middlewares.store(false, Ordering::Release);
        } else {
            let chain = Pipeline::new().append(global.iter().cloned());
            self.fallback_chain.store(Arc::new(
                chain.clone().compose(Arc::clone(&self.fallback_handler)),
            ));
            self.options_asterisk_chain.store(Arc::new(
                chain.compose(Arc::clone(&self.options_asterisk_handler)),
            ));
            self.has_global_middlewares.store(true, Ordering::Release);
        }
    }

    /// Set global middlewares on the router.
    pub fn set_middlewares(&self, global: Vec<Arc<dyn Middleware>>) {
        self.rebuild_default_chains(&global);
        self.middlewares.store(Arc::new(global));
    }

    /// Set route middleware groups on the router.
    pub fn set_middleware_groups(&self, groups: HashMap<String, Vec<Arc<dyn Middleware>>>) {
        *self.middleware_groups.write().unwrap() = groups;
    }

    /// Set route middleware aliases on the router.
    pub fn set_middleware_aliases(&self, aliases: HashMap<String, Arc<dyn Middleware>>) {
        *self.aliases.write().unwrap() = aliases;
    }

    /// Install global middleware, groups, and aliases from application configuration.
    pub fn install_middleware(
        &self,
        global: Vec<Arc<dyn Middleware>>,
        groups: HashMap<String, Vec<Arc<dyn Middleware>>>,
        aliases: HashMap<String, Arc<dyn Middleware>>,
    ) {
        self.set_middlewares(global);
        self.set_middleware_groups(groups);
        self.set_middleware_aliases(aliases);
    }

    /// Check whether a middleware group is registered on the router.
    pub fn has_middleware_group(&self, name: &str) -> bool {
        self.middleware_groups.read().unwrap().contains_key(name)
    }

    /// Check whether a middleware alias is registered on the router.
    pub fn has_middleware_alias(&self, name: &str) -> bool {
        self.aliases.read().unwrap().contains_key(name)
    }

    pub(crate) fn insert_route_for_methods(
        &mut self,
        methods: &[Method],
        path: &str,
        route: Route,
    ) {
        if methods.is_empty() {
            return;
        }
        let route = Arc::new(route);
        let table = match route.domain.clone() {
            Some(domain) => self.domain_routes.entry(domain).or_default(),
            None => &mut self.default_routes,
        };
        table.insert_arc(methods, path, route);
    }

    /// Pre-compiles and resolves all middlewares (global + ordered route/group operations)
    /// into a [`Pipeline`] at registration time.
    ///
    /// Supports excluding direct instances, alias targets, group names, group members,
    /// and global middleware instances in call order, while deduplicating identical `Arc`s.
    pub(crate) fn compile_route_middlewares(&self, ops: &[MiddlewareOp]) -> Pipeline {
        struct ResolvedLayer {
            source_alias: Option<String>,
            middleware: Arc<dyn Middleware>,
        }

        fn push_unique(layers: &mut Vec<ResolvedLayer>, layer: ResolvedLayer) {
            if !layers
                .iter()
                .any(|existing| Arc::ptr_eq(&existing.middleware, &layer.middleware))
            {
                layers.push(layer);
            }
        }

        let global = self.middlewares.load();
        let mut layers: Vec<ResolvedLayer> = Vec::with_capacity(global.len() + ops.len());
        for mw in global.iter() {
            push_unique(
                &mut layers,
                ResolvedLayer {
                    source_alias: None,
                    middleware: Arc::clone(mw),
                },
            );
        }

        let aliases = self.aliases.read().unwrap();
        let groups = self.middleware_groups.read().unwrap();

        for op in ops {
            match op {
                MiddlewareOp::Add(MiddlewareItem::Alias(name)) => {
                    if let Some(alias) = aliases.get(name) {
                        push_unique(
                            &mut layers,
                            ResolvedLayer {
                                source_alias: Some(name.clone()),
                                middleware: Arc::clone(alias),
                            },
                        );
                    } else if let Some(group) = groups.get(name) {
                        for mw in group {
                            push_unique(
                                &mut layers,
                                ResolvedLayer {
                                    source_alias: Some(name.clone()),
                                    middleware: Arc::clone(mw),
                                },
                            );
                        }
                    } else {
                        panic!("Unknown middleware [{name}]");
                    }
                }
                MiddlewareOp::Add(MiddlewareItem::Instance(instance)) => {
                    push_unique(
                        &mut layers,
                        ResolvedLayer {
                            source_alias: None,
                            middleware: Arc::clone(instance),
                        },
                    );
                }
                MiddlewareOp::Remove(MiddlewareItem::Alias(name)) => {
                    if let Some(alias) = aliases.get(name) {
                        layers.retain(|l| {
                            l.source_alias.as_deref() != Some(name.as_str())
                                && !Arc::ptr_eq(&l.middleware, alias)
                        });
                    } else if let Some(group) = groups.get(name) {
                        layers.retain(|l| {
                            l.source_alias.as_deref() != Some(name.as_str())
                                && !group.iter().any(|g| Arc::ptr_eq(&l.middleware, g))
                        });
                    } else {
                        layers.retain(|l| l.source_alias.as_deref() != Some(name.as_str()));
                    }
                }
                MiddlewareOp::Remove(MiddlewareItem::Instance(instance)) => {
                    layers.retain(|l| !Arc::ptr_eq(&l.middleware, instance));
                }
            }
        }

        Pipeline::new().append(layers.into_iter().map(|l| l.middleware))
    }

    pub fn get<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::get(self, path, handler)
    }

    pub fn post<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::post(self, path, handler)
    }

    pub fn put<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::put(self, path, handler)
    }

    pub fn patch<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::patch(self, path, handler)
    }

    pub fn delete<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::delete(self, path, handler)
    }

    pub fn head<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::head(self, path, handler)
    }

    pub fn options<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::options(self, path, handler)
    }

    pub fn trace<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::trace(self, path, handler)
    }

    pub fn any<F, Fut, R>(&mut self, path: &str, handler: F) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::any(self, path, handler)
    }

    pub fn r#match<F, Fut, R>(
        &mut self,
        methods: &[Method],
        path: &str,
        handler: F,
    ) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        <Self as RouteRegistrar>::r#match(self, methods, path, handler)
    }

    pub fn domain(&mut self, domain: impl Into<String>) -> PendingRouteRegistrar<'_> {
        <Self as RouteRegistrar>::domain(self, domain)
    }

    pub fn prefix(&mut self, prefix: impl Into<String>) -> PendingRouteRegistrar<'_> {
        <Self as RouteRegistrar>::prefix(self, prefix)
    }

    pub fn name(&mut self, name: impl Into<String>) -> PendingRouteRegistrar<'_> {
        <Self as RouteRegistrar>::name(self, name)
    }

    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> PendingRouteRegistrar<'_> {
        <Self as RouteRegistrar>::middleware(self, middleware)
    }

    pub fn without_middleware(
        &mut self,
        middleware: impl IntoMiddleware,
    ) -> PendingRouteRegistrar<'_> {
        <Self as RouteRegistrar>::without_middleware(self, middleware)
    }

    pub fn resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        <Self as RouteRegistrar>::resource(self, name, controller)
    }

    pub fn api_resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        <Self as RouteRegistrar>::api_resource(self, name, controller)
    }

    #[inline]
    fn dispatch_cached(
        &self,
        req: Request,
        base: &HandlerFn,
        cached_chain: &ArcSwap<HandlerFn>,
    ) -> BoxFuture<'static, Response> {
        if !self.has_global_middlewares.load(Ordering::Acquire) {
            return (base)(req);
        }
        let guard = cached_chain.load();
        (***guard)(req)
    }

    #[inline]
    fn dispatch_404(&self, req: Request) -> BoxFuture<'static, Response> {
        self.dispatch_cached(req, &self.fallback_handler, &self.fallback_chain)
    }

    #[inline]
    fn dispatch_options_asterisk(&self, req: Request) -> BoxFuture<'static, Response> {
        self.dispatch_cached(
            req,
            &self.options_asterisk_handler,
            &self.options_asterisk_chain,
        )
    }

    #[inline]
    fn dispatch_400(&self, req: Request) -> BoxFuture<'static, Response> {
        if !self.has_global_middlewares.load(Ordering::Acquire) {
            return Box::pin(async {
                Response::with_body(
                    Status::BadRequest,
                    "text/plain; charset=utf-8",
                    b"400 Bad Request".to_vec(),
                )
            });
        }
        let handler: HandlerFn = Arc::new(|_req| {
            Box::pin(async {
                Response::with_body(
                    Status::BadRequest,
                    "text/plain; charset=utf-8",
                    b"400 Bad Request".to_vec(),
                )
            })
        });
        let global = self.middlewares.load();
        let chain = Pipeline::new()
            .append(global.iter().cloned())
            .compose(handler);
        chain(req)
    }

    #[inline]
    fn dispatch_405(&self, req: Request, allow_header: String) -> BoxFuture<'static, Response> {
        if !self.has_global_middlewares.load(Ordering::Acquire) {
            return Box::pin(async move {
                Response::with_body(
                    Status::MethodNotAllowed,
                    "text/plain; charset=utf-8",
                    b"405 Method Not Allowed".to_vec(),
                )
                .header("Allow", allow_header)
            });
        }
        let handler: HandlerFn = Arc::new(move |_req| {
            let allow_header = allow_header.clone();
            Box::pin(async move {
                Response::with_body(
                    Status::MethodNotAllowed,
                    "text/plain; charset=utf-8",
                    b"405 Method Not Allowed".to_vec(),
                )
                .header("Allow", allow_header)
            })
        });
        let global = self.middlewares.load();
        let chain = Pipeline::new()
            .append(global.iter().cloned())
            .compose(handler);
        chain(req)
    }

    fn domain_table_for(&self, req: &Request) -> Option<&RouteTable> {
        let raw_host = req.header("Host")?;
        let mut host_buf = [0u8; 253];
        let host_domain = normalize_host_domain(raw_host, &mut host_buf)?;
        self.domain_routes.get(host_domain)
    }

    pub fn dispatch(&self, mut req: Request) -> BoxFuture<'static, Response> {
        if req.path == "*" {
            if req.method != Method::Options {
                return self.dispatch_400(req);
            }
            if !self.domain_routes.is_empty()
                && let Some(domain_table) = self.domain_table_for(&req)
                && let Some(ref route) = domain_table.options_asterisk
            {
                return (Arc::clone(&route.chain))(req);
            }
            if let Some(ref route) = self.default_routes.options_asterisk {
                return (Arc::clone(&route.chain))(req);
            }
            return self.dispatch_options_asterisk(req);
        }

        let Some(normalized) = normalize_dispatch_path(&req.path) else {
            return self.dispatch_404(req);
        };

        let mut params = ParamBuf::new();
        let mut allowed_mask: u16 = 0;

        // 1. Check domain-scoped route table matching the request Host header (if any).
        if !self.domain_routes.is_empty()
            && let Some(domain_table) = self.domain_table_for(&req)
            && let Some(route) =
                domain_table.lookup(&req.method, normalized, &mut params, &mut allowed_mask)
        {
            let chain = Arc::clone(&route.chain);
            for &(key, value) in params.as_slice() {
                req.params
                    .insert(Cow::Borrowed(key), Cow::Owned(value.to_owned()));
            }
            return chain(req);
        }

        // 2. Check domain-agnostic default route table.
        if let Some(route) =
            self.default_routes
                .lookup(&req.method, normalized, &mut params, &mut allowed_mask)
        {
            let chain = Arc::clone(&route.chain);
            for &(key, value) in params.as_slice() {
                req.params
                    .insert(Cow::Borrowed(key), Cow::Owned(value.to_owned()));
            }
            return chain(req);
        }

        // 3. Method missed, but path exists for other methods: 405 Method Not Allowed + Allow.
        if allowed_mask != 0 {
            return self.dispatch_405(req, format_allow_header(allowed_mask));
        }

        // 4. CONNECT is intentionally unsupported across all non-`*` paths: return 405 consistently.
        if req.method == Method::Connect {
            return self.dispatch_405(req, SUPPORTED_METHODS_ALLOW.to_string());
        }

        // 5. 404 fallback
        self.dispatch_404(req)
    }
}

impl RouteRegistrar for Router {
    fn r#match<F, Fut, R>(
        &mut self,
        methods: &[Method],
        path: &str,
        handler: F,
    ) -> PendingRouteRegistrar<'_>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        PendingRouteRegistrar::new(self).r#match(methods, path, handler)
    }

    fn domain(&mut self, domain: impl Into<String>) -> PendingRouteRegistrar<'_> {
        PendingRouteRegistrar::new(self).domain(domain)
    }

    fn prefix(&mut self, prefix: impl Into<String>) -> PendingRouteRegistrar<'_> {
        PendingRouteRegistrar::new(self).prefix(prefix)
    }

    fn name(&mut self, name: impl Into<String>) -> PendingRouteRegistrar<'_> {
        PendingRouteRegistrar::new(self).name(name)
    }

    fn middleware(&mut self, middleware: impl IntoMiddleware) -> PendingRouteRegistrar<'_> {
        PendingRouteRegistrar::new(self).middleware(middleware)
    }

    fn without_middleware(&mut self, middleware: impl IntoMiddleware) -> PendingRouteRegistrar<'_> {
        PendingRouteRegistrar::new(self).without_middleware(middleware)
    }

    fn resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        PendingResourceRegistration::new(
            self,
            name,
            controller,
            None,
            None,
            None,
            Vec::new(),
            HashMap::new(),
        )
    }
}
