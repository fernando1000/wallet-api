# Lesson 15: Background Jobs with Tokio in a Rust Axum API

Every transfer now sends a receipt. There is no email provider in this series, so `send_receipt` plays its part: it waits two seconds, like a slow network call, and logs the result. Called inside the handler, it makes every `POST /transfers` take two seconds. This lesson takes that slow work out of the request path, three ways: first with `tokio::spawn` (and the `'static` borrow error that comes with it), then with a single worker fed by a bounded `mpsc` channel, which gives backpressure. A second job runs on a timer and deletes old idempotency keys, which lesson 14 kept forever, using `tokio::select!` and a `CancellationToken`. Finally, a graceful shutdown like a real deploy: on Ctrl+C or SIGTERM the server stops taking new requests, finishes the ones in flight, the worker drains the queue, the cleanup job stops, and only then does the process exit, with a 30-second limit. An idempotent replay never sends a second receipt. One new crate: `tokio-util`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0, [serde_json](https://github.com/serde-rs/json) 1.0.154 and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: the server is running; three POST /transfers in a row answer 201 in about 0.01 seconds each, because the receipts are queued instead of sent inside the request; Ctrl+C on the server logs shutdown signal received, server stopped, waiting for background jobs, cleanup job stopped, then the worker drains the queue: receipt sent for transfer 7, sending and sent for transfers 8 and 9, two seconds apart, receipt worker stopped, and all background jobs finished before the prompt comes back](docs/demo.gif)

**Full video tutorial on YouTube (16 min):** https://youtu.be/bGANe8rddgI

---

## What it does

The routes are the same as in [lesson 14](../14-idempotency-keys). What changed is what happens around them:

| What | Where | Behavior |
|---|---|---|
| Receipt for a new transfer | `POST /transfers` → channel → `receipt_worker` | The handler answers `201` right away; the receipt is sent in the background, one at a time |
| Receipt for a replay | `POST /transfers` with an `Idempotency-Key` already used | `201` with `Idempotent-Replayed: true` and no second receipt |
| Receipt for a refused transfer | `POST /transfers` with `422` / `404` | nothing is queued |
| Cleanup of idempotency keys | `cleanup_keys`, every hour (and once at startup) | deletes keys older than 24 hours and logs how many |
| Shutdown | Ctrl+C or SIGTERM | stop accepting, finish requests in flight, stop the cleanup job, drain the receipt queue, exit; gives up after 30 seconds |

## How it works

### The slow work

[`src/jobs.rs`](src/jobs.rs) stands in for an email provider:

```rust
pub async fn send_receipt(transfer: &Transfer) {
    tracing::info!(transfer_id = transfer.id, "sending receipt");
    tokio::time::sleep(Duration::from_secs(2)).await;
    tracing::info!(
        transfer_id = transfer.id,
        amount_cents = transfer.amount_cents,
        "receipt sent"
    );
}
```

Awaited inside the handler, the client waits for it: `201` in 2.0 seconds. The money already moved; the receipt doesn't need to hold up the response.

### `tokio::spawn` needs owned data

`tokio::spawn(jobs::send_receipt(&transfer))` doesn't compile (see the errors below): a spawned task can outlive the handler, so everything it holds must be `'static`. Cloning the transfer and moving it into the task fixes it, and the response comes back in milliseconds. But that task has no owner: nobody limits how many run at once, nobody waits for it, and if the process stops in the middle, the receipt is lost.

### One worker and a bounded channel

So the receipts go through a queue. The worker owns the receiving end and sends one receipt at a time:

```rust
pub async fn receipt_worker(mut receipts: mpsc::Receiver<Transfer>) {
    while let Some(transfer) = receipts.recv().await {
        send_receipt(&transfer).await;
    }
    tracing::info!("receipt worker stopped");
}
```

The sending end reaches the handler through the router as an `Extension` (see `router` in [`src/lib.rs`](src/lib.rs)). In [`src/accounts.rs`](src/accounts.rs), only a newly created transfer is queued, so a replay never sends a second receipt:

```rust
TransferOutcome::Created(transfer) => {
    tracing::info!(
        transfer_id = transfer.id,
        amount_cents = transfer.amount_cents,
        "transfer completed"
    );
    if receipts.send(transfer.clone()).await.is_err() {
        tracing::error!(transfer_id = transfer.id, "receipt worker is gone");
    }
    Ok((StatusCode::CREATED, Json(transfer)).into_response())
}
```

The channel is created with room for 100 receipts (`mpsc::channel(100)`). When it is full, `send` waits for a free slot: that is backpressure. The queue can't grow until it eats all the memory; the requests slow down instead.

### A job on a timer

The repository got one more method, `delete_expired_keys`, implemented for Postgres (`DELETE FROM idempotency_keys WHERE created_at < $1`) and for the in-memory repository in [`src/repository.rs`](src/repository.rs). The job calls it every hour and listens for a stop signal at the same time:

```rust
pub async fn cleanup_keys<A: AccountRepository>(repo: A, stop: CancellationToken) {
    let mut every_hour = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = every_hour.tick() => {
                let older_than = Utc::now() - chrono::Duration::hours(24);
                match repo.delete_expired_keys(older_than).await {
                    Ok(count) => tracing::info!(count, "expired idempotency keys removed"),
                    Err(err) => tracing::error!(error = %err, "key cleanup failed"),
                }
            }
        }
    }
    tracing::info!("cleanup job stopped");
}
```

`select!` waits for whichever comes first. The first `tick()` of an `interval` completes immediately, so the job also runs once at startup. An error is logged and the loop goes on: one failed cleanup doesn't kill the job.

### Graceful shutdown

[`src/main.rs`](src/main.rs) keeps every background task in a `JoinSet`, so none of them runs loose:

```rust
let (receipts_tx, receipts_rx) = mpsc::channel(100);
let mut background = JoinSet::new();
background.spawn(receipt_worker(receipts_rx));
let stop = CancellationToken::new();
background.spawn(cleanup_keys(account_repo.clone(), stop.clone()));
let app = router(user_repo, account_repo, keys, receipts_tx);
tracing::info!(port = config.port, env = ?config.env, "starting server");
axum::serve(listener, app)
    .with_graceful_shutdown(shutdown_signal())
    .await
    .unwrap();
