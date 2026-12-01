use ruvel::foundation::Application;
use ruvel::http::{Kernel, Method, Middleware, Next, Request, Response};
use ruvel::routing::Router;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

struct OrderMarkerMiddleware {
    tag: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

impl Middleware for OrderMarkerMiddleware {
    fn handle<'a>(
        &'a self,
        request: Request,
        next: Next,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("before:{}", self.tag));
            let res = next.run(request).await;
            self.log.lock().unwrap().push(format!("after:{}", self.tag));
            res
        })
    }
}

struct GlobalTagMiddleware {
    val: &'static str,
}

impl Middleware for GlobalTagMiddleware {
    fn handle<'a>(
        &'a self,
        request: Request,
        next: Next,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            let res = next.run(request).await;
            res.header("X-Global-Tag", self.val)
        })
    }
}

#[tokio::test]
async fn test_static_beats_param_and_method_miss_falls_through() {
    let mut router = Router::new();
    router.get("/posts/create", |_req| async { "static:create" });
    router.get("/posts/{id}", |req| async move {
        format!("get:{}", req.param("id").unwrap_or(""))
    });
    router.post("/posts/{id}", |req| async move {
        format!("post:{}", req.param("id").unwrap_or(""))
    });

    // Exact static route beats `{id}` on GET
    let res = router
        .dispatch(Request::new(Method::Get, "/posts/create"))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"static:create");

    // Static path exists for GET only; POST must fall through to the trie and match `POST /posts/{id}`
    let res = router
        .dispatch(Request::new(Method::Post, "/posts/create"))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"post:create");

    // Numeric parameter hits dynamic GET
    let res = router
        .dispatch(Request::new(Method::Get, "/posts/42"))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"get:42");
}

#[tokio::test]
async fn test_regex_constraints_and_backtracking() {
    let mut router = Router::new();

    // Register unconstrained route first to verify constrained params take precedence
    router.get("/users/{slug}", |req| async move {
        format!("slug:{}", req.param("slug").unwrap_or(""))
    });
    // Laravel-style unanchored pattern
    router
        .get("/users/{id}", |req| async move {
            format!("num:{}", req.param("id").unwrap_or(""))
        })
        .r#where("id", "[0-9]+");

    // Custom regex pattern (8 hex chars)
    router
        .get("/items/{hex}", |req| async move {
            format!("hex:{}", req.param("hex").unwrap_or(""))
        })
        .r#where("hex", "[0-9a-f]{8}");

    // Deep backtracking: `{id}` matches segment 1, fails segment 2 (`comments`), pops, tries `{slug}`
    router.get("/teams/{id}/posts", |req| async move {
        format!("team_posts:{}", req.param("id").unwrap_or(""))
    });
    router.get("/teams/{slug}/comments", |req| async move {
        format!("team_comments:{}", req.param("slug").unwrap_or(""))
    });

    let res = router
        .dispatch(Request::new(Method::Get, "/users/123"))
        .await;
    assert_eq!(res.body, b"num:123");

    // Unanchored `[0-9]+` must not match mixed alphanumeric segments
    let res = router
        .dispatch(Request::new(Method::Get, "/users/123abc"))
        .await;
    assert_eq!(res.body, b"slug:123abc");

    let res = router
        .dispatch(Request::new(Method::Get, "/items/deadbeef"))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"hex:deadbeef");

    let res = router
        .dispatch(Request::new(Method::Get, "/items/deadbeef1"))
        .await;
    assert_eq!(res.status.code(), 404);

    let res = router
        .dispatch(Request::new(Method::Get, "/teams/alpha/comments"))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"team_comments:alpha");
}

#[tokio::test]
async fn test_precomposed_middleware_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut router = Router::new();

    let mw: Vec<Arc<dyn Middleware>> = vec![
        Arc::new(OrderMarkerMiddleware {
            tag: "first",
            log: Arc::clone(&log),
        }),
        Arc::new(OrderMarkerMiddleware {
            tag: "second",
            log: Arc::clone(&log),
        }),
    ];

    {
        let log_h = Arc::clone(&log);
        router.middleware(mw).get("/orders/{id}", move |req| {
            let log_h = Arc::clone(&log_h);
            async move {
                log_h
                    .lock()
                    .unwrap()
                    .push(format!("handler:{}", req.param("id").unwrap_or("")));
                "ok"
            }
        });
    }

    let res = router
        .dispatch(Request::new(Method::Get, "/orders/99"))
        .await;
    assert_eq!(res.body, b"ok");

    let recorded = log.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "before:first",
            "before:second",
            "handler:99",
            "after:second",
            "after:first",
        ]
    );
}

