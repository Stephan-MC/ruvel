use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::into_middleware::{IntoMiddleware, MiddlewareOp};
use super::path::{is_valid_param_name, join_route_path};
use super::route::{HandlerFn, Route};
use super::router::Router;
use crate::contracts::support::Responsable;
use crate::http::{Controller, Method};

/// The RESTful actions supported by a resource controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceAction {
    Index,
    Create,
    Store,
    Show,
    Edit,
    Update,
    Destroy,
}

/// Helper trait allowing both `ResourceAction` and `&str` to be passed into `.only()` and `.except()`.
pub trait IntoResourceAction {
    fn to_resource_action(&self) -> Option<ResourceAction>;
}

impl IntoResourceAction for ResourceAction {
    fn to_resource_action(&self) -> Option<ResourceAction> {
        Some(*self)
    }
}

impl IntoResourceAction for &str {
    fn to_resource_action(&self) -> Option<ResourceAction> {
        if self.eq_ignore_ascii_case("index") {
            Some(ResourceAction::Index)
        } else if self.eq_ignore_ascii_case("create") {
            Some(ResourceAction::Create)
        } else if self.eq_ignore_ascii_case("store") {
            Some(ResourceAction::Store)
        } else if self.eq_ignore_ascii_case("show") {
            Some(ResourceAction::Show)
        } else if self.eq_ignore_ascii_case("edit") {
            Some(ResourceAction::Edit)
        } else if self.eq_ignore_ascii_case("update") {
            Some(ResourceAction::Update)
        } else if self.eq_ignore_ascii_case("destroy") || self.eq_ignore_ascii_case("delete") {
            Some(ResourceAction::Destroy)
        } else {
            None
        }
    }
}

impl IntoResourceAction for String {
    fn to_resource_action(&self) -> Option<ResourceAction> {
        self.as_str().to_resource_action()
    }
}

type ResourceHandlerFactory = Box<dyn Fn(ResourceAction) -> HandlerFn>;

/// A fluent builder for configuring and filtering resource controller routes before
/// committing them to the underlying [`Router`].
pub struct PendingResourceRegistration<'a> {
    router: &'a mut Router,
    resource: String,
    base_prefix: Option<String>,
    base_name: Option<String>,
    custom_name: Option<String>,
    parameter_name: String,
    domain: Option<Box<str>>,
    middleware_ops: Vec<MiddlewareOp>,
    wheres: HashMap<String, String>,
    actions: HashSet<ResourceAction>,
    build_handler: ResourceHandlerFactory,
    committed: bool,
}

