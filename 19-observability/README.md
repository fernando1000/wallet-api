# Lesson 19: Observability in a Rust Axum API (metrics, health checks and traces)

At the end of lesson 18, the only way to know whether a read was a cache hit was to read the logs. This lesson teaches the API to answer three questions by itself: is the process alive (`/health`), can it serve traffic right now (`/ready`), and what is it doing (`/metrics`, in the text format [Prometheus](https://prometheus.io/) reads). The counters live in one global `static`, shared by every request on every Tokio thread, so they are atomics: a plain `static` number can't be written to (`E0594`), because two requests adding at once would be a data race. Requests are counted by status class, cache hits and misses are counted where they happen, the readiness check knows that Redis is optional and Postgres isn't, and `#[tracing::instrument]` nests a span for the account read and one for the cache read inside the request span, so one log line tells you the request, the account and the cache key. On the way, a second compiler error (`E0277`, `Cache` doesn't implement `Debug`) shows why `instrument` needs `skip(self)`. No new crates. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [tracing](https://github.com/tokio-rs/tracing) 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [redis](https://github.com/redis-rs/redis-rs) 1.8.5 (`tokio-comp` and `connection-manager` features), Redis 8, [tower](https://github.com/tower-rs/tower) 0.5.3, [dashmap](https://github.com/xacrimon/dashmap) 6.2.1, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 (with the `redis` feature) and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: curl /metrics shows http_requests_total by status class and cache_hits_total 1, cache_misses_total 1; curl /health answers ok 200; curl /ready answers {"postgres":"up","redis":"up"} 200; after docker compose stop redis it answers {"postgres":"up","redis":"down"} 200; after docker compose stop db it answers {"postgres":"down","redis":"down"} 503; after starting both again, the first check still sees Redis down and the next one says both are up](docs/demo.gif)

**Full video tutorial on YouTube (14 min):** https://youtu.be/O4Fyrzqk9XY

---

## What it does

Every route from [lesson 18](../18-caching) stays the same. Three new ones, with no authentication:

| Route | Who asks | Answer |
|---|---|---|
| `GET /health` | An orchestrator: if it stops answering, restart the process | `200 ok`, always, if the process answers |
| `GET /ready` | A load balancer: on `503`, stop sending traffic here | `200` with `{"postgres":"up","redis":"up"}`; `200` with `"redis":"down"` when only Redis is gone (the cache is optional); `503 Service Unavailable` when Postgres is down |
| `GET /metrics` | Prometheus, every few seconds | Plain text: `http_requests_total` by status class (`1xx` to `5xx`), `cache_hits_total`, `cache_misses_total` |

The logs change too: a cache read now logs inside `request{...}:find_account{id=1}:get_json{key="account:1"}`.

## How it works

### Three questions

Health answers "is it alive?", and it does almost nothing on purpose: tie it to the database, and one database outage makes the orchestrator restart every server. Readiness answers "can it serve traffic right now?", so it asks the dependencies. Metrics answer "what is it doing?": counters that only go up, and Prometheus works out the rates (requests per minute, hit ratio) from the values it stores over time.

### A counter shared by every thread

The first try, a `static REQUESTS: u64 = 0` bumped with `REQUESTS += 1` in a middleware, doesn't compile (see [the errors](#the-errors-from-the-video)). A number that many threads change at once needs to be an atomic. `AtomicU64::new` is a `const fn`, so it can live in a `static`, and `fetch_add` is one step the processor can't split, so no update is lost. `Ordering::Relaxed` is enough: we only need the count to be right, and we don't use it to order any other reads or writes.

In [`src/metrics.rs`](src/metrics.rs), one `static` holds every counter. Requests are grouped by status class in an array of five atomics; an array repeat needs a `const` block, because atomics aren't `Copy`:

```rust
pub struct Metrics {
    requests: [AtomicU64; 5],
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
}

pub static METRICS: Metrics = Metrics {
    requests: [const { AtomicU64::new(0) }; 5],
    cache_hits: AtomicU64::new(0),
    cache_misses: AtomicU64::new(0),
};

impl Metrics {
    pub fn request(&self, status: u16) {
        let class = (status / 100).clamp(1, 5) as usize - 1;
        self.requests[class].fetch_add(1, Ordering::Relaxed);
    }
    // cache_hit, cache_miss, render
}

pub async fn track_requests(request: Request<Body>, next: Next) -> Response {
    let response = next.run(request).await;
    METRICS.request(response.status().as_u16());
    response
}
```

The middleware runs the request first and then counts the status it returned. Dividing by 100 gives the class, and `clamp` keeps an odd status inside the array. It is added to the router as one more layer, so it wraps every route ([`src/lib.rs`](src/lib.rs)).

### The metrics endpoint

`render` writes the Prometheus text format: a `# HELP` line, a `# TYPE ... counter` line, then the name, the labels and the value read with `load`. A small `counter` helper writes those three lines for one counter. The route needs no state, because the `static` is already reachable from everywhere:

```rust
.route("/metrics", get(|| async { metrics::METRICS.render() }))
```

```
# HELP http_requests_total HTTP requests by status class.
# TYPE http_requests_total counter
http_requests_total{status="1xx"} 0
http_requests_total{status="2xx"} 2
...
# HELP cache_hits_total Reads answered by Redis.
# TYPE cache_hits_total counter
cache_hits_total 1
```

### Counting cache hits

In [`src/cache.rs`](src/cache.rs), `get_json` calls `METRICS.cache_miss()` and `METRICS.cache_hit()` right next to the `cache miss` and `cache hit` log lines. No new parameter and no new field: any module can reach the `static`. Now the hit ratio can be graphed without anyone reading a log, and a falling hit ratio is often the first sign that something changed.

### Health and readiness

In [`src/health.rs`](src/health.rs), `Readiness` holds the pool and the cache (`Option<Cache>`, because the cache is optional). Postgres runs `SELECT 1`, Redis answers a `PING` (a small `ping` method on `Cache`), and each check gets one second, so a hung database can't hang the readiness check too:

```rust
pub async fn ready(State(checks): State<Readiness>) -> (StatusCode, Json<ReadyReport>) {
    let query = sqlx::query("SELECT 1").execute(&checks.pool);
    let postgres = within_a_second(async { query.await.is_ok() }).await;
    let redis = match &checks.cache {
        Some(cache) if within_a_second(cache.ping()).await => "up",
        Some(_) => "down",
        None => "off",
    };
    let report = ReadyReport {
        postgres: if postgres { "up" } else { "down" },
        redis,
    };
    if postgres {
        (StatusCode::OK, Json(report))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(report))
    }
}

async fn within_a_second(check: impl Future<Output = bool>) -> bool {
    tokio::time::timeout(Duration::from_secs(1), check)
        .await
        .unwrap_or(false)
}
```

Since lesson 18 a dead Redis only makes reads slower, so Redis down is reported but still answers `200`. Only Postgres down returns `503`. `/health` and `/ready` live in their own small router with the `Readiness` state, merged into the main one; `router` takes the readiness checks as one more argument, and [`src/main.rs`](src/main.rs) clones the pool and the cache before they move into the repositories. When Redis comes back, the first check still sees it down and triggers the reconnect; the next one says it's up.

### Traces with `#[instrument]`

Every request already had a span with the method, the path and the request ID (lesson 8). A span is a scope with fields, every log line inside it carries those fields, and spans can nest. `#[tracing::instrument]` opens a span named after the function, with the arguments as fields:

```rust
#[tracing::instrument(skip(self))]
pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
```

The same attribute goes on `find_account` in `CachedAccountRepository`, where the field is the account ID. A read now logs:

```
DEBUG request{method=GET uri=/accounts/1 request_id=...}:find_account{id=1}:get_json{key="account:1"}: wallet_api::cache: cache miss key="account:1"
```

## The errors from the video

**`error[E0594]: cannot assign to immutable static item REQUESTS`**. A `static` is shared by every thread: two requests adding at once could both read 10 and both write 11. That's a data race, and safe Rust doesn't let you write one. A `static mut` exists, but every use needs `unsafe`. The fix is an atomic (`AtomicU64` with `fetch_add`).

**`error[E0277]: Cache doesn't implement std::fmt::Debug`**. `#[tracing::instrument]` records every argument as a field, with `Debug`, and that includes `self`, the cache. Deriving `Debug` would compile, but nobody wants a connection manager in every log line. The fix is `skip(self)`: only the key goes into the span.

## Tests

`spawn_app` passes `Readiness::new(pool, None)` (no cache) and `spawn_cached_app` passes the real cache. Two helpers read a text body (`read_text`) and the value of one counter (`counter`). New tests:

| Test | What it proves |
|---|---|
| `renders_prometheus_text` (unit, in `src/metrics.rs`) | A local `Metrics`, not the global one: after `request(200)`, `request(201)`, `request(404)` and `cache_hit()`, the text has `status="2xx"} 2`, `status="4xx"} 1`, `cache_hits_total 1` and `cache_misses_total 0` |
| `health_is_ok` | `GET /health` answers `200` |
| `ready_reports_redis_down` | `/ready` is `200` with Redis `up`; after the Redis container stops, still `200`, with Postgres `up` and Redis `down` |
| `metrics_count_cache_hits` | Alice reads her balance twice, and `cache_hits_total` goes up; it compares before and after, because the counter is global and other tests run at the same time |

One `cargo test` runs 16 unit tests and 38 integration tests.

## Project structure

```
19-observability/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume, and Redis 8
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
│   ├── metrics.rs        # Metrics and the METRICS static (atomics), track_requests middleware, render, unit test
│   ├── health.rs         # health, Readiness, ReadyReport, ready, within_a_second
│   ├── cache.rs          # Cache (set_json, get_json with #[instrument], ping, forget_account), CachedAccountRepository<R>
│   ├── lib.rs            # ApiError, extractors, router with /health, /ready and /metrics, user handlers
│   ├── main.rs           # main(): config, telemetry, pool, migrations, jobs, cache, Readiness, server, shutdown
│   ├── rate_limit.rs     # Bucket, RateLimiter (DashMap), RateLimit<S> service, RateLimitLayer (lesson 17)
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff, next_step and their tests
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher, deliver_due
│   ├── repository.rs     # repositories for Postgres and in memory, the outbox
│   ├── config.rs         # Config with REDIS_URL and WEBHOOK_URL, AppEnv, ConfigError, config tests
│   ├── accounts.rs       # Account, Transfer, the account and transfer handlers
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   └── domain.rs         # UserName, Email, Password, Amount and the Role enum
└── tests/
    └── api.rs            # integration tests, spawn_app, spawn_cached_app, read_text, counter
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/19-observability
docker compose up -d
sqlx migrate run
cargo test
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

Start the server in one terminal, with the nested spans in the log:

```bash
RUST_LOG=wallet_api=debug cargo run
```

Then, in another terminal, sign up Alice, log in, open account 1, read it twice and read the metrics:

```bash
curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Alice","email":"alice@example.com","password":"correct horse battery"}' >/dev/null
ALICE=$(curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"alice@example.com","password":"correct horse battery"}' | cut -d'"' -f4)
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
for i in 1 2; do curl -s localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"; echo; done
curl -s localhost:8080/metrics
```

Now the health and readiness checks, stopping Redis and then Postgres:

```bash
curl -s -w " %{http_code}\n" localhost:8080/health
curl -s -w " %{http_code}\n" localhost:8080/ready
docker compose stop redis
curl -s -w " %{http_code}\n" localhost:8080/ready
docker compose stop db
curl -s -w " %{http_code}\n" localhost:8080/ready
docker compose start db redis
for i in 1 2; do curl -s -w " %{http_code}\n" localhost:8080/ready; sleep 1; done
```

The counters live in the process's memory: they start at zero on every restart (Prometheus handles that), and every instance of the API has its own.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The metrics are written by hand to show what the Prometheus format is and why the counters are atomics; a real service would usually use a metrics crate, with histograms for latency. `/metrics`, `/health` and `/ready` have no authentication, which is fine on your machine, but in production they usually sit on an internal port or behind the load balancer. There is no Prometheus server in `docker-compose.yml`; the endpoint is ready for one to scrape.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/O4Fyrzqk9XY) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