#[tokio::test]
async fn test_404_runs_global_middleware_installed_after_routes() {
    let mut router = Router::new();
    router.get("/present", |_req| async { "ok" });

    // Install global middleware after routes are registered
    router.set_middlewares(vec![Arc::new(GlobalTagMiddleware { val: "late" })]);

    let res = router.dispatch(Request::new(Method::Get, "/missing")).await;
    assert_eq!(res.status.code(), 404);
    assert_eq!(res.headers.get("X-Global-Tag"), Some("late"));
}

#[tokio::test]
async fn test_root_and_trailing_slash_variants() {
    let mut router = Router::new();
    router.get("/", |_req| async { "root" });
    router.get("/ping/", |_req| async { "pong" });

    assert_eq!(
        router.dispatch(Request::new(Method::Get, "/")).await.body,
        b"root"
    );
    assert_eq!(
        router.dispatch(Request::new(Method::Get, "")).await.body,
        b"root"
    );
    assert_eq!(
        router
            .dispatch(Request::new(Method::Get, "/ping"))
            .await
            .body,
        b"pong"
    );
    assert_eq!(
        router
            .dispatch(Request::new(Method::Get, "/ping/"))
            .await
            .body,
        b"pong"
    );
    // Double internal slash and repeated leading/trailing slashes must not match
    for bad_path in ["/ping//extra", "///", "//ping", "/ping//"] {
        assert_eq!(
            router
                .dispatch(Request::new(Method::Get, bad_path))
                .await
                .status
                .code(),
            404,
            "path={bad_path}"
        );
    }

    // Asterisk-form `*` stays distinct from origin-form `/*`
    router.options("*", |_req| async { "star-options" });
    router.get("/*", |_req| async { "slash-star-get" });

    assert_eq!(
        router
            .dispatch(Request::new(Method::Options, "*"))
            .await
            .body,
        b"star-options"
    );
    assert_eq!(
        router
            .dispatch(Request::new(Method::Options, "/*"))
            .await
            .status
            .code(),
        405
    );
    assert_eq!(
        router.dispatch(Request::new(Method::Get, "/*")).await.body,
        b"slash-star-get"
    );
    for method in [
        Method::Get,
        Method::Post,
        Method::Head,
        Method::Put,
        Method::Patch,
        Method::Delete,
        Method::Trace,
        Method::Connect,
    ] {
        assert_eq!(
            router
                .dispatch(Request::new(method, "*"))
                .await
                .status
                .code(),
            400,
            "method={method} on `*` must return 400"
        );
    }

    // Even when no `OPTIONS *` route is registered, non-OPTIONS requests on `*` return 400.
    let empty_router = Router::new();
    assert_eq!(
        empty_router
            .dispatch(Request::new(Method::Get, "*"))
            .await
            .status
            .code(),
        400
    );
    let empty_opt = empty_router
        .dispatch(Request::new(Method::Options, "*"))
        .await;
    assert_eq!(empty_opt.status.code(), 204);
    assert_eq!(
        empty_opt.headers.get("Allow"),
        Some("GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE")
    );
    assert_eq!(empty_opt.headers.get("Content-Type"), None);
    assert!(empty_opt.body.is_empty());
}

#[test]
#[should_panic(expected = "only supported for the OPTIONS method")]
fn test_asterisk_route_rejects_get_registration() {
    let mut router = Router::new();
    router.get("*", |_req| async { "bad" });
}

#[test]
#[should_panic(expected = "only supported for the OPTIONS method")]
fn test_asterisk_route_rejects_any_registration() {
    let mut router = Router::new();
    router.any("*", |_req| async { "bad" });
}

#[test]
#[should_panic(expected = "CONNECT method is not supported")]
fn test_connect_route_registration_panics() {
    let mut router = Router::new();
    router.r#match(&[Method::Connect], "/tunnel", |_req| async { "bad" });
}

#[tokio::test]
async fn test_connect_dispatch_returns_405_and_asterisk_returns_400() {
    let mut router = Router::new();
    router.get("/hello", |_req| async { "ok" });

    let unmatched = router
        .dispatch(Request::new(Method::Connect, "/unknown"))
        .await;
    assert_eq!(unmatched.status.code(), 405);
    assert_eq!(
        unmatched.headers.get("Allow"),
        Some("GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE")
    );

    let on_existing_path = router
        .dispatch(Request::new(Method::Connect, "/hello"))
        .await;
    assert_eq!(on_existing_path.status.code(), 405);
    assert_eq!(on_existing_path.headers.get("Allow"), Some("GET"));

    let on_asterisk = router.dispatch(Request::new(Method::Connect, "*")).await;
    assert_eq!(on_asterisk.status.code(), 400);
}

