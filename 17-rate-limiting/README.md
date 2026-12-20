# Lesson 17: Rate Limiting with Your Own Tower Layer in a Rust Axum API

Until now the API checked who you are and what you may do, but never how often. One client reading its account 200 times in a loop got 200 answers, and with a pool of five connections one busy client can make everyone else wait. This lesson adds per-user rate limiting with a token bucket: every user gets a burst of 10 requests, then one more per second, and an empty bucket answers `429 Too Many Requests` with a `Retry-After` header that says when to come back. Instead of a helper like `from_fn`, the limit is a Tower `Service` and `Layer` written by hand, the same pieces Axum is built on. Along the way, a `mismatched types` error shows why the service has to box its future, and the buckets move from a `Mutex<HashMap>` to [DashMap](https://github.com/xacrimon/dashmap), so users stop waiting on one global lock. One new crate: `dashmap`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [tower](https://github.com/tower-rs/tower) 0.5.3, [dashmap](https://github.com/xacrimon/dashmap) 6.2.1, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: Alice reads her account 12 times in a loop and gets ten 200 answers followed by two 429; the next request with curl -i shows HTTP/1.1 429 Too Many Requests, a retry-after: 1 header and the JSON body with code rate_limited and the message too many requests, try again in 1 s; Bob still gets a 200 for his own account; after sleep 1, Alice gets a 200 again](docs/demo.gif)

**Full video tutorial on YouTube (15 min):** https://youtu.be/OzEaIkuEr-A

---

## What it does

The routes are the same as in [lesson 16](../16-reliable-webhooks). What changed is who may call them, and how often:

| What | Where | Behavior |
|---|---|---|
| Limited routes | `/accounts`, `/accounts/{id}`, `/accounts/{id}/deposits`, `/accounts/{id}/transfers`, `/transfers` | One token bucket per user: a burst of 10 requests, then 1 per second |
| Within the limit | any of those routes | The request goes on to the handler as before |
| Over the limit | empty bucket | `429 Too Many Requests`, code `rate_limited`, a `Retry-After` header in whole seconds (rounded up), and a `WARN rate limited` log line with the `user_id`, inside the request span |
| Other users | another user ID | Their own bucket, untouched by Alice's loop |
| Not limited | `/auth/register`, `/auth/login`, `/users...` | No user is known yet on register and login; the limit only covers the account routes for now |

## How it works

### The token bucket

Every user gets a bucket that holds up to 10 tokens. Each request takes one, and tokens drip back in at one per second until the bucket is full again. In [`src/rate_limit.rs`](src/rate_limit.rs):

```rust
struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl Bucket {
    fn take(&mut self, now: Instant, burst: f64, per_second: f64) -> Result<(), Duration> {
        let elapsed = now.duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + elapsed * per_second).min(burst);
        self.updated = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - self.tokens) / per_second))
        }
    }
}
```

There is no timer: each bucket catches up when it is used. Tokens are an `f64`, so a bucket can hold half a token on its way to the next one, and the error says exactly how long until the next whole token. `take` gets the current time as an argument, so the unit test can pass fake times and never sleeps; `Instant::now()` is called in one place only, the service.

### One bucket per user

```rust
#[derive(Clone)]
pub struct RateLimiter {
    buckets: Arc<DashMap<i64, Bucket>>,
    burst: f64,
    per_second: f64,
}

pub fn check(&self, user_id: i64, now: Instant) -> Result<(), Duration> {
    let mut bucket = self.buckets.entry(user_id).or_insert(Bucket {
        tokens: self.burst,
        updated: now,
    });
    bucket.take(now, self.burst, self.per_second)
}
```

Every clone of the limiter shares the same buckets through the `Arc`. The video starts with `Arc<Mutex<HashMap<i64, Bucket>>>`: correct, but every request from every user locks the same map. `DashMap` splits the map into shards, each with its own lock, so two users usually land in different shards. `entry` locks only the shard that holds this user, and the guard is dropped at the end of `check`, before any `.await` (holding an entry across an `.await` would keep that shard locked).

### A Tower service by hand

Every layer in Axum is a Tower `Service`: `poll_ready` answers "can you take a request?", and `call` handles it and returns a future. `RateLimit<S>` wraps the inner service, the rest of the app:

```rust
impl<S> Service<Request> for RateLimit<S>
where
    S: Service<Request, Response = Response>,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        if let Some(user) = request.extensions().get::<AuthUser>() {
            if let Err(wait) = self.limiter.check(user.id, Instant::now()) {
                tracing::warn!(user_id = user.id, "rate limited");
                let response = ApiError::RateLimited(wait).into_response();
                return Box::pin(async move { Ok(response) });
            }
        }
        Box::pin(self.inner.call(request))
    }
}
```

`require_auth` has already run and left the `AuthUser` in the request extensions. A request without a user simply passes; every route behind auth has one.

### The layer, and the order

A `Layer` is the factory that wraps a service in another one. `RateLimitLayer` holds the limiter and gives every service it builds a clone of it, so they all share the same buckets. In [`src/lib.rs`](src/lib.rs):

```rust
let account_routes = Router::new()
    // ... the account routes ...
    .route_layer(RateLimitLayer::new(limiter))
    .route_layer(require_auth.clone())
    .with_state(account_repo);
```

The last layer added runs first: auth runs, then the limit. In the other order, the limit would run before we know who is calling.

### The 429

`ApiError::RateLimited(Duration)` maps to `429` with the code `rate_limited`, in the same JSON shape as every other error, and sets `Retry-After` in whole seconds, rounded up (at least 1), so a client never comes back too early:

```rust
fn retry_after_secs(wait: &Duration) -> u64 {
    wait.as_secs_f64().ceil().max(1.0) as u64
}
```

## The error from the video

**`error[E0308]: mismatched types`** (expected the inner service's future, found an `async` block). With `type Future = S::Future`, `call` has one return type but two different futures: the inner one, or our own `async` block for the `429`. An `async` block's type has no name we can write, so the compiler's suggestion can't work. The fix is to box it: `Pin<Box<dyn Future<Output = ...> + Send>>` can hold any future with the same output, as long as it is `Send`. A boxed future costs one allocation per request, which is fine here. `Pin` means the future never moves in memory once it starts, which async code needs.

## Tests

Turning the limit on broke three tests from earlier lessons: `concurrent_transfers_against_postgres`, `concurrent_retries_charge_once` and `crossed_transfers_do_not_deadlock` fire many requests from Alice at once, and the limiter did its job (`left: 8`, `right: 10`). The tests weren't wrong, and neither was the limit: it just didn't belong inside the router. So `router` takes the `RateLimiter` as a parameter, like the repositories and the keys; [`src/main.rs`](src/main.rs) builds the real one, `RateLimiter::new(10, 1.0)`, and the tests use `spawn_app_with(limiter)`, with a limit so high (`RateLimiter::new(1_000, 1_000.0)`) that the old tests never touch it. New tests:

| Test | What it proves |
|---|---|
| `bucket_refills_over_time` (unit test in [`src/rate_limit.rs`](src/rate_limit.rs)) | With a burst of 2: two takes pass, the third waits exactly 1 s, another user is not affected, and one second later the first user has a token again |
| `too_many_requests_get_429` | A limit of 3: opening the account takes one token, two reads pass, the next one gets `429` with `retry-after: 1` |
| `each_user_has_their_own_limit` | Alice spends her three tokens; Bob still gets a `200` |

One `cargo test` runs 15 unit tests and 32 integration tests.

## Project structure

```
17-rate-limiting/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/                # EXPLAIN ANALYZE scripts from lesson 13
├── examples/
│   └── webhook_receiver.rs   # tiny Axum receiver on port 9000 (lesson 16)
├── migrations/
│   ├── 20261120171858_create_users.sql               # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql            # accounts and transfers, CHECK constraints, foreign keys
│   ├── 20261212142355_add_password_hash.sql          # nullable password_hash column
│   ├── 20261213170000_add_user_role.sql              # role column, 'user' or 'admin'
│   ├── 20261215180000_transfer_history_indexes.sql   # one index per side of the history
│   ├── 20261216180000_idempotency_keys.sql           # (user_id, key) primary key, transfer_id, created_at
│   └── 20261219180000_webhook_outbox.sql             # outbox table and the partial index on pending rows
├── src/
│   ├── rate_limit.rs     # Bucket, RateLimiter (DashMap), RateLimit<S> service, RateLimitLayer, unit test
│   ├── lib.rs            # ApiError with RateLimited and Retry-After, extractors, router(…, limiter), user handlers
│   ├── main.rs           # main(): config, telemetry, pool, migrations, RateLimiter::new(10, 1.0), jobs, server, shutdown
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff, next_step and their tests
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher, deliver_due
│   ├── repository.rs     # repositories for Postgres and in memory, the outbox
│   ├── config.rs         # Config with WEBHOOK_URL, AppEnv, ConfigError, config tests
│   ├── accounts.rs       # Account, Transfer, the account and transfer handlers
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   └── domain.rs         # UserName, Email, Password, Amount and the Role enum
└── tests/
    └── api.rs            # integration tests, spawn_app_with(limiter), 32 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/17-rate-limiting
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up Alice and Bob, log in, and open accounts 1 and 2:

```bash
reg() { curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d "{\"name\":\"$1\",\"email\":\"$2@example.com\",\"password\":\"correct horse battery\"}" >/dev/null; }
login() { curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d "{\"email\":\"$1@example.com\",\"password\":\"correct horse battery\"}" | cut -d'"' -f4; }
reg Alice alice; reg Bob bob
ALICE=$(login alice); BOB=$(login bob)
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $BOB" -d '{}'
```

Wait a few seconds for Alice's bucket to fill up again, then read her account 12 times in a loop, and once more with the headers:

```bash
for i in $(seq 12); do curl -s -o /dev/null -w "%{http_code} " localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"; done; echo; curl -i localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"
```

Ten `200`, then `429`, and the last one shows `retry-after: 1` and the `rate_limited` body. The server log shows `WARN ... rate limited` with `user_id=1`. Bob still gets in, and one second later so does Alice:

```bash
curl -s -o /dev/null -w "%{http_code}\n" localhost:8080/accounts/2 -H "authorization: Bearer $BOB"
sleep 1; curl -s -o /dev/null -w "%{http_code}\n" localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The limit (10 tokens, 1 per second) is fixed in `main.rs`, and the buckets live in the memory of one process: with more than one instance of the API, each one keeps its own buckets, so a shared store such as Redis is the usual fix. Every user keeps a small bucket forever; a big public API would sweep out idle ones. Register and login are not limited, so they are still open to brute force. [Tower](https://docs.rs/tower/latest/tower/limit/rate/index.html) has its own `RateLimitLayer`, but it is one limit for everyone and it makes requests wait instead of refusing them.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/OzEaIkuEr-A) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
