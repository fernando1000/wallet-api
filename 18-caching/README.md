# Lesson 18: Caching with Redis in a Rust Axum API

Every balance check went all the way to Postgres: three reads of the same account were three identical queries, and every deposit, transfer and statement reads the account first to check who owns it. An account barely changes, so this lesson puts [Redis](https://redis.io/) in front of the database with the cache-aside pattern: read from Redis first, fall back to Postgres on a miss and keep a copy for 60 seconds, and on every write change the database, then delete the copy. The cache is generic (any type goes in and out as JSON), and it lives in a repository that wraps the real one, so the handlers don't change at all. Along the way, a lifetime error (`E0597`, `raw` does not live long enough) shows why a cache wants `DeserializeOwned`, a failing test shows how a cache serves stale balances, statements get a version number per account so they stay fresh too, and a stopped Redis goes from costing nine seconds per request to a fraction of a second. One new crate: `redis`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [redis](https://github.com/redis-rs/redis-rs) 1.8.5 (`tokio-comp` and `connection-manager` features), Redis 8, [tower](https://github.com/tower-rs/tower) 0.5.3, [dashmap](https://github.com/xacrimon/dashmap) 6.2.1, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 (with the `redis` feature) and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: the server runs with SQL logs on; the first read of Alice's account logs cache miss key="account:1" and the SELECT on accounts, the second read logs cache hit key="account:1" and no query; redis-cli get account:1 shows the account as plain JSON, and ttl account:1 shows 36 seconds left](docs/demo.gif)

**Full video tutorial on YouTube (16 min):** https://youtu.be/Y3u3n6-X2ls

---

## What it does

The routes are the same as in [lesson 17](../17-rate-limiting). What changed is where the reads come from:

| What | Where | Behavior |
|---|---|---|
| Read an account | `GET /accounts/{id}`, and every route that checks the owner first | Redis key `account:{id}`: a hit answers without a query; a miss reads Postgres and stores a copy for 60 seconds |
| Read a statement | `GET /accounts/{id}/transfers` | Redis key `history:{id}:v{version}:...` with the limit, cursor and filters, cached the same way |
| Deposit | `POST /accounts/{id}/deposits` | Writes Postgres first, then deletes `account:{id}` and bumps `account:{id}:version` |
| Transfer | `POST /transfers` | Same for both accounts, only when the transfer was really created (a replay changes nothing) |
| Redis is down | any read | A `WARN cache unavailable` log line and the request goes to Postgres, in about 0.15 s instead of 9 s |
| Not cached | users, auth, background jobs | The jobs keep the plain Postgres repository |

## How it works

### Cache-aside

The app talks to the cache and to the database; those two never talk. To read, ask Redis first: a hit, and we're done. A miss reads Postgres and stores a copy for next time. Every copy expires after 60 seconds (the TTL). To write, change the database, then delete the copy, and the next read fills it again. The database stays the source of truth; Redis only holds copies we can always throw away.

### One generic cache

In [`src/cache.rs`](src/cache.rs), `Cache` holds a Redis connection manager and the TTL. The connection manager is one connection we can clone cheaply, and it reconnects on its own if Redis restarts:

```rust
#[derive(Clone)]
pub struct Cache {
    conn: ConnectionManager,
    ttl: Duration,
}

pub async fn set_json<T: Serialize>(&self, key: &str, value: &T) {
    let Ok(raw) = serde_json::to_string(value) else {
        return;
    };
    let mut conn = self.conn.clone();
    let result: redis::RedisResult<()> = conn.set_ex(key, raw, self.ttl.as_secs()).await;
    if let Err(err) = result {
        tracing::warn!(key, error = %err, "cache unavailable");
    }
}

pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
    let mut conn = self.conn.clone();
    let raw: Option<String> = match conn.get(key).await {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(key, error = %err, "cache unavailable");
            return None;
        }
    };
    let Some(raw) = raw else {
        tracing::debug!(key, "cache miss");
        return None;
    };
    tracing::debug!(key, "cache hit");
    serde_json::from_str(&raw).ok()
}
```

`set_json` stores the JSON with its expiry in a single command (`SETEX`). A cache that fails never fails the request: an error is a warning, and the caller goes to the database. `Account` and `Transfer` derive `Deserialize` too, so they can come back out.

### A repository that wraps the real one

`CachedAccountRepository<R>` implements the same `AccountRepository` trait as the Postgres one, and holds it inside. It implements the trait whenever `R` does:

```rust
impl<R: AccountRepository> AccountRepository for CachedAccountRepository<R> {
    async fn find_account(&self, id: i64) -> Result<Option<Account>, RepoError> {
        let key = format!("account:{id}");
        if let Some(account) = self.cache.get_json(&key).await {
            return Ok(Some(account));
        }
        let account = self.inner.find_account(id).await?;
        if let Some(account) = &account {
            self.cache.set_json(&key, account).await;
        }
        Ok(account)
    }
    // ...
}
```

There's no type written on `get_json`: the return type of `find_account` tells the compiler it's an `Account`. The router is already generic over any account repository, so it doesn't change, and the handlers never know there's a cache. [`src/main.rs`](src/main.rs) connects with a 60-second TTL and wraps the Postgres repository; the background jobs keep the plain one. The Redis URL comes from `REDIS_URL`, with `redis://localhost:6379` as the local default ([`src/config.rs`](src/config.rs)).

### Fresh after every write

`deposit` and `transfer` write to the database first, then forget the account. Forgetting is a delete, not a write of the new value: two writes can race, and the older one could land last and stay in the cache. If the delete itself fails, it is logged as an error, and the TTL is the safety net: the old copy dies within a minute anyway.

A statement isn't one key: every page, every limit and every filter is a different query, and we can't delete keys we can't list. So each account gets a version number in Redis, and every statement key includes it. A write bumps the version, new reads build new keys, and the old ones simply expire. `forget_account` does both in one round trip, with a pipeline:

```rust
async fn forget_account(&self, account_id: i64) {
    let mut conn = self.conn.clone();
    let result: redis::RedisResult<()> = redis::pipe()
        .del(format!("account:{account_id}"))
        .incr(format!("account:{account_id}:version"), 1)
        .query_async(&mut conn)
        .await;
    if let Err(err) = result {
        tracing::error!(account_id, error = %err, "cache invalidation failed");
    }
}
```

`history` reads the version first (no counter yet means version 0). If Redis doesn't answer, there is no version, no cache, and the statement comes straight from the database.

### When Redis goes down

With the default settings, a stopped Redis made every request wait about nine seconds: the connection manager kept retrying with backoff, and the request waited for every retry. The cache was supposed to make us faster. So it gets a budget, one retry and 100 ms to connect or to answer:

```rust
let config = ConnectionManagerConfig::new()
    .set_number_of_retries(1)
    .set_connection_timeout(Some(Duration::from_millis(100)))
    .set_response_timeout(Some(Duration::from_millis(100)));
let conn = client.get_connection_manager_with_config(config).await?;
```

After that, the cache call gives up and the request goes to Postgres as if there were no cache: slower than a hit, but nobody is stuck waiting on a dead cache. When Redis comes back, the connection manager reconnects on its own (the first read after the restart still sees the error and triggers the reconnect; the next one is a hit again).

## The error from the video

**`error[E0597]: raw does not live long enough`** (argument requires that `raw` is borrowed for `'de`). The first version of `get_json` took `T: Deserialize<'de>`. A type that implements `Deserialize<'de>` may keep borrowing from the text it was parsed from (a `&str` field, for example), but that text is our `raw` string, dropped when the function returns, so the caller would hold a dangling borrow. The fix is `T: DeserializeOwned`: the type owns all of its data and borrows nothing from the string. An account or a list of transfers fits that, and it's almost always what you want from a cache.

## Tests

The setup that starts Postgres moved into a helper, `start_postgres`, so a second setup can use it: `spawn_cached_app` also starts Redis in a container (testcontainers' `redis` module, tag `8`) and wraps the repository exactly like `main` does. The old tests keep the plain repository. New tests:

| Test | What it proves |
|---|---|
| `cached_balance_sees_deposits` | Alice reads an empty account (0, now cached), deposits $50 and reads `5000` cents; before the fix it failed with `left: 0`, `right: 5000` |
| `transfer_refreshes_cached_history` | Bob's empty statement is cached; after Alice pays him, the statement shows the transfer and his balance is `2500` |
| `api_works_when_redis_is_down` | With the Redis container stopped, the balance is still right and comes back in under a second |

One `cargo test` runs 15 unit tests and 35 integration tests.

## Project structure

```
18-caching/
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
│   ├── cache.rs          # Cache (set_json, get_json, forget_account, version), CachedAccountRepository<R>, history_key
│   ├── lib.rs            # ApiError, extractors, router, user handlers
│   ├── main.rs           # main(): config, telemetry, pool, migrations, jobs, Cache::connect, CachedAccountRepository, server, shutdown
│   ├── rate_limit.rs     # Bucket, RateLimiter (DashMap), RateLimit<S> service, RateLimitLayer (lesson 17)
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff, next_step and their tests
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher, deliver_due
│   ├── repository.rs     # repositories for Postgres and in memory, the outbox
│   ├── config.rs         # Config with REDIS_URL and WEBHOOK_URL, AppEnv, ConfigError, config tests
│   ├── accounts.rs       # Account, Transfer (Serialize and Deserialize), the account and transfer handlers
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   └── domain.rs         # UserName, Email, Password, Amount and the Role enum
└── tests/
    └── api.rs            # integration tests, start_postgres, spawn_cached_app, 35 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/18-caching
docker compose up -d
sqlx migrate run
cargo test
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

Start the server in one terminal, with the cache and the SQL of each request in the log:

```bash
RUST_LOG='wallet_api=debug,[request]=debug' cargo run
```

Then, in another terminal, sign up Alice, log in, and open account 1:

```bash
curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Alice","email":"alice@example.com","password":"correct horse battery"}' >/dev/null
ALICE=$(curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"alice@example.com","password":"correct horse battery"}' | cut -d'"' -f4)
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
```

Read the account twice, and look inside Redis:

```bash
curl -s localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"; echo
curl -s localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"; echo
docker compose exec redis redis-cli get account:1
docker compose exec redis redis-cli ttl account:1
```

The server log shows `cache miss key="account:1"` and the `SELECT` for the first read, then `cache hit` and no query. Redis holds the account as plain JSON, with its TTL counting down from 60. To see the fallback, stop Redis and time a read:

```bash
docker compose stop redis
curl -s -w " %{time_total}s\n" localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"
docker compose start redis
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The TTL (60 seconds) and the Redis budget (one retry, 100 ms) are fixed in the code. The Redis in `docker-compose.yml` has no password and no persistence, which is fine for a cache on your machine but not in production. A delete that fails leaves an old balance for up to a minute; that trade-off is acceptable here, not for every app. The cache is shared by every instance of the API, but the rate limiter from lesson 17 still lives in each process's memory.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/Y3u3n6-X2ls) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
