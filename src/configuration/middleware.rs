use std::any::TypeId;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::http::Middleware as HttpMiddleware;

struct Layer {
    id: TypeId,
    middleware: Arc<dyn HttpMiddleware>,
}

impl Layer {
    fn new<M: HttpMiddleware + 'static>(middleware: M) -> Self {
        Self {
            id: TypeId::of::<M>(),
            middleware: Arc::new(middleware),
        }
    }
}

/// Laravel-style middleware configuration.
///
/// Global middleware run on every request from front to back. Operations
/// (`append`, `prepend`, `remove`, `replace`) apply immediately in call order.
/// Groups and aliases are attached to routes.
#[derive(Default)]
pub struct Middleware {
    global: VecDeque<Layer>,
    groups: HashMap<String, Vec<Arc<dyn HttpMiddleware>>>,
    aliases: HashMap<String, Arc<dyn HttpMiddleware>>,
}

/// Middleware installed on the router.
pub(crate) struct ResolvedMiddleware {
    pub global: Vec<Arc<dyn HttpMiddleware>>,
    pub groups: HashMap<String, Vec<Arc<dyn HttpMiddleware>>>,
    pub aliases: HashMap<String, Arc<dyn HttpMiddleware>>,
}

impl Middleware {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add middleware to the end of the global stack.
    pub fn append(&mut self, middleware: impl HttpMiddleware + 'static) -> &mut Self {
        self.global.push_back(Layer::new(middleware));
        self
    }

    /// Add middleware to the front of the global stack.
    ///
    /// The most recently prepended layer runs first.
    pub fn prepend(&mut self, middleware: impl HttpMiddleware + 'static) -> &mut Self {
        self.global.push_front(Layer::new(middleware));
        self
    }

    /// Drop every global layer of type `T`.
    pub fn remove<T: HttpMiddleware + 'static>(&mut self) -> &mut Self {
        let target = TypeId::of::<T>();
        self.global.retain(|layer| layer.id != target);
        self
    }

    /// Replace every global layer of type `T` with `middleware`.
    pub fn replace<T, R>(&mut self, middleware: R) -> &mut Self
    where
        T: HttpMiddleware + 'static,
        R: HttpMiddleware + 'static,
    {
        let target = TypeId::of::<T>();
        let replacement_id = TypeId::of::<R>();
        let replacement: Arc<dyn HttpMiddleware> = Arc::new(middleware);
        for layer in &mut self.global {
            if layer.id == target {
                layer.id = replacement_id;
                layer.middleware = Arc::clone(&replacement);
            }
        }
        self
    }

    /// Register a named group. A group expands to these layers, in order.
    pub fn group(&mut self, group: &str, middlewares: Vec<Arc<dyn HttpMiddleware>>) -> &mut Self {
        self.groups.insert(group.to_string(), middlewares);
        self
    }

    /// Register a single middleware under a route name.
    pub fn alias(&mut self, name: &str, middleware: impl HttpMiddleware + 'static) -> &mut Self {
        self.aliases.insert(name.to_string(), Arc::new(middleware));
        self
    }

    pub(crate) fn resolve(self) -> ResolvedMiddleware {
        ResolvedMiddleware {
            global: self
                .global
                .into_iter()
                .map(|layer| layer.middleware)
                .collect(),
            groups: self.groups,
            aliases: self.aliases,
        }
    }
}
