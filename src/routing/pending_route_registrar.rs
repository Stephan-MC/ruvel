use super::into_middleware::{IntoMiddleware, MiddlewareOp};
use super::path::{join_route_path, validate_and_normalize_domain, wrap_handler};
use super::pending_resource_registrar::PendingResourceRegistration;
use super::route::{HandlerFn, Route};
use super::route_registrar::{ANY_METHODS, RouteRegistrar};
use super::router::Router;
use crate::contracts::support::Responsable;
use crate::http::{Controller, Method, Request};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

/// A fluent builder for configuring a pending route or route group before it is
/// committed to the [`Router`].
///
/// Returned by [`RouteRegistrar`] methods on [`Router`] and [`PendingRouteRegistrar`].
/// When configuring a single route (where a handler is attached via `.get(...)`, `.post(...)`, etc.),
/// dropping `PendingRouteRegistrar` automatically commits the route into the underlying `Router`.
/// When configuring a route group, call `.group(|router| { ... })`, which passes `&mut PendingRouteRegistrar`
/// into the closure so child routes and nested groups inherit the group's attributes directly.
pub struct PendingRouteRegistrar<'a> {
    router: &'a mut Router,
    methods: Vec<Method>,
    path: Option<String>,
    prefix: Option<String>,
    name: Option<String>,
    domain: Option<Box<str>>,
    wheres: HashMap<String, String>,
    handler: Option<HandlerFn>,
    middleware_ops: Vec<MiddlewareOp>,
    committed: bool,
}

impl<'a> PendingRouteRegistrar<'a> {
    /// Create a new empty `PendingRouteRegistrar` bound to the given [`Router`].
    pub fn new(router: &'a mut Router) -> Self {
        Self {
            router,
            methods: Vec::new(),
            path: None,
            prefix: None,
            name: None,
            domain: None,
            wheres: HashMap::new(),
            handler: None,
            middleware_ops: Vec::new(),
            committed: false,
        }
    }

