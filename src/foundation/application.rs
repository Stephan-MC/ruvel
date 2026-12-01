use std::env;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;

use crate::constants::KEEP_ALIVE_TIMEOUT_SECS;
use crate::container::Container;
use crate::database::{DatabaseManager, DatabaseServiceProvider};
use crate::events::EventServiceProvider;
use crate::foundation::Scheduler;
use crate::foundation::configuration::ApplicationBuilder;
use crate::http::{Kernel, server::Server};
use crate::routing::{Router, RoutingServiceProvider};
use crate::support::{LogServiceProvider, ServiceProvider};

pub struct Application {
    pub version: &'static str,
    pub container: Container,
    pub scheduler: Scheduler,
    pub providers: Vec<Box<dyn ServiceProvider>>,
    booted: bool,
    /// Used to enable or disable TCP_NODELAY on accepted sockets.
    tcp_no_delay: bool,
    /// Idle timeout for keep-alive connections (`Duration::ZERO` disables it).
    keep_alive_timeout: Duration,
}

impl Default for Application {
    fn default() -> Self {
        Self::new("")
    }
}

impl Application {
    pub fn new(_base_path: &str) -> Self {
        let mut app = Self {
            version: "0.19.0", // x-release-please-version
            container: Container::new(),
            providers: Vec::new(),
            scheduler: Scheduler::default(),
            booted: false,
            tcp_no_delay: true,
            keep_alive_timeout: Duration::from_secs(KEEP_ALIVE_TIMEOUT_SECS as u64),
        };

        app.register_base_bindings();
        app.register_base_service_providers();
        app.register_core_container_aliases();

        app
    }

    /// Register the basic bindings into the container.
    pub fn register_base_bindings(&mut self) {
        // Resolve the live container handle without creating an Arc reference cycle.
        self.container.bind(|c: &Container| c.clone());
    }

    /// Register the base service providers for the application.
    pub fn register_base_service_providers(&mut self) {
        self.register_provider(EventServiceProvider);
        self.register_provider(LogServiceProvider);
        self.register_provider(RoutingServiceProvider);

        let db_provider = Box::new(DatabaseServiceProvider);
        // Synchronously initialize the database service provider bindings into container
        let db_manager = Arc::new(DatabaseManager::new());
        DatabaseManager::register_global(Arc::clone(&db_manager));
        self.container.instance((*db_manager).clone());
        self.providers.push(db_provider);
    }

    /// Register the core class aliases in the container.
    pub fn register_core_container_aliases(&mut self) {
        self.container.alias::<Container>("app");
        self.container.alias::<DatabaseManager>("db");
        self.container.alias::<Router>("router");
        self.container.alias::<Kernel>("kernel");
    }

    /// Configure the application and register default kernels.
    pub fn configure(base_path: &str) -> ApplicationBuilder {
        ApplicationBuilder::new(Self::new(base_path)).with_kernels()
    }

    /// Register a boxed service provider with the application, invoking `register`
    /// immediately (and `boot` immediately if the application has already booted).
    pub(crate) fn register_boxed_provider(
        &mut self,
        provider: Box<dyn ServiceProvider>,
    ) -> &mut Self {
        // 1. Run the register method immediately upon binding
        provider.register(&mut self.container);

        // 2. If the application is already booted, boot this provider immediately
        if self.booted {
            let kernel = self
                .make::<Kernel>()
                .expect("Kernel not found in container");
            let mut router_clone = (*kernel.get_router()).clone();
            provider.boot(&self.container, &mut router_clone);
            let final_router = Arc::new(router_clone);
            kernel.set_router(Arc::clone(&final_router));
            self.container.instance_arc(final_router);
        }

        self.providers.push(provider);

        self
    }

    /// Register a service provider with the application.
    /// This immediately calls the provider's `register` method.
    pub fn register_provider<P: ServiceProvider + 'static>(&mut self, provider: P) -> &mut Self {
        self.register_boxed_provider(Box::new(provider))
    }

    pub fn set_tcp_no_delay(&mut self, delay: bool) -> &mut Self {
        self.tcp_no_delay = delay;

        self
    }

    /// Set the idle timeout for keep-alive connections (`Duration::ZERO` disables it).
    pub fn set_keep_alive_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.keep_alive_timeout = timeout;

        self
    }

    /// Boot the application's service providers.
    /// This loops through all registered providers and calls their `boot` methods.
    pub fn boot(&mut self) {
        if self.booted {
            return;
        }

        let kernel = self
            .make::<Kernel>()
            .expect("Kernel not found in container");
        let mut router_clone = (*kernel.get_router()).clone();

        for provider in &self.providers {
            provider.boot(&self.container, &mut router_clone);
        }

        let final_router = Arc::new(router_clone);
        kernel.set_router(Arc::clone(&final_router));
        self.container.instance_arc(final_router);

        self.booted = true;
    }

    /// Resolve an instance of type `T` from the application container.
    /// Equivalent to Laravel's `$app->make()`.
    pub fn make<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, String> {
        self.container.make()
    }

    pub async fn handle_requests(self) -> Result<(), Box<dyn Error>> {
        let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = env::var("PORT")
            .unwrap_or_else(|_| "7883".to_string())
            .parse::<u16>()?;
        self.listen(host, port).await
    }

    /// Start the TCP listener (analogous to `public/index.php` `$kernel->handle()`).
    async fn listen(self, host: String, port: u16) -> Result<(), Box<dyn Error>> {
        let addr = format!("{}:{}", host, port);
        let listener = TcpListener::bind(&addr).await?;
        println!("🚀 Ruvel native server running on http://{}", addr);

        self.serve(listener).await
    }

    /// Boot service providers and serve HTTP/1.x connections on an already-bound [`TcpListener`].
    pub async fn serve(mut self, listener: TcpListener) -> Result<(), Box<dyn Error>> {
        self.boot();

        let kernel: Arc<Kernel> = match self.make::<Kernel>() {
            Ok(k) => k,
            Err(e) => panic!("Failed to resolve Kernel from container: {}", e),
        };

        Server::new(kernel, self.tcp_no_delay, self.keep_alive_timeout)
            .serve(listener)
            .await
    }
}
