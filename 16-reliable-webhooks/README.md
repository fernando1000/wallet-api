# Lesson 16: Reliable Webhooks with the Outbox Pattern in a Rust Axum API

Another system wants an HTTP call for every transfer this API makes. Lesson 15 kept its background work in memory, so a crash (`kill -9`) loses whatever was still waiting. This lesson makes webhooks survive that. Every transfer writes a `transfer.created` event to a `webhook_outbox` table in the same Postgres transaction as the money, so both commit together or neither does. A dispatcher job reads the due events every second, sends them with [reqwest](https://github.com/seanmonar/reqwest), and records the outcome: delivered, retry later with exponential backoff (2 s, 4 s, 8 s, 16 s, up to one hour), or give up after 10 attempts. Delivery is at least once, so every event carries an id in a `webhook-id` header and the receiver can skip repeats. Along the way, two compiler errors show why a type used inside a spawned task needs `Send`, `Sync` and `'static`. One new crate: `reqwest`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1 (with the `json` feature), PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: with no receiver running, the server log shows webhook delivery failed for event 3, attempt 2 with retry_in 4s, attempt 3 with retry_in 8s, attempt 4 with retry_in 16s, while the client terminal shows the transfer answered 201 in 0.01 seconds; pkill -9 kills the server (Killed, no shutdown); a third terminal starts the webhook receiver on port 9000, the server comes back, logs webhook delivered event_id=3 attempt=5, and the receiver logs webhook received id=3 event_type=transfer.created](docs/demo.gif)

**Full video tutorial on YouTube (19 min):** https://youtu.be/OZhn1MDWAhY

---

## What it does

The routes are the same as in [lesson 15](../15-background-jobs). What changed is what happens after a transfer:

| What | Where | Behavior |
|---|---|---|
| Event for a new transfer | `POST /transfers` → `webhook_outbox` | One `transfer.created` row, inserted in the transfer's own transaction; a refused transfer writes nothing |
| Event for a replay | `POST /transfers` with an `Idempotency-Key` already used | No second row: the replay returns the saved transfer before the insert |
| Delivery | `webhook_dispatcher`, every second | Up to 10 due events at once, each `POST`ed to `WEBHOOK_URL` with a `webhook-id` header |
| Failure | receiver down, timeout (5 s) or a `4xx` / `5xx` answer | `attempts + 1`, `last_error`, next try after `2^attempt` seconds (at most one hour) |
| Giving up | 10th failed attempt | `failed_at` is set and the event is no longer picked up |
| Crash | `kill -9` at any point | The row is still in the table; the next run of the dispatcher delivers it |
| Shutdown | Ctrl+C or SIGTERM | Same graceful shutdown as lesson 15: the dispatcher stops between batches |

## How it works

### The problem: two systems, two writes

Calling the webhook inside the transfer has two bad endings. Called before the commit, the commit can still fail, and the other system heard about a transfer that never happened. Called after the commit, the process can die in between, and the money moved while nobody heard. There is no way to write to Postgres and to another service at once.

### The outbox: one transaction

So the event goes into a table of our own, in the same transaction. The migration [`20261219180000_webhook_outbox.sql`](migrations/20261219180000_webhook_outbox.sql):

```sql
CREATE TABLE webhook_outbox (
    id BIGSERIAL PRIMARY KEY,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL,
    attempts INT NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    delivered_at TIMESTAMPTZ,
    failed_at TIMESTAMPTZ,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX webhook_outbox_due ON webhook_outbox (next_attempt_at)
    WHERE delivered_at IS NULL AND failed_at IS NULL;
```

The partial index only covers pending rows, so finding due events stays fast as delivered ones pile up. In [`src/repository.rs`](src/repository.rs), right after the transfer row, one more insert on the same `tx`:

```rust
sqlx::query!(
    "INSERT INTO webhook_outbox (event_type, payload) VALUES ('transfer.created', $1)",
    sqlx::types::Json(&transfer) as _
)
.execute(&mut *tx)
.await?;
```

If anything fails before `tx.commit()`, the event rolls back with the money. The `AccountRepository` trait gets two methods, `due_webhooks` (pending rows whose `next_attempt_at` has passed, oldest first) and `record_delivery`, which takes a `DeliveryOutcome`: `Delivered`, `Retry { at, error }` or `GaveUp { error }`. Both are implemented for Postgres and for the in-memory repository.

### Sending with reqwest

[`src/webhooks.rs`](src/webhooks.rs) has a trait for anything that can send an event, so the tests can use a fake:

```rust
pub trait WebhookSender: Clone + Send + Sync + 'static {
    fn send(&self, event: &OutboxEvent) -> impl Future<Output = Result<(), String>> + Send;
}
```

`HttpWebhooks` builds one `reqwest::Client` (it keeps connections open between calls) with a 5-second timeout:

```rust
impl WebhookSender for HttpWebhooks {
    async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
        let body = json!({ "id": event.id, "type": event.event_type, "data": event.payload });
        self.client
            .post(&self.url)
            .header("webhook-id", event.id.to_string())
            .json(&body)
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}
```

Without `error_for_status`, a `500` from the receiver would count as delivered.

### Exponential backoff

```rust
pub fn backoff(attempt: i32) -> Duration {
    let seconds = 2u64.saturating_pow(attempt.max(0) as u32);
    Duration::from_secs(seconds).min(MAX_BACKOFF)
}

pub fn next_step(attempt: i32, result: Result<(), String>, now: DateTime<Utc>) -> DeliveryOutcome {
    match result {
        Ok(()) => DeliveryOutcome::Delivered,
        Err(error) if attempt >= MAX_ATTEMPTS => DeliveryOutcome::GaveUp { error },
        Err(error) => DeliveryOutcome::Retry {
            at: now + backoff(attempt),
            error,
        },
    }
}
```

A short outage gets a quick retry; a long one gives the receiver room to recover. `saturating_pow` stops at the largest `u64` instead of overflowing, and the wait is capped at one hour (`MAX_BACKOFF`). Production systems often add jitter; it is left out so the numbers in the log stay easy to read.

### The dispatcher

[`src/jobs.rs`](src/jobs.rs) has the same shape as lesson 15's cleanup job: an `interval` and a `CancellationToken` inside `tokio::select!`. Each tick calls `deliver_due`, which loads up to 10 due events and sends them in parallel in a `JoinSet`, so one slow receiver costs one timeout, not ten in a row:

```rust
let mut deliveries = JoinSet::new();
for event in events {
    let webhooks = webhooks.clone();
    deliveries.spawn(async move {
        let result = webhooks.send(&event).await;
        (event, result)
    });
}
while let Some(joined) = deliveries.join_next().await {
    // ...
    let attempt = event.attempts + 1;
    let outcome = next_step(attempt, result, Utc::now());
    // log the outcome, then
    repo.record_delivery(event.id, outcome).await
}
```

[`src/main.rs`](src/main.rs) builds `HttpWebhooks` from `WEBHOOK_URL` (default `http://localhost:9000/webhooks` in [`src/config.rs`](src/config.rs)) and spawns `webhook_dispatcher` into the same `JoinSet`, with the same token, so the graceful shutdown from lesson 15 already covers it. A batch that started finishes first; the 5-second timeout keeps that short.

### At least once

If the process dies right after a delivery and before `record_delivery`, the event goes out again on the next run. So delivery is at least once, not exactly once. Every event carries its id, in the body and in the `webhook-id` header, and the receiver should ignore an id it has already processed: the same idea as the idempotency keys from lesson 14, on the other side of the wire.

### A receiver to try it

[`examples/webhook_receiver.rs`](examples/webhook_receiver.rs) is a tiny Axum app on port 9000 that logs every webhook it gets and answers `200`:

```rust
async fn receive(Json(webhook): Json<Webhook>) -> StatusCode {
    tracing::info!(id = webhook.id, event_type = %webhook.event_type, "webhook received");
    StatusCode::OK
}
```

## The errors from the video

1. **`future cannot be sent between threads safely`** (`W` is not `Send`). `deliver_due` spawns a task with a clone of the sender, but inside the function `W` could be any type, even one that must never leave its thread, and a spawned task can run on any thread the runtime picks. Fixed by having the trait promise it: `Clone + Send`.
2. **`error[E0310]: the parameter type W may not live long enough`**. The spawned task can outlive the function; if `W` held a reference, it could point at something already gone. Fixed with `'static`, plus `Sync` because the dispatcher holds a reference across an `.await`: `Clone + Send + Sync + 'static`, the same bounds the repository traits have had since lesson 6.

## Tests

The tests use a `FakeWebhooks` that records the ids it sends and can fail on purpose: one in [`src/webhooks.rs`](src/webhooks.rs) for the unit tests, one in [`tests/api.rs`](tests/api.rs) for the integration tests. New tests:

| Test | What it proves |
|---|---|
| `backoff_doubles_and_caps` (unit test in [`src/webhooks.rs`](src/webhooks.rs)) | 2 s for attempt 1, 8 s for attempt 3, and one hour for attempt 40 |
| `failed_delivery_is_retried` (unit test in [`src/webhooks.rs`](src/webhooks.rs)) | A failed send counts the attempt, keeps the error, doesn't mark the event delivered and moves it out of the due list |
| `replay_writes_no_second_event` | The same idempotency key twice: two `201`, one row in the outbox |
| `transfer_is_delivered_once` | One transfer, `deliver_due` with the fake: one event sent; called again: still one, a delivered event isn't picked up again |

One `cargo test` runs 14 unit tests and 30 integration tests.

## Project structure

```
16-reliable-webhooks/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/                # EXPLAIN ANALYZE scripts from lesson 13
├── examples/
│   └── webhook_receiver.rs   # tiny Axum receiver on port 9000
├── migrations/
│   ├── 20261120171858_create_users.sql               # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql            # accounts and transfers, CHECK constraints, foreign keys
│   ├── 20261212142355_add_password_hash.sql          # nullable password_hash column
│   ├── 20261213170000_add_user_role.sql              # role column, 'user' or 'admin'
│   ├── 20261215180000_transfer_history_indexes.sql   # one index per side of the history
│   ├── 20261216180000_idempotency_keys.sql           # (user_id, key) primary key, transfer_id, created_at
│   └── 20261219180000_webhook_outbox.sql             # outbox table and the partial index on pending rows
├── src/
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff, next_step and their tests
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher, deliver_due
│   ├── main.rs           # main(): config, telemetry, pool, migrations, HttpWebhooks, JoinSet, server, shutdown_signal
│   ├── repository.rs     # OutboxEvent, DeliveryOutcome, the outbox insert, due_webhooks, record_delivery
│   ├── config.rs         # Config with WEBHOOK_URL, AppEnv, ConfigError, config tests
│   ├── accounts.rs       # Account, Transfer, the transfer handler
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password, Amount and the Role enum
│   └── lib.rs            # ApiError, extractors, router, user handlers
└── tests/
    └── api.rs            # integration tests with FakeWebhooks, 30 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/16-reliable-webhooks
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up Alice and Bob, log in, open accounts 1 and 2, and deposit 100.00 for Alice:

```bash
reg() { curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d "{\"name\":\"$1\",\"email\":\"$2@example.com\",\"password\":\"correct horse battery\"}" >/dev/null; }
login() { curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d "{\"email\":\"$1@example.com\",\"password\":\"correct horse battery\"}" | cut -d'"' -f4; }
reg Alice alice; reg Bob bob
ALICE=$(login alice); BOB=$(login bob)
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $BOB" -d '{}'
curl -s -X POST localhost:8080/accounts/1/deposits -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{"amount_cents":10000}'
```

Send a transfer while no receiver is running:

```bash
curl -s -o /dev/null -w "%{http_code} %{time_total}s\n" localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "content-type: application/json" -H "idempotency-key: $(cat /proc/sys/kernel/random/uuid)" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'
```

It answers `201` right away. The server log shows `webhook delivery failed` with `retry_in` 2s, 4s, 8s, ... Now kill the server without a shutdown, start the receiver in a third terminal, and start the server again:

```bash
pkill -9 wallet-api
cargo run --example webhook_receiver   # third terminal: listens on port 9000
cargo run                              # server terminal
```

As soon as the next try is due, the server logs `webhook delivered` and the receiver logs `webhook received` with the same id. The table shows every attempt:

```bash
docker compose exec db psql -P pager=off -U wallet -c "SELECT id, attempts, delivered_at, last_error FROM webhook_outbox"
```

To send the webhooks somewhere else, set `WEBHOOK_URL` (for example in `.env`).

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. There is one `WEBHOOK_URL` for the whole API; letting each customer register their own would be another CRUD. The webhooks are not signed, so a receiver can't tell that a call really came from this API; real providers sign the body with a shared secret (for example an HMAC in a header). With more than one instance of the API, each one runs its own dispatcher and two could pick the same row; `SELECT ... FOR UPDATE SKIP LOCKED` is the usual fix. The receipts from lesson 15 still use the in-memory queue.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/OZhn1MDWAhY) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
