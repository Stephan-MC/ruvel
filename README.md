# Ruvel

[![Rust](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](LICENSE)

> **This framework is not ready for production.**
>
> Ruvel `0.14.x` is an early preview. Routing, middleware, the service container, resource controllers, and a native HTTP/1.1 server are far enough along to try locally. Authentication, validation, sessions, TLS, and several builder hooks are missing or panic when called. Do not deploy an application built on Ruvel.

Ruvel is an asynchronous web framework for Rust (Edition 2024), shaped after Laravel. It runs on [Tokio](https://tokio.rs/) and aims for the same split Laravel uses: service providers, an IoC container, HTTP/Console kernels, onion middleware pipelines, resource controllers, and a `Responsable` contract.

---

## Implemented

### Routing

`Router` implements the `RouteRegistrar` trait and uses a custom segment-based tree (`Segment`) with an O(1) static fast-path, supporting parameter constraints (`r#where`, `where_number`, `where_alpha`), domain-scoped route tables, pre-composed middleware chains, single-pass `405 Method Not Allowed` (`Allow` header) resolution, and backtracking.

- Verbs & methods on `RouteRegistrar`: `get`, `post`, `put`, `delete`, `patch`, `head`, `options`, `trace`, `any`, `r#match`, `resource`, and `api_resource`, plus fluent route/group attributes (`domain`, `prefix`, `name`, `middleware`, `without_middleware`), returning `PendingRouteRegistrar` (with `r#where`, `where_number`, `where_alpha`, and `.group(...)`) or `PendingResourceRegistration`.
- Asterisk-form `*` routes are supported exclusively for `OPTIONS`: registering `*` with any other method panics at startup, `OPTIONS *` requests return `204 No Content` with `Allow: GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, TRACE` by default (passing through global middleware, overridable via `router.options("*", ...)`), and non-`OPTIONS` requests targeting `*` return `400 Bad Request`.
- `CONNECT` is intentionally unsupported and rejected at the HTTP layer with `405 Method Not Allowed`.
- Domain routing (`.domain("api.example.com")`) validates normal DNS domain/subdomain syntax at registration time, normalizes to ASCII lowercase, partitions routes per domain, and matches incoming `Host` headers (ignoring optional `:port` and case) during dispatch.
- Path parameters use `{name}` segments (validated fail-fast at registration). A match fills `Request::params`, and `Request::param("id")` reads one value.
- The query string is split off the path and kept raw on `Request::query`. The router matches the path only.
- `Request::input("key")` looks up request input as `Option<serde_json::Value>` from `application/json` (via streaming single-key deserialization) or `application/x-www-form-urlencoded` bodies first, falling back to `Request::query`. Typed helpers (`u8`, `u16`, `u32`, `u64`, `usize`, `i8`, `i16`, `i32`, `i64`, `isize`, `f32`, `f64`, `bool`, `string`) convert matching values or return `None`.
- `router.middleware("auth").group(...)` or `router.prefix("api").group(...)` attaches middleware or prefixes to the routes registered inside the closure. Names are resolved when the route is registered; an unknown alias or group panics at startup.
- `.without_middleware(...)` excludes aliases, groups, group members, direct `Arc<dyn Middleware>` instances, or global middleware instances in call order.
- A missing route returns `404 Not Found`; a matching path with an unregistered method returns `405 Method Not Allowed` with an `Allow` header. Global middleware runs on both.
- A route with an empty pipeline skips the middleware machinery and calls the handler directly.
- A handler may return any type that implements `Responsable`.

`ApplicationBuilder::with_routing` configures `web`, `api` (default `api_prefix = "api"`, auto-attaching an `"api"` middleware group if defined), `health`, `commands`, `channels`, `using`, and `then`. Middleware configured via `.with_middleware(...)` (multiple calls accumulate in order) is installed on the router before routing callbacks run.

```rust
use ruvel::foundation::Application;
use ruvel::routing::RouteRegistrar;

let app = Application::configure("")
    .with_middleware(|middleware| {
        middleware.alias("auth", Auth); // Auth: impl Middleware
    })
    .with_routing(|routing| {
        routing.web(|router| {
            router.get("/posts/{id}", |req| async move {
                format!("Post {}", req.param("id").unwrap_or("unknown"))
            });

            router
                .domain("admin.example.com")
                .middleware("auth")
                .group(|router| {
                    router.post("/posts", |_req| async { "created" });
                });
        });
    })
    .create();
```

### Middleware

The pipeline is the Laravel onion. Each layer receives the request and a `Next`. Calling `next.run(request).await` continues inward. The handler runs when the stack is exhausted. The response walks back out through the layers that called `next`.

The `Middleware` trait is object-safe. `handle` returns a `BoxFuture<'a, Response>`:

```rust
use ruvel::http::{BoxFuture, Middleware, Next, Request, Response};

struct RequestId;

impl Middleware for RequestId {
    fn handle<'a>(&'a self, request: Request, next: Next) -> BoxFuture<'a, Response> {
        Box::pin(async move {
            next.run(request).await.header("X-Request-Id", "1")
        })
    }
}
```

`ApplicationBuilder::with_middleware` is the configuration surface, in the same spirit as Laravel's `bootstrap/app.php` middleware callback:

| Method | Effect |
| --- | --- |
| `append` | Add a layer at the end of the global stack. |
| `prepend` | Add a layer at the front. The latest prepend runs first. |
| `remove::<T>()` | Drop every global layer of type `T` currently in the stack. |
| `replace::<T, _>(middleware)` | Swap every global layer of type `T` currently in the stack. |
| `alias(name, middleware)` | Register one layer under a route name. |
| `group(name, layers)` | Register an ordered list under a route name. |

Global operations (`append`, `prepend`, `remove`, `replace`) apply immediately in call order, and multiple `.with_middleware(...)` calls accumulate on the same configuration. Groups and aliases are not part of the global stack; they are resolved onto a route when that route names them.

There is no `terminate` hook, and aliases do not take parameters (`auth:api` is not parsed).

### Service container

`ruvel::container::Container` is a type-keyed, lock-free IoC container backed by `arc-swap` (`rcu` updates on writes, lock-free reads on resolve) with circular dependency detection.

| Method | Laravel equivalent | Behavior |
| --- | --- | --- |
| `bind` | `$container->bind()` | Store a factory `Fn(&Container) -> T`. `make` calls it on every resolve. |
| `singleton` | `$container->singleton()` | Store a lazy factory `Fn(&Container) -> T`, instantiated once and shared via `Arc`. |
| `instance` / `instance_arc` | `$container->instance()` | Store a pre-built value or existing `Arc<T>` directly. |
| `alias` | `$container->alias()` | Map a string name to a `TypeId`. |
| `make::<T>()` | `$container->make()` | Resolve `T`. |
| `make_alias::<T>(name)` | resolve by alias | Validate target type `T` and resolve the service registered under `name`. |
| `before_resolving` / `after_resolving` | resolution hooks | Register callbacks invoked before/after resolving `T`. |

```rust
use ruvel::container::Container;
use std::sync::Arc;

struct AppConfig {
    url: String,
}

let container = Container::new();
container.singleton(|_| AppConfig {
    url: "sqlite::memory:".into(),
});

let cfg: Arc<AppConfig> = container.make()?;
```

`ServiceProvider` is synchronous and follows Laravel's two phases:

1. `register(&self, container: &mut Container)` runs immediately when the provider is added. Base providers always register before user providers passed to `with_provider` / `with_providers`.
2. `boot(&self, container: &Container, router: &mut Router)` runs after every provider has been registered, when the application boots or starts serving. It can resolve services and register routes. The default `boot` does nothing.

```rust
use ruvel::container::Container;
use ruvel::routing::Router;
use ruvel::support::ServiceProvider;

pub struct AppServiceProvider;

impl ServiceProvider for AppServiceProvider {
    fn register(&self, container: &mut Container) {
        container.singleton(|_| AppConfig {
            url: "sqlite::memory:".into(),
        });
    }

    fn boot(&self, _container: &Container, router: &mut Router) {
        router.get("/health", |_req| async { "ok" });
    }
}
```

Attach providers with `ApplicationBuilder::with_provider` or `ApplicationBuilder::with_providers`. The container is not automatically injected into route closures or controller methods.

### Controllers

`ruvel::http::Controller` mirrors a Laravel resource controller. Each action takes a `Request` and returns `impl Responsable`. Override the actions you need; the others answer `501 Not Implemented`.

| Action | Route |
| --- | --- |
| `index` | `GET /resources` |
| `create` | `GET /resources/create` |
| `store` | `POST /resources` |
| `show` | `GET /resources/{id}` |
| `edit` | `GET /resources/{id}/edit` |
| `update` | `PUT` / `PATCH /resources/{id}` |
| `destroy` | `DELETE /resources/{id}` |

```rust
use ruvel::contracts::support::Responsable;
use ruvel::http::{Controller, Request, Status};

pub struct ArticleController;

impl Controller for ArticleController {
    async fn index(&self, _req: Request) -> impl Responsable {
        "<h1>Articles</h1>"
    }

    async fn store(&self, _req: Request) -> impl Responsable {
        (Status::Created, "<p>Article published</p>")
    }
}
```

Register resources fluently via `router.resource("articles", ArticleController)` or `router.api_resource("articles", ArticleController)` (omitting `create` and `edit`), with `.only(...)`, `.except(...)`, `.parameter(...)`, `.names(...)`, `.middleware(...)`, and `.without_middleware(...)`.

### Also in place

- **Application lifecycle.** `Application::configure(base_path)` returns an `ApplicationBuilder` with default HTTP & Console kernels pre-registered (`with_kernels`). `with_provider`, `with_providers`, `with_routing`, `with_middleware`, `tcp_no_delay`, and `keep_alive_timeout` shape it. `create()` returns the `Application`. `handle_requests()` (binding `HOST`/`PORT`, default `0.0.0.0:7883`) or `serve(listener)` boots every provider, then accepts TCP connections.
- **HTTP/1.1 parser & server policy separation.** Requests are parsed by a zero-dependency runtime-dispatched SIMD/SWAR (`AVX-512BW+VL` / `AVX2` / `SSE2` / scalar) HTTP/1.x parser (`http::parser::h1::Conn`) with zero-copy `(u32, u32)` span heads, tiered header buffer growth, geometric body growth, automatic idle shrinking, and a hardened `HEX_LUT` + SWAR in-place chunked transfer decoder. Connections support HTTP/1.1 keep-alive with a lazy zero-hot-path-overhead idle timeout (clean close when idle between requests, `408 Request Timeout` when stalled mid-request), HTTP/1.0 `Connection: keep-alive` echo, `Connection: close`, `Expect: 100-continue`, hybrid flush-on-`Pending` pipelined response batching, zero-copy vectored writes (`write_vectored`) for large responses, and arbitrary TCP fragmentation. Parser and buffer limits are configured at compile time in `constants` (`RV_REQUEST_BUFFER_SIZE` default 4 KiB, `RV_REQUEST_LINE_SIZE` default 8 KiB for the request line → `414` / `501` / `400`, `RV_REQUEST_HEADER_SIZE` default 8 KiB strictly for headers excluding the request line → `431`, `RV_REQUEST_BODY_SIZE` default 4 KiB initial eager body buffer hint, `RV_MAX_REQUEST_BODY_SIZE` default 2 MiB → `413`, `RV_RESPONSE_BUFFER_SIZE` default 4 KiB, `RV_KEEP_ALIVE_TIMEOUT_SECS` default 5s / `0` disables, `RV_MAX_ROUTE_PARAMS` default 4, and `RV_MAX_REQUEST_HEADERS` default 64). `Method::from_bytes` returns `Option<Method>` across all 9 standard methods, and pure parsing APIs (`Request::capture`, `h1::Head::parse`, `h1::parse_slice`, `h1::Conn::try_next_request`) perform wire syntax & framing checks only; the server policy layer (`http::server::validate`) enforces request-line-first server policy (`400` including `PRI * HTTP/2.0`, non-`OPTIONS` `*` targets, `authority-form` for non-`CONNECT`, missing/invalid/duplicate `Host`, and deprecated `Transfer-Encoding: identity`; `405` for `CONNECT`; `417` for unsupported `Expect`; `501` for unknown methods; `505` for unsupported HTTP versions) and closes the connection on error.
- **`Responsable`.** Route handlers can return `&'static str`, `String`, `Cow<str>`, `Box<str>`, `Vec<u8>`, `&'static [u8]`, `Response`, `()`, `(Status, T)`, or `(u16, T)` (falling back to `500` for unmapped codes). Strings become `200 OK` with `Content-Type: text/html; charset=utf-8`.
- **Responses.** `Response::ok`, `created`, `no_content`, `bad_request`, `not_found`, and `not_implemented`, plus `.text()`, `.json()`, `.html()`, and `.header()`. Numeric constants such as `Response::HTTP_OK` are available. `Status` covers standard RFC codes, with `code()` and `message()`. Non-`1xx` responses (including early parser errors) automatically emit an RFC 9110 IMF-fixdate `Date` header backed by a lock-free monotonic cached clock unless a `Date` header is already set. `1xx`/`204`/`205`/`304` omit default `Content-Type` and obey RFC framing rules, user `Transfer-Encoding` headers are stripped, and CRLF-injecting headers are dropped.
- **Headers.** `Headers` looks up names without regard to case, preserves original casing, and iterates without heap allocations.

```rust
use ruvel::foundation::Application;
use ruvel::http::Response;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Application::configure("")
        .with_routing(|routing| {
            routing.web(|router| {
                router.get("/", |_req| async { "<h1>Welcome to Ruvel</h1>" });

                router.get("/health", |_req| async {
                    Response::ok().json(r#"{"status":"healthy"}"#)
                });
            });
        })
        .create();

    app.handle_requests().await?;
    Ok(())
}
```

---

## Still to be done

These builder methods are public and panic with `todo!` if you call them:

- `with_events`
- `with_commands`
- `with_scheduler`

These areas are early stubs or partial:

- `config::Config` holds `name` and `debug`; nothing loads `.env` or config files yet.
- `contracts::container::Container` is an empty placeholder trait (the working container is concrete `container::Container`).
- `console::Kernel` and `events::EventServiceProvider` / `support::LogServiceProvider` are basic stubs.

Not started:

- Validation and form requests
- Authentication, authorization, sessions, cookies, and CSRF
- Views and templating
- URL generation from named routes, route-model binding, and custom fallback routes
- Middleware parameters and `terminate` callbacks
- Injecting container services into closures or controller methods, and a request-scoped container
- A parsed query map, multipart bodies, and file uploads
- Redirect and cookie helpers
- TLS and HTTP/2
- An Artisan-style CLI, queues, mail, cache, and notifications

---

## Layout

```text
src/
├── config/                  # Config struct (name, debug)
├── console/                 # Console Kernel stub
├── constants.rs             # Compile-time parser/buffer/routing/timeout limits
├── container/               # Lock-free IoC service container (ArcSwap)
├── contracts/
│   ├── console/             # Console kernel contract
│   ├── container.rs         # Container contract placeholder
│   ├── http/                # HTTP kernel contract
│   ├── pipeline/            # Pipeable contract
│   └── support/             # Responsable contract
├── database/                # DatabaseManager, SQLite/MySQL connections, QueryBuilder, Eloquent Model
├── events/                  # EventServiceProvider
├── foundation/              # Application bootstrap, Scheduler, and crate-private configuration/ (ApplicationBuilder, Middleware, Routing)
├── http/
│   ├── controller.rs        # Resource Controller trait
│   ├── headers.rs           # Case-insensitive Headers
│   ├── kernel.rs            # HTTP Kernel
│   ├── method.rs            # HTTP Method enum
│   ├── middleware.rs        # Middleware trait, BoxFuture, HandlerFn, and Next
│   ├── parser/              # Pure HTTP/1.x SIMD/SWAR wire parser & framer (syntax, h1::{Conn, Head, Dechunker})
│   ├── request.rs           # Request struct, capture, and typed input helpers
│   ├── response.rs          # Response builder and RFC serializer
│   ├── server/              # Native HTTP/1.x TCP Server, policy validation, buffered/vectored I/O, idle timeout, cached Date clock
│   ├── status.rs            # Status enum
│   └── version.rs           # HTTP Version enum
├── pipeline/                # Generic onion Pipeline
├── routing/                 # Segment-tree Router, trie/params/path helpers, PendingRouteRegistrar, PendingResourceRegistration
└── support/                 # ServiceProvider and LogServiceProvider
```

`foundation::configuration` is crate-private. Call `Application::configure` and let the closure arguments infer `Middleware`, `Routing`, and `Router`.

---

## License

Licensed under either of:

- MIT license
- Apache License, Version 2.0

at your option.