tracing::info!("server stopped, waiting for background jobs");
stop.cancel();
match tokio::time::timeout(Duration::from_secs(30), background.join_all()).await {
    Ok(_) => tracing::info!("all background jobs finished"),
    Err(_) => tracing::warn!("background jobs did not finish in time"),
}
```

`shutdown_signal` resolves on Ctrl+C or on SIGTERM, which is what Docker and Kubernetes send on a deploy:

```rust
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut terminate = signal(SignalKind::terminate()).expect("failed to listen for SIGTERM");
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutdown signal received");
}
```

The order matters:

1. `with_graceful_shutdown` stops accepting connections and waits for the requests in flight, so a transfer that already started still queues its receipt.
2. When `serve` returns, the router is dropped, and with it every `Sender`. The channel closes, and `recv()` returns `None` only after the worker has taken every receipt still in the queue. The worker drains the queue and stops by itself.
3. `stop.cancel()` ends the cleanup job's loop.
4. `join_all` waits for both, and `timeout` makes sure a stuck job can't hold the process forever. The orchestrator will kill it anyway after its own grace period (30 seconds by default in Kubernetes).

## The errors from the video

1. **``error[E0597]: `transfer` does not live long enough``.** `tokio::spawn(jobs::send_receipt(&transfer))` borrows a local variable of the handler, but the task may run after the handler returns, so the borrow would have to be `'static`. Fixed by giving the task its own copy: `let receipt = transfer.clone();` and `tokio::spawn(async move { jobs::send_receipt(&receipt).await });`.
2. **A receipt that never arrives.** With fire-and-forget `tokio::spawn`, a Ctrl+C right after a transfer leaves `sending receipt` as the last log line, with no `receipt sent`: the process exited with the task in the middle, and the work was lost. The worker, the `JoinSet` and the graceful shutdown fix it: the same Ctrl+C now waits for every receipt in the queue, as the demo shows.

