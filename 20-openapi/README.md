# Lesson 20: OpenAPI Docs in a Rust Axum API (utoipa and Swagger UI)

At the end of lesson 19, the only way to know what `POST /transfers` expects was to read the Rust code. This lesson makes the API describe itself: an [OpenAPI](https://www.openapis.org/) 3.1 document built from the code by [utoipa](https://github.com/juhaku/utoipa), served at `/openapi.json`, and a [Swagger UI](https://swagger.io/tools/swagger-ui/) page at `/docs` where every route can be called from the browser. Each type gets `#[derive(ToSchema)]`, each handler gets `#[utoipa::path]`, query parameters get `IntoParams` with doc comments as descriptions, and one `#[derive(OpenApi)]` collects them into a single document. Forget a derive and the build fails (`E0277`); a broken schema reference that the compiler can't see is caught by a test; and a `Modify` implementation adds a bearer token scheme, so the protected routes get a lock and an Authorize button. Two new crates. Built with Rust (edition 2024), [utoipa](https://github.com/juhaku/utoipa) 6.0.0 (`chrono` feature), [utoipa-swagger-ui](https://github.com/juhaku/utoipa/tree/master/utoipa-swagger-ui) 10.0.2 (`axum` feature), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [tracing](https://github.com/tokio-rs/tracing) 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [redis](https://github.com/redis-rs/redis-rs) 1.8.5 (`tokio-comp` and `connection-manager` features), Redis 8, [tower](https://github.com/tower-rs/tower) 0.5.3, [dashmap](https://github.com/xacrimon/dashmap) 6.2.1, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 (with the `redis` feature) and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: the Swagger page at /docs shows Wallet API 0.1.0, OAS 3.1, with the accounts routes and a lock on each one; the Authorize dialog takes the bearer token from the login; with it, POST /accounts/{id}/deposits is tried out with the example of 5000 cents and answers 200 with balance_cents 5000](docs/demo.gif)

**Full video tutorial on YouTube (16 min):** https://youtu.be/gnFwoBw7t_o

---

## What it does

Every route from [lesson 19](../19-observability) stays the same. Two new ones, with no authentication:

| Route | What it serves |
|---|---|
| `GET /docs` | The Swagger UI page: every route grouped by tag (`ops`, `accounts`, `auth`, `users`), its parameters, request body, responses and examples, a lock on the protected routes, an Authorize button and Try it out |
| `GET /openapi.json` | The OpenAPI 3.1 document itself, the one the page reads; the same file can feed Postman or a client generator |

## How it works

### One document, built from the code

A derive describes each type and an attribute describes each handler. `#[derive(OpenApi)]` on an empty struct collects them into one document, at compile time, so the docs can't drift from the code the way a hand-written file does. In [`src/docs.rs`](src/docs.rs):

```rust
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Wallet API",
        description = "A wallet API in Rust: users, accounts and transfers."
    ),
    paths(
        health::health,
        health::ready,
        accounts::get_account,
        accounts::deposit,
        // ... every handler
    ),
    components(schemas(Direction, Order)),
    modifiers(&BearerAuth)
)]
pub struct ApiDoc;
```

The version (`0.1.0`) comes from `Cargo.toml`. In [`src/lib.rs`](src/lib.rs), one line serves both the page and the document:

```rust
.merge(SwaggerUi::new("/docs").url("/openapi.json", docs::ApiDoc::openapi()))
```

### Types and handlers

Every type that goes in or out gets `ToSchema`: `Account`, `Transfer`, `DepositInput`, `TransferInput`, `ReadyReport`, `User`, the auth inputs and the shared `ErrorBody` / `FieldError` that every error returns. `#[schema(example = ...)]` fills the forms on the page. `UserName` and `Email` are newtypes around a `String`, and the derive sees through them, so they show up as strings.

`#[utoipa::path]` sits right on top of the handler, in [`src/accounts.rs`](src/accounts.rs):

```rust
#[utoipa::path(
    post,
    path = "/accounts/{id}/deposits",
    tag = "accounts",
    params(("id" = i64, Path, description = "Account id")),
    request_body = DepositInput,
    responses(
        (status = 200, description = "The account with the new balance", body = Account),
        (status = 404, description = "Account not found", body = ErrorBody),
        (status = 422, description = "Amount is not positive", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
pub async fn deposit<R: AccountRepository>(
```

Each response is a status, a short description for the page and the type of the body. `POST /transfers` also documents its `Idempotency-Key` header (lesson 14) as a `Header` parameter.

### Query parameters from doc comments

The history query is a struct, so it gets `IntoParams` instead of a list in the attribute, and each `///` comment becomes the parameter's description on the page:

```rust
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryParams {
    /// Page size, from 1 to 100 (default 20)
    limit: Option<i64>,
    /// The next_cursor of the previous page
    cursor: Option<String>,
    /// Only money coming in or going out
    direction: Option<Direction>,
    /// Only transfers of at least this many cents
    min_cents: Option<i64>,
    /// Newest first (default) or oldest first
    #[serde(default)]
    order: Order,
}
```

`Direction` and `Order` are enums in [`src/pagination.rs`](src/pagination.rs), with `ToSchema`, so the page shows their values as a list.

### A test for the document

The parameters point to `#/components/schemas/Direction`, but nothing put `Direction` in the document: the page says "any" and shows a red *Could not resolve reference* box, and the compiler can't see it. The document is plain data, so a unit test turns it into JSON, finds every reference and checks that each name exists in `components.schemas`:

```rust
#[test]
fn every_reference_resolves() {
    let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
    let text = doc.to_string();
    let schemas = &doc["components"]["schemas"];
    let missing: Vec<&str> = text
        .split("#/components/schemas/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|name| schemas.get(name).is_none())
        .collect();
    assert!(missing.is_empty(), "missing schemas: {missing:?}");
}
```

It failed with `missing schemas: ["Direction", "Order"]`; the fix is `components(schemas(Direction, Order))`. From then on, a broken reference fails in CI, not in someone's browser.

### The bearer token

There is no attribute for a security scheme, so the document gets a modifier: code that changes it after the derive builds it.

```rust
struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        let scheme = HttpBuilder::new()
            .scheme(HttpAuthScheme::Bearer)
            .bearer_format("JWT")
            .build();
        components.add_security_scheme("bearer", SecurityScheme::Http(scheme));
    }
}
```

Each protected route (the five account routes and the four user routes) says `security(("bearer" = []))`, which puts a lock next to it. Register, login, health and ready stay public. On the page, log in, copy the `access_token`, click Authorize and paste it: every protected call sends it from then on.

## The error from the video

**`error[E0277]: the trait bound DepositInput: ToSchema is not satisfied`**. `#[utoipa::path]` needs a schema for every type it mentions, and `request_body = DepositInput` named a type without one. Without utoipa this mistake is silent (the page just shows an empty body); here it doesn't compile. The fix is one derive: `#[derive(Deserialize, ToSchema)]`.

## Tests

No route changed, so every test from lesson 19 still passes. One new unit test:

| Test | What it proves |
|---|---|
| `every_reference_resolves` (unit, in `src/docs.rs`) | Every `#/components/schemas/...` reference in the generated document points to a schema that exists |

One `cargo test` runs 17 unit tests and 38 integration tests.

## Project structure

```
20-openapi/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume, and Redis 8
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/                # EXPLAIN ANALYZE scripts from lesson 13
├── examples/
│   └── webhook_receiver.rs   # tiny Axum receiver on port 9000 (lesson 16)
├── migrations/           # the same seven migrations as lesson 19
├── src/
│   ├── docs.rs           # ApiDoc (#[derive(OpenApi)]), BearerAuth (Modify), every_reference_resolves test
│   ├── lib.rs            # ApiError, ErrorBody, extractors, router with /docs and /openapi.json, user handlers with #[utoipa::path]
│   ├── accounts.rs       # Account, Transfer, inputs and HistoryParams with ToSchema / IntoParams, account and transfer handlers
│   ├── auth.rs           # register and login with #[utoipa::path], RegisterInput, LoginInput, TokenResponse
│   ├── health.rs         # health, ready and ReadyReport, documented under the ops tag
│   ├── pagination.rs     # Cursor, Direction, Order, Page<T> with ToSchema
│   ├── domain.rs         # UserName and Email (with examples), Password, Amount, Role
│   ├── metrics.rs        # METRICS static, track_requests middleware (lesson 19)
│   ├── cache.rs          # Cache and CachedAccountRepository<R> (lesson 18)
│   ├── rate_limit.rs     # token bucket Tower layer (lesson 17)
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff (lesson 16)
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher (lessons 15 and 16)
│   ├── repository.rs     # repositories for Postgres and in memory, the outbox
│   ├── idempotency.rs    # IdempotencyKey extractor (lesson 14)
│   ├── config.rs         # Config, AppEnv, ConfigError
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   └── main.rs           # main(): config, telemetry, pool, migrations, jobs, cache, server, shutdown
└── tests/
    └── api.rs            # integration tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/20-openapi
docker compose up -d
sqlx migrate run
cargo test
cargo run
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

Then open http://localhost:8080/docs. To call a protected route from the page: `POST /auth/register` → Try it out → Execute (the form is filled from the examples; change the email if it's taken), then `POST /auth/login` the same way, copy the `access_token`, click Authorize, paste it, Authorize, Close. Now `POST /accounts` answers `201`, and `POST /accounts/{id}/deposits` with that id and the example of 5000 cents answers `200`.

The raw document:

```bash
curl -s localhost:8080/openapi.json
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. `/docs` and `/openapi.json` have no authentication, which is fine on your machine; in production, many teams serve them only on an internal network or turn them off.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/gnFwoBw7t_o) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
