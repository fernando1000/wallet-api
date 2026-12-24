# Lesson 26: Event-Driven Rust with NATS JetStream: Outbox, Relay, Durable Consumers and Versioned Events

After 25 lessons the API already sends transfers to two places: webhooks with retries (lesson 16) and live updates over WebSockets (lesson 21). Both are wired inside the API, so every new receiver means new API code and a new deploy, and the WebSocket channel lives in memory: if nobody is connected, the event is gone. This lesson, on top of [lesson 25](../25-docker-ci), adds a place to leave every transfer that any program can read, now or later: a [NATS](https://nats.io/) message broker with JetStream.

![Demo: wallet-api publishes transfers.completed to NATS, and a notifier, a fraud check and analytics read it](docs/demo.gif)

**Full video tutorial on YouTube (19 min):** https://youtu.be/yz2eNJ77QlI

---

## The result

| Situation | What happens |
|---|---|
| A transfer is made | its event is saved in the same transaction, published within a second, and printed by the notifier |
| The notifier was stopped during two transfers | it prints both when it starts again, from where it stopped |
| NATS is down during a transfer | the transfer still works; the event waits in the outbox and is published when NATS is back |
| The API crashes between saving and publishing | the row is sent again, and JetStream drops the duplicate by its ID |
| The event changes to version 2 and the old notifier can't read it | nothing is lost: it's never acked, so NATS keeps redelivering it every 10 s until a reader that knows version 2 starts |

The HTTP routes didn't change. Every request answers exactly like lesson 25.

## How it works

### 1. NATS in Compose

One more service: the official `nats:2` image with `--jetstream`, on port 4222. The API container finds it by name, `nats://nats:4222`.

- **A subject** is a name a message is sent to, like `transfers.completed`.
- **Plain NATS** only delivers to whoever is listening right now. **JetStream** adds a stream that stores the messages.
- **A consumer** reads the stream and acks each message. Whatever it doesn't ack, it gets again. So delivery is at least once: a message can arrive twice, but it doesn't disappear.

### 2. The event is a contract

The event lives in `src/domain/events.rs`: it's a business fact, not a NATS detail. The subject is a constant, so the producer and the consumer can't spell it differently. The payload goes in a versioned envelope:

```rust
pub struct Envelope<T> {
    pub version: u32,
    pub data: T,
}

pub struct TransferCompletedV1 {
    pub transfer_id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    pub occurred_at: DateTime<Utc>,
}
```

We don't send our `Transfer` struct as it is: other programs depend on this JSON, so it gets its own type, built with a `From<&Transfer>` implementation.

### 3. An outbox for events

Publishing right after the commit has a gap: if the API dies between the commit and the publish, the money moved and nobody hears about it. Lesson 16 solved this for webhooks with an outbox, and the same idea works here:

```sql
CREATE TABLE event_outbox (
    id BIGSERIAL PRIMARY KEY,
    subject TEXT NOT NULL,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);

CREATE INDEX event_outbox_pending ON event_outbox (id) WHERE published_at IS NULL;
```

The transfer inserts its event next to the webhook insert, in the same transaction: both are saved, or neither. The partial index covers only the rows still waiting, so the relay's query stays fast as the table grows.

### 4. The relay

`src/infra/events.rs` uses [async-nats](https://github.com/nats-io/nats.rs), the official Rust client. On start it connects and calls `get_or_create_stream` for a stream named `TRANSFERS` that stores every subject under `transfers.>` (safe on every start: if it exists, we just get it back). Then, once a second, `publish_pending`:

```rust
let mut headers = async_nats::HeaderMap::new();
headers.insert("Nats-Msg-Id", row.id.to_string().as_str());
let payload = serde_json::to_vec(&row.payload)?;
self.jetstream
    .publish_with_headers(row.subject.clone(), headers, payload.into())
    .await?
    .await?;
```

- It reads up to 100 unpublished rows in order, with `FOR UPDATE SKIP LOCKED`, so two copies of the API never take the same rows.
- **Two awaits:** the first sends the message, the second waits for JetStream to confirm it stored it. Only then is the row marked as published.
- **`Nats-Msg-Id`** is the outbox row's ID. If the API dies before the commit, the row goes again and JetStream sees the same ID and drops the copy.
- Every `?` turns the Postgres or NATS error into `async_nats::Error`, a boxed error type. A failure is only a warning (`event relay failed, will retry`): the rows stay in the table for the next tick. The loop stops with the same cancellation token as the other background jobs.

### 5. A durable consumer, in its own program

Any file in `src/bin` becomes its own binary that uses our library, so the consumer is `src/bin/notifier.rs` (`cargo run --bin notifier`). It opens the stream with `get_stream` (the API creates it, so the API starts first) and creates a pull consumer:

```rust
pull::Config {
    durable_name: Some("notifier".to_string()),
    ack_wait: Duration::from_secs(10),
    ..Default::default()
}
```

- **Durable:** NATS remembers, by name, how far this consumer got, even while it isn't running.
- **`ack_wait`:** a message not acked in 10 seconds is delivered again.
- **Pull:** the consumer asks for messages. `messages()` returns an async stream, and `next()` waits for the next one. For each message it reads the envelope, prints a line (cents as dollars with two digits) and acks. If it can't read it, it prints the error and doesn't ack.

### 6. Changing the event without breaking anyone

A new requirement: notify a user, not an account. We can't change version 1, because other programs already read it and can't all be updated at the same moment. So version 2 is a new type, where each side is a `Party` with an account ID and a user ID. The transfer already locks both accounts; that query now also reads the user ID (the receiver is now fetched like the sender), and the API publishes version 2.

The old notifier, still running, prints `could not read event: missing field from_account`, and the same event comes back 10 s later, and again: never acked, so never lost. The fix is a reader that checks the version first:

```rust
#[derive(Deserialize)]
struct Version {
    version: u32,
}

impl TransferCompleted {
    pub fn parse(bytes: &[u8]) -> Result<Self, EventError> {
        let Version { version } = serde_json::from_slice(bytes)?;
        match version {
            1 => Ok(Self::V1(serde_json::from_slice::<Envelope<_>>(bytes)?.data)),
            2 => Ok(Self::V2(serde_json::from_slice::<Envelope<_>>(bytes)?.data)),
            other => Err(EventError::UnknownVersion(other)),
        }
    }
}
```

The small `Version` struct has only one field, so Serde ignores the rest; then the bytes are read again with the right type. `EventError` (with [thiserror](https://github.com/dtolnay/thiserror)) has two cases: bad JSON, converted by `#[from]`, and an unknown version. The notifier matches on the result: old events still print accounts, new ones print users. Restarted, it prints the stuck event as version 2.

In real life the order matters: ship the readers that understand version 2 first, then start publishing it.

### 7. Tests and the query cache

Three unit tests read hand-written JSON: version 1, version 2 (with `let else` and a clear panic if it's the other one), and version 3, which must fail with `UnknownVersion(3)`. If someone renames a field, a test breaks, not a program we never saw. We added two queries, so the offline query cache from lesson 25 is refreshed with `cargo sqlx prepare -- --all-targets`, and clippy with `-D warnings` stays clean.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `WARN event relay failed, will retry` | NATS stopped during a transfer | nothing: the event waits in the outbox and is published when NATS is back |
| `could not read event: missing field from_account` | the old notifier reading a version 2 event | a reader that checks `version` first and matches on it |

## Tests

```bash
cargo test
```

21 unit tests (18 from lesson 25 + 3 for the event versions) and 43 integration tests, 64 in all, green.

## Try it

Three terminals, from this folder, after the steps in [Running it](#running-it):

```bash
cargo run
cargo run --bin notifier
```

Make a transfer: log in as in lesson 11, then `POST /transfers` with the token and an `Idempotency-Key` header. The server logs `events published count=1` and the notifier prints the transfer. Then try what the video does:

```bash
docker compose stop nats
docker compose start nats
```

Make a transfer between the two commands: it still answers `201`, and the event arrives when NATS is back. Stop the notifier with Ctrl+C, make two transfers, start it again: it prints both.

## Project structure

```
docker-compose.yml        (+ the nats service with JetStream)
Cargo.toml                (+ async-nats)
migrations/..._event_outbox.sql  (new: the event_outbox table and a partial index)
src/domain/events.rs      (new: the subject, the envelope, versions 1 and 2, parse and EventError, tests)
src/infra/events.rs       (new: EventRelay, publish_pending and the relay loop)
src/infra/postgres/accounts.rs  (the transfer writes the event; the receiver's user ID is read too)
src/bin/notifier.rs       (new: the durable consumer)
src/config.rs, src/main.rs  (NATS_URL, start the relay)
.sqlx/                    (refreshed for the new queries)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/26-event-driven
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run
```

The API reads `NATS_URL` (default `nats://localhost:4222`) and won't start without NATS. Or run everything in containers with `docker compose up -d --build`. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data, including the stream).

## Important note

This project is for learning. At-least-once delivery means a consumer can see the same event twice (for example, if it dies after printing and before acking), so a real consumer makes its work idempotent, for instance by keeping the `transfer_id`s it already handled. The outbox table also grows forever here; a real system deletes or archives published rows. NATS runs without authentication or TLS, and its stream lives inside the container.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/yz2eNJ77QlI) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