## Tests

`spawn_app` in [`tests/api.rs`](tests/api.rs) creates the channel, gives the sending end to the router and returns the receiving end, so a test can look into the queue with `try_recv()` without a worker and without waiting two seconds. New tests:

| Test | What it proves |
|---|---|
| `transfer_queues_a_receipt` | A transfer answers `201` and the queue holds that transfer, with the same id |
| `refused_transfer_queues_nothing` | A refused transfer (`422 insufficient_funds`) leaves the queue empty |
| `replay_sends_one_receipt` | The same key twice: two `201`, the second with `idempotent-replayed: true`, and exactly one receipt in the queue |
| `cleanup_stops_when_cancelled` (unit test in [`src/jobs.rs`](src/jobs.rs)) | A cancelled token makes `cleanup_keys` return within one second (`tokio::time::timeout`), with the in-memory repository |

The unit test `concurrent_transfers_never_overdraw` in [`src/accounts.rs`](src/accounts.rs) now passes a sender to the handler and keeps the receiver alive. One `cargo test` runs 12 unit tests and 28 integration tests.

## Project structure

```
15-background-jobs/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/                # EXPLAIN ANALYZE scripts from lesson 13
├── migrations/
│   ├── 20261120171858_create_users.sql               # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql            # accounts and transfers, CHECK constraints, foreign keys
│   ├── 20261212142355_add_password_hash.sql          # nullable password_hash column
│   ├── 20261213170000_add_user_role.sql              # role column, 'user' or 'admin'
│   ├── 20261215180000_transfer_history_indexes.sql   # one index per side of the history
│   └── 20261216180000_idempotency_keys.sql           # (user_id, key) primary key, transfer_id, created_at
├── src/
│   ├── jobs.rs           # send_receipt, receipt_worker, cleanup_keys and its test
│   ├── main.rs           # main(): config, telemetry, pool, migrations, channel, JoinSet, server, shutdown_signal
│   ├── accounts.rs       # Account, Transfer, the transfer handler that queues the receipt
│   ├── repository.rs     # TransferOutcome, delete_expired_keys, Postgres and in-memory repositories
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── config.rs         # Config with JWT_SECRET, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password, Amount and the Role enum
│   └── lib.rs            # ApiError, extractors, router (with the receipts Extension), user handlers
└── tests/
    └── api.rs            # integration tests: spawn_app() returns the receiver, 28 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/15-background-jobs
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all six migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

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

Send three transfers in a row and print the status and the time of each:

```bash
for i in 1 2 3; do curl -s -o /dev/null -w "%{http_code} %{time_total}s\n" localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "content-type: application/json" -H "idempotency-key: $(cat /proc/sys/kernel/random/uuid)" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'; done
```

Each one answers `201` in a few milliseconds, while the server log shows the receipts going out two seconds apart. Press Ctrl+C in the server terminal right away: the log shows `shutdown signal received`, the remaining receipts being sent, `receipt worker stopped` and `all background jobs finished` before the prompt returns. Press Ctrl+C only once; the process waits for the queue on its own, for at most 30 seconds.

To see the cleanup job remove keys, make the existing keys look two days old and start the server again (the job runs once at startup):

```bash
docker compose exec db psql -U wallet -d wallet -c "UPDATE idempotency_keys SET created_at = now() - interval '2 days'"
cargo run   # expired idempotency keys removed count=3
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The receipt queue lives in memory: the graceful shutdown drains it on a normal stop, but if the process crashes or is killed, the receipts still in the queue are lost, and a transfer whose receipt was never sent has no record of it. The next lesson keeps that work in the database (a transactional outbox). With more than one instance of the API, each one runs its own cleanup job; deleting old keys twice is harmless, but jobs that must run once need a lock or a scheduler.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/bGANe8rddgI) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
