# Lesson 27: gRPC in Rust with Tonic: a Proto Contract, Generated Code, Unary and Server Streaming Calls

In lesson 26 every transfer became an event in NATS JetStream, and a notifier read it in its own process. This lesson, on top of [lesson 26](../26-event-driven), adds a second program that reads the same events: a ledger that keeps one entry for each side of every transfer. Other services ask it questions over [gRPC](https://grpc.io/) with a typed contract, built with [Tonic](https://github.com/hyperium/tonic): one call answers once, and the other streams the entries back one by one.

![Demo: wallet-api publishes transfers to NATS, the ledger records them and answers over gRPC on port 50051](docs/demo.gif)

**Full video tutorial on YouTube (21 min):** https://youtu.be/lTWNxaY7cqc

---

## The result

| Situation | What happens |
|---|---|
| The ledger starts after some transfers were made | it records all of them: a new durable consumer starts at the beginning of the stream |
| A transfer is made while it runs | it prints `recorded 2 entries`: the money leaving one account and arriving in the other |
| The same event arrives twice | the second time nothing goes in (`duplicate event, nothing recorded`) |
| `ledger-cli balance 2` | `account 2: 75.00 from 3 entries` |
| `ledger-cli balance 99` (never seen) | `NotFound: no entries for account 99` |
| `ledger-cli entries 1` | one line per transfer, oldest first, streamed as the rows are read |

The API and its HTTP routes didn't change. Every request answers exactly like lesson 26.

## How it works

### 1. A contract first

In gRPC the API is a contract in a `.proto` file. It lists the calls and the messages they exchange, and a code generator writes the server trait and the client from it, so both sides agree by construction. Messages travel as protobuf, a compact binary format, over HTTP/2, and errors are status codes (`NotFound`, `Internal`) instead of HTTP statuses.

`proto/ledger.proto`:

```protobuf
syntax = "proto3";

package ledger.v1;

service Ledger {
  rpc GetBalance(GetBalanceRequest) returns (GetBalanceResponse);
  rpc ListEntries(ListEntriesRequest) returns (stream Entry);
}

message GetBalanceRequest {
  int64 account_id = 1;
}
```

- Each field has a type and a number. The number, not the name, is what goes over the wire, so a field number is never reused: that's how a contract changes without breaking old clients.
- Money stays in cents, as an `int64`, like the rest of the API.
- `stream` before the return type makes `ListEntries` a server streaming call. `occurred_at` goes as RFC 3339 text, to keep the contract simple.

### 2. Code from a build script

Three new crates: `tonic` (the gRPC library), `prost` and `tonic-prost` (protobuf), and two build dependencies, used only by the build script. `build.rs` sits next to `Cargo.toml`; Cargo compiles and runs it before our crate, and it writes the generated code into `target`:

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: the build script runs on a single thread.
    unsafe { std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?) };
    tonic_prost_build::compile_protos("proto/ledger.proto")?;
    Ok(())
}
```

- The first build fails with `Could not find protoc`: the generator needs the protobuf compiler. Installing it would mean every machine, Docker image and CI run needs it too, so [protoc-bin-vendored](https://crates.io/crates/protoc-bin-vendored) ships it inside a crate (Linux, macOS, Windows) and we point `PROTOC` at it. The Dockerfile and the CI from lesson 25 need nothing new.
- Since edition 2024, `std::env::set_var` is `unsafe` (another thread could be reading the environment). A build script runs on one thread, so we wrap it in `unsafe` and write down why.
- `src/ledger/mod.rs` pulls the generated code in with `tonic::include_proto!("ledger.v1")`, under a module called `pb`.

### 3. The ledger's entries

```sql
CREATE TABLE ledger_entries (
    id BIGSERIAL PRIMARY KEY,
    transfer_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    amount_cents BIGINT NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL,
    UNIQUE (transfer_id, account_id)
);
```

One row per account, per transfer: money leaving is negative, money arriving is positive, so a balance is just a sum. In production the ledger would have its own database; here it shares our Postgres, and nothing else touches this table.

`store::record` (`src/ledger/store.rs`) accepts both event versions from lesson 26, takes the same five values out of either, and inserts one row per side in one transaction, so the two sides are saved together or not at all. NATS delivers at least once, so the insert says `ON CONFLICT (transfer_id, account_id) DO NOTHING`, and `rows_affected` tells how many rows really went in (0 for a duplicate).

### 4. The gRPC server

`LedgerService` holds the pool and implements the generated `Ledger` trait, so the compiler says exactly which calls are missing. Each call gets a `Request` and returns a `Response` or a `Status`:

- **GetBalance** sums and counts the account's rows (`COALESCE` turns the sum of no rows into 0, and `"balance!"` tells SQLx it's never null). No rows means we've never seen the account: `Status::not_found` with a message. A database error becomes `Status::internal`, so the client never sees our SQL.
- **`src/bin/ledger.rs`** is another binary, like the notifier. It connects to Postgres and NATS and creates its own durable consumer, `ledger`. Every durable consumer gets every event, so the notifier and the ledger each read all transfers at their own pace. For each message it parses, records and only then acks; if recording fails there's no ack, so NATS retries.
- That loop runs in a spawned task, and the main task serves gRPC on `LEDGER_ADDR` (default `0.0.0.0:50051`) with `Server::builder().add_service(LedgerServer::new(...)).serve(addr)`.

### 5. A typed client

`src/bin/ledger-cli.rs` is a third binary: `ledger-cli <balance|entries> <account_id>`. `LedgerClient` is generated too, and `get_balance` looks like a normal async function: a request struct in, a response struct out. No JSON, no URL paths, no parsing; if the contract changes, this code stops compiling. A failed call prints the status code and message.

### 6. Streaming the entries

An account can have thousands of entries, so `ListEntries` streams them instead of building one big response. After the contract changes, the build fails with `E0046` (`not all trait items implemented`): the build script regenerated the trait and our service is missing the new call.

```rust
type ListEntriesStream = ReceiverStream<Result<Entry, Status>>;
```

A spawned task reads the rows one at a time with `fetch` and sends each `Entry` into a bounded `mpsc` channel, like the CSV export in lesson 23. The channel is bounded, so a slow client slows down the query instead of filling memory; if `send` fails, the client went away and the task stops. The call returns the receiving side right away, and Tonic sends each entry as it arrives. On the client, `stream.message().await?` gives the next entry, and `None` at the end.

### 7. A test with both sides

`tests/ledger.rs` starts Postgres with testcontainers, records the same hand-built event twice (2 rows, then 0), then starts the real gRPC server on port 0 (any free port) with `serve_with_incoming`, and talks to it with the generated client: account 2 has one entry of 25.00, account 1's stream has exactly one entry of -25.00 and then ends, and an unknown account answers `Code::NotFound`. The new queries go into the offline cache with `cargo sqlx prepare -- --all-targets`, and clippy with `-D warnings` stays clean.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `Could not find protoc` | the first build with `tonic-prost-build` | `protoc-bin-vendored`, and `PROTOC` set in `build.rs` |
| `E0133` (`set_var` is unsafe) | setting `PROTOC` in edition 2024 | an `unsafe` block with a `SAFETY` comment: the build script is single-threaded |
| `E0046` (not all trait items implemented) | after adding `ListEntries` to the contract | implement `list_entries` and the `ListEntriesStream` type |
| `NotFound: no entries for account 99` | asking for an account the ledger never saw | nothing: that's the status we chose |

## Tests

```bash
cargo test
```

21 unit tests and 44 integration tests (43 from lesson 26 + 1 for the ledger), 65 in all, green.

## Try it

Three terminals, from this folder, after the steps in [Running it](#running-it):

```bash
cargo run
cargo run --bin ledger
```

Make a few transfers (log in as in lesson 11, then `POST /transfers` with the token and an `Idempotency-Key` header). The ledger prints `recorded 2 entries` for each. Then, in the third terminal:

```bash
cargo run --bin ledger-cli -- balance 2
cargo run --bin ledger-cli -- balance 99
cargo run --bin ledger-cli -- entries 1
```

The ledger only sees transfers. Deposits aren't events, so a balance here is the money moved by transfers.

## Project structure

```
proto/ledger.proto        (new: the Ledger service and its messages)
build.rs                  (new: protoc from a crate, code generation)
Cargo.toml                (+ tonic, tonic-prost, prost; build: tonic-prost-build, protoc-bin-vendored)
migrations/..._ledger_entries.sql  (new: the ledger_entries table)
src/ledger/mod.rs         (new: the generated code, under pb)
src/ledger/store.rs       (new: record, two entries per event, ON CONFLICT DO NOTHING)
src/ledger/service.rs     (new: LedgerService, GetBalance and ListEntries)
src/bin/ledger.rs         (new: the durable consumer and the gRPC server)
src/bin/ledger-cli.rs     (new: the typed client)
tests/ledger.rs           (new: records once, then server and client on a random port)
.sqlx/                    (refreshed for the new queries)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains), Docker with Compose and the SQLx CLI 0.9. No `protoc` install needed. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/27-grpc
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run
```

The ledger reads `DATABASE_URL` (from `.env`), `NATS_URL` (default `nats://localhost:4222`) and `LEDGER_ADDR` (default `0.0.0.0:50051`); the client reads `LEDGER_URL` (default `http://localhost:50051`). Start the API before the ledger: the API creates the `TRANSFERS` stream. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The gRPC server runs without TLS or authentication, so anyone who can reach port 50051 can read every account's entries; a real service would use TLS and check a token. The ledger shares the API's database here, and a message it can't parse is skipped without an ack, so NATS redelivers it; a real system would send it to a dead-letter subject.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/lTWNxaY7cqc) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
