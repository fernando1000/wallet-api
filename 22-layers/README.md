# Lesson 22: Refactoring a Rust Axum API into Layers (domain, app, infra, http)

At the end of lesson 21, `src/` had 18 files side by side. `repository.rs` had 820 lines (users, accounts, the outbox, an in-memory fake and its own tests), `lib.rs` had 399 (the error type, the extractors, the router and the user handlers), and the 53-line transfer handler checked the amount, checked the owner, called the database, sent the receipt and pushed to the sockets. This lesson adds no feature. It splits the code into four layers, moves the transfer rules into a service so the handler only speaks HTTP, gives each repository its own file, splits the integration tests by subject, and uses the compiler errors that show up on the way to learn how Rust privacy follows modules. The same 57 tests (17 unit, 40 integration) pass before and after. Same stack as [lesson 21](../21-websockets): no dependency changed.

![Demo: the 18 files of src from lesson 21, with repository.rs at 820 lines and lib.rs at 399; the transfer handler knew about receipts, sockets and SQL errors; then the files move into four folders: domain, app, infra and http](docs/demo.gif)

**Full video tutorial on YouTube (30 min):** https://youtu.be/tkjCyk0wpsU

---

## What it does

Exactly what lesson 21 does: the same routes, the same status codes, the same JSON. Only the shape of the code changed.

## How it works

### Four layers, arrows pointing inward

| Folder | What lives there | Knows about |
|---|---|---|
| `src/domain` | Plain types and their rules: `Amount`, `Email`, `Password`, `Role`, `User`, `Account`, `Transfer`, `IdempotencyKey`, pagination | nothing else in the crate |
| `src/app` | What the wallet does: the `AccountService`, the repository traits (the "ports"), the jobs, the live channel, the webhook retry rules | `domain` |
| `src/infra` | The implementations: `PgUserRepository`, `PgAccountRepository`, the Redis cache, the webhook HTTP client, and the in-memory fake (compiled only for tests) | `app` and `domain` |
| `src/http` | The edge: Axum routes, extractors, `ApiError`, status codes, JSON | `app` and `domain` |

`app` never imports Postgres, and `domain` imports nothing. That's why the in-memory fake works: the service only sees the `AccountRepository` trait, so any implementation fits. `config.rs`, `metrics.rs` and `telemetry.rs` stay at the root because every layer uses them. `lib.rs` is now seven lines, just the map of the crate:

```rust
pub mod app;
pub mod config;
pub mod domain;
pub mod http;
pub mod infra;
pub mod metrics;
pub mod telemetry;
```

Every move used `git mv`, so Git keeps each file's history.

### Privacy follows modules, not files

In Rust a folder is a module, and a private item is visible in its module and that module's children. Moving code is what makes this bite:

- **`E0616` (private field).** `NewUser` used to live in `lib.rs`, the crate root, so every module was its child and could read its private fields. After the move to `domain::user`, `repository.rs` and `auth.rs` aren't its children anymore: `field email of struct NewUser is private`. These types are data that other layers read, so their fields became `pub`.
- **`E0425` (function exists but is inaccessible).** `replay` builds the answer for a retried transfer. It was private, and both callers (Postgres and the fake) lived in the same file. After the split, the compiler says `cannot find function replay` and adds a note: it exists, but it's inaccessible. It's a detail of the crate, so it became `pub(crate)`: visible anywhere inside `wallet_api`, nowhere outside.
- **`pub(super)`.** The user handlers in `http/users.rs` are only needed by the router in the parent module, so nothing else can call them.
- **`pub use`.** Each folder's `mod.rs` keeps its files private and re-exports what the crate uses. You write `crate::domain::Amount`, not `crate::domain::values::Amount`, and `main` imports `http::{JwtKeys, RateLimiter, Readiness, router}` and `infra::postgres::{PgAccountRepository, PgUserRepository}`, never a file deeper than that. The inside can change and those paths stay the same.

### A service for transfers

`src/app/accounts.rs` has its own error type, with no status codes in it:

```rust
pub enum AppError {
    AccountNotFound(i64),
    Forbidden,
    KeyReused,
    Invalid { field: &'static str, message: String },
    Repo(#[from] RepoError),
}

pub enum Sent {
    New(Transfer),
    Replayed(Transfer),
}
```

`AccountService::transfer` takes plain values (a user, an `IdempotencyKey`, two accounts and an amount in cents), runs the same checks the handler used to run (the amount, the same account twice, who owns the source), calls the repository, and for a new transfer queues the receipt and publishes the socket event. Who may touch an account (`owned`, and `readable`, which also lets an admin read any account) is a business rule, so it lives in the service too. In `http/error.rs`, one `From<AppError> for ApiError` maps each case to the status code it always had, so the API answers exactly like before.

The transfer handler is now 24 lines, all about HTTP:

```rust
pub async fn transfer<R: AccountRepository>(
    user: AuthUser,
    key: IdempotencyKey,
    State(accounts): State<AccountService<R>>,
    AppJson(input): AppJson<TransferInput>,
) -> Result<Response, ApiError> {
    let sent = accounts
        .transfer(user.id, key, input.from_account, input.to_account, input.amount_cents)
        .await?;
    // Sent::New → 201; Sent::Replayed → 201 with idempotent-replayed: true
}
```

The payoff shows up in the tests: the concurrency test (50 transfers fighting over one balance: 10 succeed, the balance ends at zero) used to build a whole router. Now it calls the service directly, with the in-memory fake.

### Tests split by subject

The 920-line `tests/api.rs` became `tests/common/mod.rs` (the shared helpers: `spawn_app`, the sign-up helpers, the fake webhook sender) plus one file per subject: `users.rs`, `accounts.rs`, `background.rs` and `platform.rs`. It's a folder with `mod.rs` and not `common.rs` because every file directly in `tests/` becomes its own test binary, and `common.rs` would run as an empty suite. Each test file is its own crate with its own copy of `common`, so a helper that one file never calls shows up as dead code there (`serve` is never used in `users.rs`); `#![allow(dead_code)]` at the top of `common/mod.rs` silences that for that module only.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `E0616` field `email` of struct `NewUser` is private | after moving `NewUser` out of the crate root | `pub` fields on the domain types |
| `E0425` cannot find function `replay` (exists but is inaccessible) | after splitting the repository file | `pub(crate) fn replay` |
| `warning: function serve is never used` (and others) | after splitting the tests | `#![allow(dead_code)]` in `tests/common/mod.rs` |

## Tests

```bash
cargo test
```

17 unit tests and 40 integration tests, the same 57 as lesson 21, and not one of them changed what it checks.

## Project structure

```
src/
  lib.rs, main.rs, config.rs, metrics.rs, telemetry.rs
  domain/   mod.rs, account.rs, user.rs, values.rs, pagination.rs
  app/      mod.rs, accounts.rs (the service), repository.rs (traits), jobs.rs, live.rs, webhooks.rs
  infra/    mod.rs, memory.rs (test fake), cache.rs, webhooks.rs, postgres/ (mod.rs, users.rs, accounts.rs)
  http/     mod.rs (router), accounts.rs, users.rs, auth.rs, error.rs, extract.rs, health.rs, docs.rs, live.rs, rate_limit.rs
tests/
  common/mod.rs, users.rs, accounts.rs, background.rs, platform.rs
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/22-layers
docker compose up -d
sqlx migrate run
cargo test
cargo run
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Four folders are one way to cut a backend, not the only one: the useful part is the direction of the arrows (inner layers never import outer ones), not the folder names.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/tkjCyk0wpsU) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
