# wallet-api

A wallet and payments REST API in Rust, built step by step in a YouTube series. The series starts with a single Axum route and grows toward a production backend with users, accounts, balances and transfers. Each lesson adds the Rust and backend concepts the API needs at that point.

Every lesson has its own folder with the complete code at the end of that video, so each one builds and runs on its own. Each folder has a README with a demo GIF and a link to the video.

## Lessons

| # | Folder | Video | What it covers |
|---|---|---|---|
| 1 | [`01-axum-rest-api`](01-axum-rest-api) | [REST API in Rust with Axum and Tokio](https://youtu.be/W0rsHjBSe4E) (28 min) | Async `main` with Tokio, Axum `Router`, JSON with Serde, `POST /users` returning `201` / `400` |
| 2 | [`02-crud-shared-state`](02-crud-shared-state) | [Full CRUD with Shared State](https://youtu.be/lFmGxQ6NGCk) (15 min) | In-memory users CRUD, `Arc<RwLock<...>>` with `with_state`, the `State` / `Path` / `Query` / `Json` extractors, status codes, `#[debug_handler]`, 100 parallel requests |
| 3 | [`03-error-handling`](03-error-handling) | [Error Handling Done Right](https://youtu.be/gk7aUfa3HL4) (14 min) | One `ApiError` enum with `thiserror`, `IntoResponse` with the same JSON error body, `?` and `From` (including `From<PoisonError<T>>`), custom extractors with `#[derive(FromRequest)]` for Axum's rejections, `409 Conflict` for duplicate emails, no `unwrap()` in handlers |
| 4 | [`04-validation`](04-validation) | [Validation and Type-Safe DTOs](https://youtu.be/o4VHyqKAC1U) (14 min) | DTO vs domain types, newtypes with private fields (`UserName`, `Email`), `TryFrom` as the only constructor ("parse, don't validate"), `422` listing every invalid field at once, normalized emails so duplicates can't hide, the `validator` crate |
| 5 | [`05-postgres-sqlx`](05-postgres-sqlx) | [PostgreSQL with SQLx](https://youtu.be/XPcp-o8gmqs) (18 min) | Postgres in Docker Compose, versioned migrations with the SQLx CLI and `migrate!()`, a `PgPool` instead of `Arc<RwLock<...>>`, queries checked at compile time with `query_as!` / `query!`, `Option` from `fetch_optional`, newtypes read with `#[sqlx(transparent)]`, `UNIQUE` email with unique violations mapped to `409` |
| 6 | [`06-repository-pattern`](06-repository-pattern) | [The Repository Pattern](https://youtu.be/zbglU7Ppv10) (20 min) | A `UserRepository` trait with its own `RepoError` (converted with `From`), the SQLx code moved into `PgUserRepository`, handlers generic over the trait, why `Arc<dyn Trait>` fails with `async fn` (E0038), generics vs `dyn`, `impl Future + Send` in the trait, an in-memory fake repository and `#[tokio::test]` handler tests without a database |
| 7 | [`07-integration-tests`](07-integration-tests) | [Integration Tests for Axum](https://youtu.be/W_qXh1a5BVY) (17 min) | The crate split into `lib.rs` + `main.rs` so `tests/` can import it, real HTTP requests sent into the `Router` with `tower::ServiceExt::oneshot` (no server, no open port), a throwaway `postgres:18` per test with testcontainers, the container's lifetime and `Drop`, `[dev-dependencies]`, unit and integration tests in one `cargo test` |
| 8 | [`08-config-logging`](08-config-logging) | [Config and Structured Logging](https://youtu.be/M8NT8bw6oCg) (18 min) | A typed `Config` read once from the environment and validated at startup (fail fast), an `AppEnv` enum, config tests with a `HashMap` through a generic closure (`set_var` is `unsafe` in edition 2024), structured logs with `tracing` and `tracing-subscriber` (text in development, JSON in production), a request id in the `x-request-id` header and in every log line with `tower-http`, layer order with `ServiceBuilder` |
| 9 | [`09-money-transfers`](09-money-transfers) | [Money Transfers Without Losing a Cent](https://youtu.be/_rgANGT5mQI) (26 min) | Money as whole cents in an `i64` with an `Amount` newtype (why not `f64`), accounts and transfers tables with `CHECK` constraints, a second `AccountRepository` trait and `Router::merge` with two states, a naive transfer that loses money on a real request, SQLx transactions (`begin`, `&mut *tx`, `commit`, rollback on drop), `SELECT ... FOR UPDATE` to lock and check before moving, `404 account_not_found` / `422 insufficient_funds`, tests that prove a refused transfer changes nothing |
| 10 | [`10-race-conditions`](10-race-conditions) | [Race Conditions: `Arc<RwLock>` vs Database Locks](https://youtu.be/P-NiE71cFCI) (21 min) | An in-memory account repository with `Arc<RwLock<...>>`, a check-then-act race reproduced with 50 concurrent transfers in a multi-threaded Tokio test with `JoinSet`, why a `std::sync` guard can't be held across an `.await` (the future is not `Send`), `std` vs `tokio::sync` locks and a short synchronous critical section, why an in-memory lock only protects one process, 50 concurrent transfers against Postgres (10 × `201`, 40 × `422`), what breaks without `FOR UPDATE`, a real Postgres deadlock and locking rows in id order |
| 11 | [`11-authentication`](11-authentication) | [Authentication with Argon2 and JWT](https://youtu.be/UKC7gNROOzE) (29 min) | A `Password` newtype with a hand-written `Debug` that prints `***`, sign up with Argon2id hashing inside `tokio::task::spawn_blocking` (closures with `move` and `'static`), the PHC string in Postgres, login returning a JWT (HS256, `sub` and `exp`, 15 minutes), the same `401` for an unknown email and a wrong password with a dummy hash in a `LazyLock`, `JWT_SECRET` in the config, a custom `AuthUser` extractor with `FromRequestParts` and `Extension`, `401` vs `403` with an ownership check on every account route, tests that log in, a token rejected after tampering and the default 60-second leeway |
| 12 | [`12-authorization`](12-authorization) | [Authorization with Tower Middleware](https://youtu.be/52NkFwPX9aE) (18 min) | A `role` column with a `CHECK` constraint and a `Role` enum mapped by Serde and SQLx, the role signed into the JWT (and why a role change waits for the next login), a `require_auth` middleware with `middleware::from_fn_with_state` that leaves the `AuthUser` in the request extensions, a `require_admin` middleware with `403 admin_only`, public / logged-in / admin route groups with `route_layer`, layer order and the `500` it causes when wrong, roles in middleware and ownership in the handler (an admin reads any account but can't spend it), the first admin promoted with `psql`, tests including one that fails when the layers are swapped |
| 13 | [`13-pagination`](13-pagination) | [Cursor Pagination, Filters and Sorting](https://youtu.be/fTlMaT9EJPo) (25 min) | A transfer history with cursor (keyset) pagination instead of `OFFSET` and an opaque base64 cursor, filters by direction and minimum amount, newest or oldest first, SQL built at runtime with the SQLx `QueryBuilder` and `push_bind`, the `E0515` error when a query borrows the builder, pages cut with iterators (`by_ref`, `take` and one extra row), an `AppQuery` extractor for `400 invalid_query`, the tie bug when rows share a timestamp and a unique `(created_at, id)` sort key, `UNION ALL` with one index per side proven with `EXPLAIN ANALYZE` on 100,000 transfers, `Cow` to escape `LIKE` wildcards |

Each lesson is also tagged (`lesson-01`, `lesson-02`, ...), so you can check out the repository as it was after that video.

## Running a lesson

Requirements: Rust 1.85 or newer (edition 2024). From lesson 5 on, also Docker with Compose and the SQLx CLI (`cargo install sqlx-cli`). From lesson 7 on, `cargo test` also needs Docker running, because each integration test starts its own Postgres container.

```bash
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/13-pagination
docker compose up -d
sqlx migrate run
cargo test
cargo run
```

The API listens on `http://localhost:8080`. The README in each folder lists the requests to try.

## Stack

[Axum](https://github.com/tokio-rs/axum) 0.8 · [Tokio](https://tokio.rs/) 1 · [Serde](https://serde.rs/) 1 · [thiserror](https://github.com/dtolnay/thiserror) 2 (from lesson 3) · [validator](https://github.com/Keats/validator) 0.21 (from lesson 4) · [SQLx](https://github.com/launchbadge/sqlx) 0.9 with PostgreSQL 18 (from lesson 5) · [testcontainers](https://github.com/testcontainers/testcontainers-rs-modules-community) 0.15 and [tower](https://github.com/tower-rs/tower) 0.5 in the tests (from lesson 7) · [tracing](https://github.com/tokio-rs/tracing) 0.1, [tower-http](https://github.com/tower-rs/tower-http) 0.7 (from lesson 8) · [argon2](https://github.com/RustCrypto/password-hashes) 0.6 and [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12 (from lesson 11) · [chrono](https://github.com/chronotope/chrono) 0.4 and [base64](https://github.com/marshallpierce/rust-base64) 0.23 (from lesson 13)

---

Made by Fernando Santos · [YouTube](https://youtu.be/fTlMaT9EJPo) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
