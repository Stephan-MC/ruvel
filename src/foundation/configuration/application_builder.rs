use crate::{
    console,
    foundation::{
        Application, Scheduler,
        configuration::{Middleware, Routing},
    },
    http,
    routing::Router,
    support::ServiceProvider,
};
use std::{any::type_name, sync::Arc, time::Duration};

type MiddlewareCallback = Box<dyn FnOnce(&mut Middleware)>;

pub struct ApplicationBuilder {
    app: Application,
    routings: Vec<Routing>,
    middleware_callbacks: Vec<MiddlewareCallback>,
}

impl ApplicationBuilder {
    pub fn new(app: Application) -> Self {
        Self {
            app,
            routings: Vec::new(),
            middleware_callbacks: Vec::new(),
        }
    }

    /// Register a user service provider (guaranteed to run after base providers).
    pub fn with_provider<P: ServiceProvider + 'static>(mut self, provider: P) -> Self {
        self.app.register_provider(provider);

        self
    }

    /// Register multiple user service providers in order (guaranteed to run after base providers).
    pub fn with_providers(mut self, providers: Vec<Box<dyn ServiceProvider>>) -> Self {
        for provider in providers {
            self.app.register_boxed_provider(provider);
        }
        self
    }

    pub fn tcp_no_delay(mut self, delay: bool) -> Self {
        self.app.set_tcp_no_delay(delay);

        self
    }

    /// Set the idle timeout for keep-alive connections (`Duration::ZERO` disables it).
    pub fn keep_alive_timeout(mut self, timeout: Duration) -> Self {
        self.app.set_keep_alive_timeout(timeout);

        self
    }

    /// Register routes on the router using the [`Routing`](crate::foundation::configuration::Routing) configuration builder.
    pub fn with_routing<F>(mut self, callback: F) -> Self
    where
        F: FnOnce(&mut Routing),
    {
        let mut routing = Routing::new();
        callback(&mut routing);
        self.routings.push(routing);

        self
    }

    pub fn with_events(self) -> Self {
        todo!("Not implemented");
    }

    pub fn with_commands(self) -> Self {
        todo!("Not implemented");
    }

    /// Register HTTP and Console kernels in the container and application.
    pub fn with_kernels(self) -> Self {
        self.app.container.singleton(|_| console::Kernel::default());
        self.app.container.singleton(|c| {
            http::Kernel::new(c.make::<Router>().expect("Router Not found in Container"))
        });
        self
    }

    /// Configure global middleware, groups, and aliases on the application router.
    ///
    /// Multiple calls to `with_middleware` accumulate in call order.
    pub fn with_middleware<F>(mut self, callback: F) -> Self
    where
        F: FnOnce(&mut Middleware) + 'static,
    {
        self.middleware_callbacks.push(Box::new(callback));
        self
    }

    pub fn with_scheduler<F>(self, _callback: F) -> Self
    where
        F: FnOnce(&mut Scheduler),
    {
        todo!("Not yet implemented");
    }

    pub fn create(mut self) -> Application {
        // 1. Resolve the HttpKernel from the container
        let kernel = self
            .app
            .make::<http::Kernel>()
            .unwrap_or_else(|_| panic!("{:?} must be registered", type_name::<http::Kernel>()));

        // 2. Clone the router and apply accumulated middleware callbacks once in call order
        let mut router = (*kernel.get_router()).clone();
        if !self.middleware_callbacks.is_empty() {
            let mut config = Middleware::new();
            for callback in self.middleware_callbacks.drain(..) {
                callback(&mut config);
            }
            let resolved = config.resolve();
            router.install_middleware(resolved.global, resolved.groups, resolved.aliases);
        }

        // 3. Register all accumulated routing configurations
        for routing in self.routings.drain(..) {
            routing.register(&mut router);
        }

        // 4. Share the final Router between Kernel and Container without deep-cloning
        let router_arc = Arc::new(router);
        kernel.set_router(Arc::clone(&router_arc));
        self.app.container.instance_arc(router_arc);

        self.app
    }
}
