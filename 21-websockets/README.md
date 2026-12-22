# Lesson 21: Real-Time Updates in a Rust Axum API (WebSockets and a Tokio broadcast channel)

At the end of lesson 20, the only way for Bob to find out that Alice sent him money was to ask again: `GET /accounts/2`, over and over. This lesson makes the API speak first. A WebSocket route at `/ws` checks the token before the connection opens, every new transfer publishes one event on a [Tokio broadcast channel](https://docs.rs/tokio/latest/tokio/sync/broadcast/index.html), and each open socket keeps only its own user's transfers and pushes them as JSON text messages. On the way: a transfer that committed but never answered (a panic from unwrapping a send with no listeners, with the retry saved by the idempotency key from lesson 14), the `E0308` error from `Message::Text` expecting `Utf8Bytes`, a client that falls behind (`RecvError::Lagged`), a token leaking into the logs through the query string, and a proper goodbye on shutdown (close code `1001`) with a `CancellationToken` and a `TaskTracker`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9 (`ws` feature), [Tokio](https://tokio.rs/) 1.54.1, [tokio-util](https://github.com/tokio-rs/tokio/tree/master/tokio-util) 0.7.20 (`rt` feature), [utoipa](https://github.com/juhaku/utoipa) 6.0.0, utoipa-swagger-ui 10.0.2, [tracing](https://github.com/tokio-rs/tracing) 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [redis](https://github.com/redis-rs/redis-rs) 1.8.5, Redis 8, [tower](https://github.com/tower-rs/tower) 0.5.3, [dashmap](https://github.com/xacrimon/dashmap) 6.2.1, [reqwest](https://github.com/seanmonar/reqwest) 0.13.5, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [serde_json](https://github.com/serde-rs/json) 1.0.154, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 (with the `redis` feature), [uuid](https://github.com/uuid-rs/uuid) 1.29.3, [tokio-tungstenite](https://github.com/snapview/tokio-tungstenite) 0.29.0 and [futures-util](https://github.com/rust-lang/futures-rs) 0.3.34.

![Demo: the live page at /live is connected as bob@example.com; in the terminal, Alice sends 2500 cents to account 2 with curl, and the page shows "#3 · account 1 → 2 · $25.00" without a refresh; a second transfer of 700 cents appears on top as #4](docs/demo.gif)

**Full video tutorial on YouTube (19 min):** https://youtu.be/pf_1Xy2HNOo

---

## What it does

Every route from [lesson 20](../20-openapi) stays the same. Two new ones:

| Route | What it serves |
|---|---|
| `GET /ws?token=...` | The WebSocket. The token is checked first: a bad one gets `401` and no socket is opened. Then each transfer that involves this user arrives as a text message: `{"transfer_id":3,"from_account":1,"to_account":2,"amount_cents":2500}` |
| `GET /live` | A tiny HTML page (in `static/live.html`, compiled into the binary with `include_str!`) that logs in, opens the socket and lists each transfer as it arrives |

Browsers can't set an `Authorization` header on a WebSocket, so the token travels in the query string, and `/ws` sits outside the auth middleware.

## How it works

### One channel, many sockets

A transfer happens in one task and every open socket lives in another. A [`broadcast`](https://docs.rs/tokio/latest/tokio/sync/broadcast/index.html) channel has one sender and any number of receivers, and each receiver gets its own copy of every message. In [`src/live.rs`](src/live.rs), `Live` wraps the sender and travels as an Axum extension, the same way the receipts channel did in lesson 15:

```rust
#[derive(Clone, Debug, Serialize)]
pub struct TransferEvent {
    pub transfer_id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    #[serde(skip)]
    pub from_user: i64,
    #[serde(skip)]
    pub to_user: i64,
}

impl Live {
    pub fn new(capacity: usize) -> Self {
        let (events, _) = broadcast::channel(capacity);
        // ...
    }

    pub fn publish(&self, event: TransferEvent) {
        // Err only means nobody is connected right now.
        let _ = self.events.send(event);
    }
}
```

The users on each side are skipped in the JSON but used to filter. `main` creates it with room for 64 events. The transfer handler publishes only for a new transfer (a replay doesn't move money), after looking up the receiving account to know its owner.

### Nobody listening is not an error

The first version was `self.events.send(event).unwrap()`. With no page open, `send` returns `Err(SendError)`, the handler panicked, and `curl` got `Empty reply from server`, after the transfer had already committed. Alice's balance had moved. Her retry with the same `Idempotency-Key` got `201` with `Idempotent-Replayed: true`, so there was no second charge. The fix is to ignore that result on purpose, with a comment that says why.

### The socket handler

`connect` checks the token with `AuthUser::from_token` (the part of the header check that now has its own function), subscribes **before** the upgrade so no transfer slips by while the connection opens, and hands the socket to `push_transfers`:

```rust
loop {
    tokio::select! {
        event = events.recv() => match event {
            Ok(event) if event.from_user == user_id || event.to_user == user_id => {
                let text = serde_json::to_string(&event).unwrap();
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            Ok(_) => {}
            Err(RecvError::Lagged(missed)) => { /* warn, and send {"missed":N} */ }
            Err(RecvError::Closed) => break,
        },
        _ = closing.cancelled() => { /* close frame 1001, then break */ }
        message = socket.recv() => match message {
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
            Some(Ok(_)) => {}
        },
    }
}
```

The second branch matters: without it, a closed tab would keep its task (and its receiver) alive until the next transfer. `Lagged` means this socket fell more than 64 events behind; that's no reason to disconnect, so the client is told how many it missed and can reload the history.

### The token stays out of the logs

The request span logged `uri = %request.uri()`, and with `/ws?token=eyJ...` that put a valid token in every log line for the connection: anyone who can read the logs could be Bob for fifteen minutes. In [`src/lib.rs`](src/lib.rs), the span now logs `path = %request.uri().path()`.

### A proper goodbye on shutdown

Stopping the server used to drop every socket, and the page saw close code `1006` (no goodbye). `Live` also holds a [`CancellationToken`](https://docs.rs/tokio-util/latest/tokio_util/sync/struct.CancellationToken.html) and a [`TaskTracker`](https://docs.rs/tokio-util/latest/tokio_util/task/task_tracker/struct.TaskTracker.html). Each socket task is wrapped with `track_future`, and the graceful shutdown in `main` calls `live.shutdown()`: cancel the token, then wait for every socket to send `CloseFrame { code: close_code::AWAY, reason: "server shutting down" }` and finish.

## The errors from the video

**`curl: (52) Empty reply from server`**, with `called Result::unwrap() on an Err value: SendError(...)` in the log. A broadcast `send` fails when there are no receivers, and the handler unwrapped it after the transfer had committed. Fixed with `let _ =` and a comment.

**`error[E0308]: mismatched types: expected Utf8Bytes, found String`**. In Axum 0.8, `Message::Text` holds `Utf8Bytes`, bytes already checked to be valid UTF-8 (cheap to clone). The compiler suggests the fix: `Message::Text(text.into())`.

## Tests

No existing route changed, so every test from lesson 20 still passes. A WebSocket needs a real connection, so `serve` starts the app on a free port with `tokio::spawn` and returns its `ws://` address; the client side is [tokio-tungstenite](https://github.com/snapview/tokio-tungstenite). Two new integration tests:

| Test | What it proves |
|---|---|
| `live_socket_gets_only_your_transfers` | Bob and Carol connect; Alice sends Bob $25; Bob gets the event within 5 seconds with the right account and amount, and Carol gets nothing in 300 ms |
| `live_socket_needs_a_valid_token` | A bad token gets `401` before any socket opens (tungstenite returns it as `Error::Http`) |

One `cargo test` runs 17 unit tests and 40 integration tests.

## Project structure

```
21-websockets/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume, and Redis 8
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/                # EXPLAIN ANALYZE scripts from lesson 13
├── examples/
│   └── webhook_receiver.rs   # tiny Axum receiver on port 9000 (lesson 16)
├── migrations/           # the same seven migrations as lesson 20
├── static/
│   └── live.html         # the /live page: login, WebSocket, list of transfers
├── src/
│   ├── live.rs           # TransferEvent, Live (broadcast sender, CancellationToken, TaskTracker), /ws and /live handlers
│   ├── lib.rs            # ApiError, extractors, router with /ws and /live outside the auth middleware, request span with the path only
│   ├── accounts.rs       # account and transfer handlers; a new transfer publishes a TransferEvent
│   ├── auth.rs           # register, login, AuthUser::from_token
│   ├── docs.rs           # ApiDoc (#[derive(OpenApi)]), BearerAuth (lesson 20)
│   ├── health.rs         # health, ready and ReadyReport (lesson 19)
│   ├── pagination.rs     # Cursor, Direction, Order, Page<T>
│   ├── domain.rs         # UserName, Email, Password, Amount, Role
│   ├── metrics.rs        # METRICS static, track_requests middleware (lesson 19)
│   ├── cache.rs          # Cache and CachedAccountRepository<R> (lesson 18)
│   ├── rate_limit.rs     # token bucket Tower layer (lesson 17)
│   ├── webhooks.rs       # WebhookSender, HttpWebhooks, backoff (lesson 16)
│   ├── jobs.rs           # receipts, cleanup_keys, webhook_dispatcher (lessons 15 and 16)
│   ├── repository.rs     # repositories for Postgres and in memory, the outbox
│   ├── idempotency.rs    # IdempotencyKey extractor (lesson 14)
│   ├── config.rs         # Config, AppEnv, ConfigError
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   └── main.rs           # main(): config, telemetry, pool, migrations, jobs, cache, Live, server, shutdown
└── tests/
    └── api.rs            # integration tests, including two over a real WebSocket
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/21-websockets
docker compose up -d
sqlx migrate run
cargo test
cargo run
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

Then register Alice and Bob, open an account for each and deposit into Alice's (the same requests as in lesson 20, or from the Swagger page at http://localhost:8080/docs). Open http://localhost:8080/live, log in as Bob (the form is filled with `bob@example.com` and `correct horse battery`; change them to match what you registered) and click Connect. Now send a transfer from Alice to Bob's account:

```bash
curl -s localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "content-type: application/json" \
  -H "Idempotency-Key: $(uuidgen)" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'
```

The page shows `#… · account 1 → 2 · $25.00` the moment the transfer commits. Stop the server with Ctrl+C and the page says `Disconnected: server shutting down`.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The page uses `ws://`; in production the socket must use `wss://` (TLS), and the token should be short-lived, because it travels in the URL. The broadcast channel lives in one process: with more than one instance of the API, the events need a shared bus (for example, Redis pub/sub or Postgres `LISTEN/NOTIFY`).

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/pf_1Xy2HNOo) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
