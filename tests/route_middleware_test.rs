use ruvel::foundation::Application;
use ruvel::http::{Method, Middleware, Next, Request, Response};
use ruvel::routing::RouteRegistrar;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct HeaderMiddleware {
    key: &'static str,
    val: &'static str,
}

impl Middleware for HeaderMiddleware {
    fn handle<'a>(
        &'a self,
        request: Request,
        next: Next,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            let res = next.run(request).await;
            res.header(self.key, self.val)
        })
    }
}

struct CounterMiddleware {
    count: Arc<AtomicUsize>,
}

impl Middleware for CounterMiddleware {
    fn handle<'a>(
        &'a self,
        request: Request,
        next: Next,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
            next.run(request).await
        })
    }
}

#[tokio::test]
async fn test_route_level_middleware_with_alias() {
    let app = Application::configure("")
        .with_middleware(|m| {
            m.alias(
                "auth",
                HeaderMiddleware {
                    key: "X-Auth",
                    val: "passed",
                },
            );
        })
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .get("/dashboard", |_req| async { "secret data" })
                    .middleware("auth");
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/dashboard");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"secret data");
    assert_eq!(res.headers.get("X-Auth"), Some("passed"));
}

#[tokio::test]
async fn test_route_level_middleware_with_direct_instance() {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .get("/profile", |_req| async { "profile data" })
                    .middleware(Arc::new(HeaderMiddleware {
                        key: "X-Profile",
                        val: "loaded",
                    }));
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/profile");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"profile data");
    assert_eq!(res.headers.get("X-Profile"), Some("loaded"));
}

#[tokio::test]
async fn test_route_level_middleware_slice_and_chaining() {
    let app = Application::configure("")
        .with_middleware(|m| {
            m.alias(
                "first",
                HeaderMiddleware {
                    key: "X-First",
                    val: "1",
                },
            );
            m.alias(
                "second",
                HeaderMiddleware {
                    key: "X-Second",
                    val: "2",
                },
            );
            m.alias(
                "third",
                HeaderMiddleware {
                    key: "X-Third",
                    val: "3",
                },
            );
        })
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .get("/chained", |_req| async { "chain" })
                    .middleware(["first", "second"])
                    .middleware("third");
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/chained");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"chain");
    assert_eq!(res.headers.get("X-First"), Some("1"));
    assert_eq!(res.headers.get("X-Second"), Some("2"));
    assert_eq!(res.headers.get("X-Third"), Some("3"));
}

#[tokio::test]
async fn test_without_middleware() {
    let app = Application::configure("")
        .with_middleware(|m| {
            m.alias(
                "auth",
                HeaderMiddleware {
                    key: "X-Auth",
                    val: "passed",
                },
            );
            m.alias(
                "log",
                HeaderMiddleware {
                    key: "X-Log",
                    val: "logged",
                },
            );
        })
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .get("/excluded", |_req| async { "excluded" })
                    .middleware(["auth", "log"])
                    .without_middleware("log");
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/excluded");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"excluded");
    assert_eq!(res.headers.get("X-Auth"), Some("passed"));
    assert_eq!(res.headers.get("X-Log"), None);
}