impl<'a> PendingResourceRegistration<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new<C: Controller + 'static>(
        router: &'a mut Router,
        resource: &str,
        controller: C,
        base_prefix: Option<String>,
        base_name: Option<String>,
        domain: Option<Box<str>>,
        middleware_ops: Vec<MiddlewareOp>,
        wheres: HashMap<String, String>,
    ) -> Self {
        let controller = Arc::new(controller);
        let build_handler: ResourceHandlerFactory = Box::new(move |action| {
            let c = Arc::clone(&controller);
            match action {
                ResourceAction::Index => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.index(req).await.to_response() })
                }),
                ResourceAction::Create => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.create(req).await.to_response() })
                }),
                ResourceAction::Store => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.store(req).await.to_response() })
                }),
                ResourceAction::Show => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.show(req).await.to_response() })
                }),
                ResourceAction::Edit => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.edit(req).await.to_response() })
                }),
                ResourceAction::Update => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.update(req).await.to_response() })
                }),
                ResourceAction::Destroy => Arc::new(move |req| {
                    let c = Arc::clone(&c);
                    Box::pin(async move { c.destroy(req).await.to_response() })
                }),
            }
        });

        let actions = HashSet::from([
            ResourceAction::Index,
            ResourceAction::Create,
            ResourceAction::Store,
            ResourceAction::Show,
            ResourceAction::Edit,
            ResourceAction::Update,
            ResourceAction::Destroy,
        ]);

        Self {
            router,
            resource: resource.to_string(),
            base_prefix,
            base_name,
            custom_name: None,
            parameter_name: "id".to_string(),
            domain,
            middleware_ops,
            wheres,
            actions,
            build_handler,
            committed: false,
        }
    }

    /// Limit the registered resource routes to the specified actions.
    ///
    /// Panics if any provided action name is unrecognized.
    pub fn only<A: IntoResourceAction>(mut self, actions: &[A]) -> Self {
        let set: HashSet<ResourceAction> = actions
            .iter()
            .map(|a| {
                a.to_resource_action().unwrap_or_else(|| {
                    panic!(
                        "Unknown resource action passed to `only()`: expected one of index, create, store, show, edit, update, destroy"
                    )
                })
            })
            .collect();
        self.actions.retain(|a| set.contains(a));
        self
    }

    /// Exclude the specified actions from the registered resource routes.
    ///
    /// Panics if any provided action name is unrecognized.
    pub fn except<A: IntoResourceAction>(mut self, actions: &[A]) -> Self {
        let set: HashSet<ResourceAction> = actions
            .iter()
            .map(|a| {
                a.to_resource_action().unwrap_or_else(|| {
                    panic!(
                        "Unknown resource action passed to `except()`: expected one of index, create, store, show, edit, update, destroy"
                    )
                })
            })
            .collect();
        self.actions.retain(|a| !set.contains(a));
        self
    }

    /// Override the resource route parameter name in paths (defaults to `"id"`).
    ///
    /// Panics if `param` is empty or contains invalid parameter characters.
    pub fn parameter(mut self, param: impl Into<String>) -> Self {
        let param = param.into();
        assert!(
            is_valid_param_name(&param),
            "Invalid resource parameter name `{param}`: must be non-empty ASCII alphanumeric, `_`, or `-`"
        );
        self.parameter_name = param;
        self
    }

    /// Override the route name prefix for all resource actions (defaults to the resource name).
    pub fn names(mut self, name: impl Into<String>) -> Self {
        self.custom_name = Some(name.into());
        self
    }

    /// Attach middleware to all routes in this resource.
    pub fn middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.middleware_ops.extend(
            middleware
                .into_middleware_items()
                .into_iter()
                .map(MiddlewareOp::Add),
        );
        self
    }

    /// Exclude middleware aliases, groups, or instances from all routes in this resource.
    pub fn without_middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.middleware_ops.extend(
            middleware
                .into_middleware_items()
                .into_iter()
                .map(MiddlewareOp::Remove),
        );
        self
    }

    /// Commit all active resource routes into the router immediately.
    pub fn commit(&mut self) {
        if self.committed {
            return;
        }
        self.committed = true;

        let compiled_middleware = self.router.compile_route_middlewares(&self.middleware_ops);

        let param_suffix = format!("{{{}}}", self.parameter_name);
        let edit_suffix = format!("{{{}}}/edit", self.parameter_name);

        let base_name = self
            .custom_name
            .clone()
            .unwrap_or_else(|| self.resource.trim_matches('/').replace('/', "."));

        let make_route_name = |action: &str| -> String {
            match &self.base_name {
                Some(p) => {
                    if p.ends_with('.') || p.ends_with('-') {
                        format!("{p}{base_name}.{action}")
                    } else {
                        format!("{p}.{base_name}.{action}")
                    }
                }
                None => format!("{base_name}.{action}"),
            }
        };

        let route_specs: [(ResourceAction, &[Method], Option<&str>, &str); 7] = [
            (ResourceAction::Index, &[Method::Get], None, "index"),
            (
                ResourceAction::Create,
                &[Method::Get],
                Some("create"),
                "create",
            ),
            (ResourceAction::Store, &[Method::Post], None, "store"),
            (
                ResourceAction::Show,
                &[Method::Get],
                Some(param_suffix.as_str()),
                "show",
            ),
            (
                ResourceAction::Edit,
                &[Method::Get],
                Some(edit_suffix.as_str()),
                "edit",
            ),
            (
                ResourceAction::Update,
                &[Method::Put, Method::Patch],
                Some(param_suffix.as_str()),
                "update",
            ),
            (
                ResourceAction::Destroy,
                &[Method::Delete],
                Some(param_suffix.as_str()),
                "destroy",
            ),
        ];

        for (action, methods, suffix, name_suffix) in route_specs {
            if !self.actions.contains(&action) {
                continue;
            }

            let handler = (self.build_handler)(action);
            let path = join_route_path(self.base_prefix.as_deref(), &self.resource, suffix);
            let route_name = make_route_name(name_suffix);

            let route = Route::with_details(
                handler,
                &compiled_middleware,
                Some(route_name),
                self.domain.clone(),
                self.wheres.clone(),
            );

            self.router.insert_route_for_methods(methods, &path, route);
        }
    }
}

impl<'a> Drop for PendingResourceRegistration<'a> {
    fn drop(&mut self) {
        self.commit();
    }
}