    /// Create a child `PendingRouteRegistrar` that inherits group attributes
    /// (`prefix`, `name`, `domain`, `wheres`, `middleware_ops`) from the current registrar.
    fn inherit_from<'b>(&'b mut self) -> PendingRouteRegistrar<'b> {
        PendingRouteRegistrar {
            router: &mut *self.router,
            methods: Vec::new(),
            path: None,
            prefix: self.prefix.clone(),
            name: self.name.clone(),
            domain: self.domain.clone(),
            wheres: self.wheres.clone(),
            handler: None,
            middleware_ops: self.middleware_ops.clone(),
            committed: false,
        }
    }

    /// Register a route with multiple specific HTTP methods.
    pub fn r#match<F, Fut, R>(mut self, methods: &[Method], path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        assert!(
            self.handler.is_none(),
            "Cannot attach multiple route handlers to a single PendingRouteRegistrar; register each route separately on the router or inside `.group(|r| ...)`"
        );
        self.methods = methods.to_vec();
        self.path = Some(path.to_string());
        self.handler = Some(wrap_handler(handler));
        self
    }

    /// Register a route with a single HTTP method on this registrar.
    pub fn add_route<F, Fut, R>(self, method: Method, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.r#match(&[method], path, handler)
    }

    /// Register a GET route on this registrar.
    pub fn get<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Get, path, handler)
    }

    /// Register a POST route on this registrar.
    pub fn post<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Post, path, handler)
    }

    /// Register a PUT route on this registrar.
    pub fn put<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Put, path, handler)
    }

    /// Register a PATCH route on this registrar.
    pub fn patch<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Patch, path, handler)
    }

    /// Register a DELETE route on this registrar.
    pub fn delete<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Delete, path, handler)
    }

    /// Register a HEAD route on this registrar.
    pub fn head<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Head, path, handler)
    }

    /// Register an OPTIONS route on this registrar.
    pub fn options<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Options, path, handler)
    }

    /// Register a TRACE route on this registrar.
    pub fn trace<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.add_route(Method::Trace, path, handler)
    }

    /// Register a route that responds to all standard HTTP methods.
    pub fn any<F, Fut, R>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Responsable,
    {
        self.r#match(ANY_METHODS, path, handler)
    }

    /// Attach middleware to this route or route group.
    ///
    /// Accepts alias names (`&str`, `String`), slices/arrays/Vecs of aliases,
    /// or `Arc<dyn Middleware>` instances.
    pub fn middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.middleware_ops.extend(
            middleware
                .into_middleware_items()
                .into_iter()
                .map(MiddlewareOp::Add),
        );
        self
    }

    /// Exclude specified middleware aliases, groups, or direct instances from this
    /// route or route group's pipeline.
    pub fn without_middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.middleware_ops.extend(
            middleware
                .into_middleware_items()
                .into_iter()
                .map(MiddlewareOp::Remove),
        );
        self
    }

    /// Set the name (or group name prefix) for this route or route group.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        let incoming = name.into();
        self.name = Some(match self.name.take() {
            Some(existing) => format!("{existing}{incoming}"),
            None => incoming,
        });
        self
    }

    /// Set an additional path prefix for this route or route group.
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        let incoming = prefix.into();
        let joined = join_route_path(self.prefix.as_deref(), &incoming, None);
        let trimmed = joined.trim_matches('/');
        self.prefix = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    /// Restrict this route or route group to requests matching the given DNS domain or subdomain.
    ///
    /// Validates normal domain/subdomain syntax (e.g. `example.com`, `api.example.com`) and
    /// normalizes to ASCII lowercase at registration time.
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        let raw = domain.into();
        self.domain = Some(validate_and_normalize_domain(&raw));
        self
    }

    /// Add a regular expression / pattern constraint on a route parameter.
    pub fn r#where(mut self, param: &str, pattern: &str) -> Self {
        self.wheres.insert(param.to_string(), pattern.to_string());
        self
    }

    /// Add a numeric constraint on a route parameter (e.g. `^[0-9]+$`).
    pub fn where_number(self, param: &str) -> Self {
        self.r#where(param, r"^[0-9]+$")
    }

    /// Add an alphabetic constraint on a route parameter (e.g. `^[a-zA-Z]+$`).
    pub fn where_alpha(self, param: &str) -> Self {
        self.r#where(param, r"^[a-zA-Z]+$")
    }

    /// Register a resource controller responding to standard CRUD actions on this registrar.
    pub fn resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        <Self as RouteRegistrar>::resource(self, name, controller)
    }

    /// Register an API resource controller on this registrar.
    pub fn api_resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        <Self as RouteRegistrar>::api_resource(self, name, controller)
    }

    /// Execute the callback registering all routes within a group sharing this registrar's attributes.
    ///
    /// Passes `&mut PendingRouteRegistrar` to `callback` so any routes or nested groups registered
    /// inside the closure inherit this group's attributes directly.
    pub fn group<F>(mut self, callback: F)
    where
        F: FnOnce(&mut Self),
    {
        assert!(
            self.handler.is_none(),
            "Cannot call `.group()` on a PendingRouteRegistrar that already has a route handler"
        );
        self.committed = true;
        callback(&mut self);
    }

    /// Check whether a middleware group is registered on the underlying router.
    pub fn has_middleware_group(&self, name: &str) -> bool {
        self.router.has_middleware_group(name)
    }

    /// Check whether a middleware alias is registered on the underlying router.
    pub fn has_middleware_alias(&self, name: &str) -> bool {
        self.router.has_middleware_alias(name)
    }

    /// Commit the route into the router immediately.
    pub fn commit(&mut self) {
        if self.committed {
            return;
        }
        self.committed = true;

        let Some(ref handler) = self.handler else {
            return;
        };

        let raw_path = self.path.as_deref().unwrap_or("/");
        let final_path = join_route_path(self.prefix.as_deref(), raw_path, None);

        // Build the route's middleware pipeline (global + ordered group/route operations)
        let middleware = self.router.compile_route_middlewares(&self.middleware_ops);

        let route = Route::with_details(
            Arc::clone(handler),
            &middleware,
            self.name.clone(),
            self.domain.clone(),
            self.wheres.clone(),
        );

        self.router
            .insert_route_for_methods(&self.methods, &final_path, route);
    }
}

impl<'a> RouteRegistrar for PendingRouteRegistrar<'a> {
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
        self.inherit_from().r#match(methods, path, handler)
    }

    fn domain(&mut self, domain: impl Into<String>) -> PendingRouteRegistrar<'_> {
        self.inherit_from().domain(domain)
    }

    fn prefix(&mut self, prefix: impl Into<String>) -> PendingRouteRegistrar<'_> {
        self.inherit_from().prefix(prefix)
    }

    fn name(&mut self, name: impl Into<String>) -> PendingRouteRegistrar<'_> {
        self.inherit_from().name(name)
    }

    fn middleware(&mut self, middleware: impl IntoMiddleware) -> PendingRouteRegistrar<'_> {
        self.inherit_from().middleware(middleware)
    }

    fn without_middleware(&mut self, middleware: impl IntoMiddleware) -> PendingRouteRegistrar<'_> {
        self.inherit_from().without_middleware(middleware)
    }

    fn resource<C: Controller + 'static>(
        &mut self,
        name: &str,
        controller: C,
    ) -> PendingResourceRegistration<'_> {
        PendingResourceRegistration::new(
            &mut *self.router,
            name,
            controller,
            self.prefix.clone(),
            self.name.clone(),
            self.domain.clone(),
            self.middleware_ops.clone(),
            self.wheres.clone(),
        )
    }
}

impl<'a> Drop for PendingRouteRegistrar<'a> {
    fn drop(&mut self) {
        self.commit();
    }
}