#[tokio::test]
async fn test_fluent_group_and_counter_middleware() {
    let counter = Arc::new(AtomicUsize::new(0));

    let app = Application::configure("")
        .with_routing({
            let counter = Arc::clone(&counter);
            move |routing| {
                routing.web({
                    let counter = Arc::clone(&counter);
                    move |router| {
                        router.prefix("api").group(|router| {
                            router
                                .get("/counter", |_req| async { "ok" })
                                .middleware(Arc::new(CounterMiddleware {
                                    count: Arc::clone(&counter),
                                }));
                        });
                    }
                });
            }
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/api/counter");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"ok");
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_route_prefix_and_group_prefix() {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router.prefix("v1").group(|router| {
                    router.get("/users", |_req| async { "users list" });
                });
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/v1/users");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"users list");
}

#[tokio::test]
async fn test_route_naming() {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .get("/named", |_req| async { "named route" })
                    .name("test.named");
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let req = Request::new(Method::Get, "/named");
    let res = kernel.handle(req).await;

    assert_eq!(res.body, b"named route");
}

#[tokio::test]
async fn test_any_method() {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router.any("/any", |_req| async { "any response" });
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    for &method in &[
        Method::Get,
        Method::Head,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
        Method::Options,
    ] {
        let req = Request::new(method, "/any");
        let res = kernel.handle(req).await;
        assert_eq!(res.status.code(), 200);
        assert_eq!(res.body, b"any response");
    }

    for &method in &[Method::Trace, Method::Connect] {
        let req = Request::new(method, "/any");
        let res = kernel.handle(req).await;
        assert_eq!(res.status.code(), 405);
        assert!(res.headers.get("Allow").is_some());
    }
}

#[tokio::test]
async fn test_route_registrar_attribute_first_and_group_middleware() {
    let app = Application::configure("")
        .with_middleware(|m| {
            m.alias(
                "auth",
                HeaderMiddleware {
                    key: "X-Auth",
                    val: "ok",
                },
            );
            m.alias(
                "audit",
                HeaderMiddleware {
                    key: "X-Audit",
                    val: "logged",
                },
            );
        })
        .with_routing(|routing| {
            routing.web(|router| {
                router
                    .middleware(["auth", "audit"])
                    .prefix("admin")
                    .domain("admin.example.com")
                    .name("admin.")
                    .where_number("id")
                    .group(|router| {
                        router
                            .without_middleware("audit")
                            .get("/users/{id}", |req| async move {
                                format!("user:{}", req.param("id").unwrap_or("0"))
                            })
                            .name("users.show");

                        router.prefix("v1").group(|router| {
                            router
                                .post("/posts/{slug}", |_req| async { "created" })
                                .where_alpha("slug");
                        });
                    });
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    // Missing or mismatched Host header must NOT match domain-scoped routes.
    let no_host = kernel
        .handle(Request::new(Method::Get, "/admin/users/42"))
        .await;
    assert_eq!(no_host.status.code(), 404);

    let mut wrong_host_req = Request::new(Method::Get, "/admin/users/42");
    wrong_host_req.headers.set("Host", "other.example.com");
    let wrong_host = kernel.handle(wrong_host_req).await;
    assert_eq!(wrong_host.status.code(), 404);

    // Matching Host (including port & mixed case) matches the domain-scoped route.
    let mut admin_get = Request::new(Method::Get, "/admin/users/42");
    admin_get.headers.set("Host", "ADMIN.EXAMPLE.COM:8080");
    let res = kernel.handle(admin_get).await;
    assert_eq!(res.body, b"user:42");
    assert_eq!(res.headers.get("X-Auth"), Some("ok"));
    assert_eq!(res.headers.get("X-Audit"), None);

    let mut admin_post = Request::new(Method::Post, "/admin/v1/posts/hello");
    admin_post.headers.set("Host", "admin.example.com");
    let res_post = kernel.handle(admin_post).await;
    assert_eq!(res_post.body, b"created");
    assert_eq!(res_post.headers.get("X-Auth"), Some("ok"));
    assert_eq!(res_post.headers.get("X-Audit"), Some("logged"));
}

#[tokio::test]
async fn test_domain_isolation_and_multiple_with_middleware_and_providers() {
    use ruvel::container::Container;
    use ruvel::support::ServiceProvider;

    struct UserProviderA;
    impl ServiceProvider for UserProviderA {
        fn register(&self, container: &mut Container) {
            // Base providers (including Router) must already be registered before user providers.
            assert!(container.make::<ruvel::routing::Router>().is_ok());
            container.instance("from-user-provider-a".to_string());
        }
    }

    let shared_mw: Arc<dyn Middleware> = Arc::new(HeaderMiddleware {
        key: "X-Shared",
        val: "yes",
    });
    let shared_for_group = Arc::clone(&shared_mw);
    let shared_for_exclude = Arc::clone(&shared_mw);

    let app = Application::configure("")
        .with_providers(vec![Box::new(UserProviderA)])
        .with_middleware(|m| {
            m.alias(
                "first",
                HeaderMiddleware {
                    key: "X-First",
                    val: "1",
                },
            );
            m.group("api_shared", vec![shared_for_group]);
        })
        .with_middleware(|m| {
            // Second with_middleware call must accumulate rather than overwrite the first.
            m.alias(
                "second",
                HeaderMiddleware {
                    key: "X-Second",
                    val: "2",
                },
            );
        })
        .with_routing(|routing| {
            routing.web(move |router| {
                router
                    .domain("a.example.com")
                    .get("/info", |_req| async { "domain-a" })
                    .middleware(["first", "second"]);
                router
                    .domain("b.example.com")
                    .get("/info", |_req| async { "domain-b" });
                router
                    .get("/no-shared", |_req| async { "ok" })
                    .middleware("api_shared")
                    .without_middleware(shared_for_exclude);
            });
        })
        .create();

    assert_eq!(
        app.make::<String>().unwrap().as_str(),
        "from-user-provider-a"
    );

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    let mut req_a = Request::new(Method::Get, "/info");
    req_a.headers.set("Host", "a.example.com");
    let res_a = kernel.handle(req_a).await;
    assert_eq!(res_a.body, b"domain-a");
    assert_eq!(res_a.headers.get("X-First"), Some("1"));
    assert_eq!(res_a.headers.get("X-Second"), Some("2"));

    let mut req_b = Request::new(Method::Get, "/info");
    req_b.headers.set("Host", "b.example.com");
    let res_b = kernel.handle(req_b).await;
    assert_eq!(res_b.body, b"domain-b");
    assert_eq!(res_b.headers.get("X-First"), None);

    // Excluding an Arc<dyn Middleware> instance removes it even when inherited from a group.
    let res_ex = kernel.handle(Request::new(Method::Get, "/no-shared")).await;
    assert_eq!(res_ex.body, b"ok");
    assert_eq!(res_ex.headers.get("X-Shared"), None);
}

#[test]
#[should_panic(expected = "Invalid route domain")]
fn test_invalid_route_domain_rejects_scheme_or_port() {
    let mut router = ruvel::routing::Router::new();
    router
        .domain("https://example.com:8080")
        .get("/", |_req| async { "bad" });
}

#[test]
#[should_panic(expected = "Invalid route domain")]
fn test_invalid_route_domain_rejects_single_label() {
    let mut router = ruvel::routing::Router::new();
    router.domain("localhost").get("/", |_req| async { "bad" });
}

#[test]
#[should_panic(expected = "Invalid route domain")]
fn test_invalid_route_domain_rejects_ipv4() {
    let mut router = ruvel::routing::Router::new();
    router.domain("127.0.0.1").get("/", |_req| async { "bad" });
}

#[tokio::test]
async fn test_trailing_slash_normalization() {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router.get("/", |_req| async { "root" });
                router.get("/users", |_req| async { "users" });
                router.get("/posts/", |_req| async { "posts" });
                router.prefix("api/").group(|router| {
                    router.get("/items/{id}/", |req| async move {
                        format!("item:{}", req.param("id").unwrap_or("0"))
                    });
                });
            });
        })
        .create();

    let kernel = app.make::<ruvel::http::Kernel>().unwrap();

    // Root route
    let res_root = kernel.handle(Request::new(Method::Get, "/")).await;
    assert_eq!(res_root.body, b"root");

    // Registered without trailing slash, requested with trailing slash
    let res_users_slash = kernel.handle(Request::new(Method::Get, "/users/")).await;
    assert_eq!(res_users_slash.body, b"users");

    // Registered with trailing slash, requested both ways
    let res_posts = kernel.handle(Request::new(Method::Get, "/posts")).await;
    assert_eq!(res_posts.body, b"posts");
    let res_posts_slash = kernel.handle(Request::new(Method::Get, "/posts/")).await;
    assert_eq!(res_posts_slash.body, b"posts");

    // Parameterized route inside a group requested with trailing slash
    let res_item = kernel
        .handle(Request::new(Method::Get, "/api/items/99/"))
        .await;
    assert_eq!(res_item.body, b"item:99");
}