#[tokio::test]
async fn test_options_asterisk_returns_204_through_global_middleware_and_ignores_catchall_param() {
    struct CorsProbeMiddleware {
        seen_paths: Arc<Mutex<Vec<(Method, String)>>>,
        short_circuit_when_origin: bool,
    }

    impl Middleware for CorsProbeMiddleware {
        fn handle<'a>(
            &'a self,
            request: Request,
            next: Next,
        ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
            Box::pin(async move {
                self.seen_paths
                    .lock()
                    .unwrap()
                    .push((request.method, request.path.to_string()));
                if self.short_circuit_when_origin && request.header("Origin").is_some() {
                    return Response::no_content()
                        .header("Access-Control-Allow-Origin", "https://example.com");
                }
                next.run(request)
                    .await
                    .header("Access-Control-Allow-Origin", "*")
            })
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut router = Router::new();
    // Wildcard parameter routes must never hijack or 405 `OPTIONS *`.
    router.get("/{slug}", |_req| async { "slug-get" });
    router.any("/{other}", |_req| async { "catch-any" });
    router.set_middlewares(vec![Arc::new(CorsProbeMiddleware {
        seen_paths: Arc::clone(&seen),
        short_circuit_when_origin: false,
    })]);

    let res = router.dispatch(Request::new(Method::Options, "*")).await;
    assert_eq!(res.status.code(), 204);
    assert_eq!(
        res.headers.get("Allow"),
        Some("GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE")
    );
    assert_eq!(res.headers.get("Access-Control-Allow-Origin"), Some("*"));
    assert_eq!(res.headers.get("Content-Type"), None);
    assert!(res.body.is_empty());
    assert_eq!(*seen.lock().unwrap(), vec![(Method::Options, "*".into())]);

    // Global middleware can also inspect/short-circuit `OPTIONS *` (e.g., strict CORS check).
    router.set_middlewares(vec![Arc::new(CorsProbeMiddleware {
        seen_paths: Arc::clone(&seen),
        short_circuit_when_origin: true,
    })]);
    let mut cors_req = Request::new(Method::Options, "*");
    cors_req.headers.insert("Origin", "https://example.com");
    let cors_res = router.dispatch(cors_req).await;
    assert_eq!(cors_res.status.code(), 204);
    assert_eq!(
        cors_res.headers.get("Access-Control-Allow-Origin"),
        Some("https://example.com")
    );
}

#[test]
#[should_panic(expected = "Invalid route parameter segment")]
fn test_malformed_param_segment_panics_at_registration() {
    let mut router = Router::new();
    router.get("/items/{a}-{b}", |_req| async { "bad" });
}

#[test]
#[should_panic(expected = "exceeds the maximum")]
fn test_too_many_route_params_panics_at_registration() {
    let mut router = Router::new();
    router.get(
        "/{p1}/{p2}/{p3}/{p4}/{p5}/{p6}/{p7}/{p8}/{p9}",
        |_req| async { "too many" },
    );
}

#[tokio::test]
async fn test_api_resource_accepts_non_numeric_ids() {
    struct SlugPostController;
    impl ruvel::http::Controller for SlugPostController {
        async fn show(&self, req: Request) -> impl ruvel::contracts::support::Responsable {
            format!("post:{}", req.param("id").unwrap_or(""))
        }
    }

    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router.api_resource("posts", SlugPostController);
            });
        })
        .create();

    let kernel = app.make::<Kernel>().unwrap();
    let res = kernel
        .handle(Request::new(
            Method::Get,
            "/posts/550e8400-e29b-41d4-a716-446655440000",
        ))
        .await;
    assert_eq!(res.status.code(), 200);
    assert_eq!(res.body, b"post:550e8400-e29b-41d4-a716-446655440000");
}

#[tokio::test]
async fn test_head_options_trace_and_connect_routes() {
    let mut router = Router::new();
    router.get("/only-get", |_req| async { "get" });
    router.head("/status", |_req| async { "head:static" });
    router.options("/cors/{resource}", |req| async move {
        format!("options:{}", req.param("resource").unwrap_or(""))
    });
    router.trace("/echo", |_req| async { "trace:static" });

    // HEAD does not implicitly fall back to GET; path exists for GET -> 405 + Allow: GET
    let head_miss = router
        .dispatch(Request::new(Method::Head, "/only-get"))
        .await;
    assert_eq!(head_miss.status.code(), 405);
    assert_eq!(head_miss.headers.get("Allow"), Some("GET"));

    let head_hit = router.dispatch(Request::new(Method::Head, "/status")).await;
    assert_eq!(head_hit.status.code(), 200);
    assert_eq!(head_hit.body, b"head:static");

    let options_hit = router
        .dispatch(Request::new(Method::Options, "/cors/users"))
        .await;
    assert_eq!(options_hit.status.code(), 200);
    assert_eq!(options_hit.body, b"options:users");

    let trace_hit = router.dispatch(Request::new(Method::Trace, "/echo")).await;
    assert_eq!(trace_hit.status.code(), 200);
    assert_eq!(trace_hit.body, b"trace:static");
}
