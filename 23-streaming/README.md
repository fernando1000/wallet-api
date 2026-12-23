# Lesson 23: Streaming CSV Exports and File Uploads in Rust with Axum (Backpressure, Body Streams)

Until lesson 22, every response was built in memory before the first byte left, and every request body was read whole. That's fine for a page of 100 transfers. It isn't for an accountant who wants the whole year as one file, or for a 5 MB PDF. This lesson streams data in both directions: a CSV statement that goes from Postgres to the client row by row, with a bounded channel in between that gives us backpressure and stops the query when the client leaves, and a proof of payment upload that is written to disk chunk by chunk, with a size limit we enforce ourselves. On top of [lesson 22](../22-layers): three new crates (`futures-util`, `bytes`, `tokio-stream`) and the `io` feature of `tokio-util`.

![Demo: curl downloads a million transfers as CSV, the first byte arrives in 0.007 s and the server's memory stays flat at about 48 MB; a receipt PDF is uploaded chunk by chunk into uploads/; streaming in both directions](docs/demo.gif)

**Full video tutorial on YouTube (30 min):** https://youtu.be/GofKgLvamus

---

## What it does

| Method | Route | Who | Answer |
|---|---|---|---|
| `GET` | `/accounts/{id}/statement.csv` | the account's owner, or an admin | `200` `text/csv`, every transfer of the account ordered by id, sent as it is read |
| `PUT` | `/transfers/{id}/proof` | either side of the transfer, or an admin | `201` `{"transfer_id": 7, "size_bytes": 575}`; `413` above 5 MB; `415` if it isn't a PDF |
| `GET` | `/transfers/{id}/proof` | either side of the transfer, or an admin | `200` `application/pdf`; `404 proof_not_found` if nothing was uploaded |

A stranger gets `403`, an unknown transfer `404 transfer_not_found`. Every other route answers exactly like lesson 22.

## How it works

### A future vs a stream

A future gives you one value, later. A stream gives you many values, one at a time: you ask for the next one with `next().await`. Axum can send a stream as the response body (`Body::from_stream`), and SQLx can read rows as a stream (`fetch` instead of `fetch_all`), so the rows can go out as soon as they exist.

### The statement: Postgres → channel → client

The repository trait gets a method that isn't `async`. It returns a stream right away, and the rows come later:

```rust
fn statement(&self, account_id: i64) -> BoxStream<'static, Result<Transfer, RepoError>>;
```

`BoxStream` is a stream in a box, so each implementation can return its own kind. `'static` means the stream owns everything it needs, because it outlives the call: the handler returns and the response keeps sending.

The obvious Postgres version (`query_as!(...).fetch(&self.pool)`) fails with `lifetime may not live long enough`: `fetch` borrows the pool through `self`, and a `'static` stream can't hold that borrow. The fix is a small channel:

```rust
let (rows_tx, rows_rx) = mpsc::channel(64);
let pool = self.pool.clone();
tokio::spawn(async move {
    let mut rows = sqlx::query_as!(Transfer, "... ORDER BY id", account_id).fetch(&pool);
    while let Some(row) = rows.next().await {
        // Err means the client went away: stop reading.
        if rows_tx.send(row.map_err(RepoError::from)).await.is_err() {
            break;
        }
    }
});
ReceiverStream::new(rows_rx).boxed()
```

The task owns a clone of the pool (cheap) and holds the query. The channel holds 64 rows. If the client reads slowly, the channel fills up, `send` waits, and Postgres waits too: that one `.await` is the backpressure, and memory stays flat. If the client gives up, the receiving end is dropped, `send` fails, the loop breaks and the connection goes back to the pool. The cached repository passes the call through (a one-time export doesn't belong in Redis), and the in-memory fake uses `stream::iter`.

The handler never collects. The header line is a stream of one item, and `chain` puts it in front of the rows:

```rust
let rows = accounts.statement(user.id, user.role, id).await?;
let header = stream::once(async { Ok(CSV_HEADER.to_string()) });
let lines = rows.map_ok(|transfer| csv_line(&transfer));
let body = Body::from_stream(header.chain(lines));
```

`AccountService::statement` checks who's asking first (the same rule as the history: your own account, or any account for an admin), and only then opens the stream.

### Measured on one million transfers

| | First byte | Peak memory of the server |
|---|---|---|
| Collect into a `Vec`, then one big `String` | 6.7 s | 155 MB (from about 50) |
| Stream | 0.007 s | 48 MB |

The two files are identical, byte for byte. With `curl --limit-rate 512K`, memory stays where it was while the download runs, `pg_stat_activity` shows the query `active` (waiting for the channel, which waits for the client), and stopping curl halfway makes the query disappear.

### Proof of payment uploads, chunk by chunk

`src/app/proofs.rs` holds the business rules and a new port:

```rust
pub const MAX_PROOF_BYTES: u64 = 5 * 1024 * 1024;

pub type Chunks = BoxStream<'static, Result<Bytes, std::io::Error>>;

pub trait ProofStore: Clone + Send + Sync + 'static {
    fn save(&self, transfer_id: i64, chunks: Chunks) -> impl Future<Output = Result<u64, ProofError>> + Send;
    fn open(&self, transfer_id: i64) -> impl Future<Output = Result<Option<Chunks>, ProofError>> + Send;
}
```

`Bytes` is a cheap, shared buffer, so passing chunks around doesn't copy them. `ProofService` decides who may touch a proof: anyone on either side of the transfer (so the receiver can read what the sender uploaded), or an admin. For that, the repository gained `find_transfer`, in all three implementations.

In `src/infra/proofs.rs`, `DiskProofs` only knows a folder (`uploads/`, ignored by Git). Each proof lives at `{transfer_id}.pdf`. `save` writes to `{transfer_id}.part` and renames it at the end, so nobody downloads half a file, and removes the part file if anything fails:

```rust
while let Some(chunk) = chunks.try_next().await? {
    if size == 0 && !chunk.starts_with(b"%PDF-") {
        return Err(ProofError::NotPdf);
    }
    size += chunk.len() as u64;
    if size > MAX_PROOF_BYTES {
        return Err(ProofError::TooLarge);
    }
    file.write_all(&chunk).await?;
}
```

Reading is the mirror image: `ReaderStream` turns an open file into a stream of chunks.

### The limit we write ourselves

Axum's 2 MB default body limit applies to extractors that collect the body, like `Json` or `Bytes`. The upload handler takes the raw `Body` and reads it with `into_data_stream`, so nothing counts for us: before the check above, an 8 MB "PDF" was accepted and written to disk. Now we count after each chunk and stop at the first one past 5 MB, without reading the rest of the body, and the client gets `413 proof_too_large`. The body is the handler's last argument, because it can only be read once.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `lifetime may not live long enough` (returning this value requires that `'1` must outlive `'static`) | a `'static` stream built from `fetch(&self.pool)` | a task that owns a clone of the pool, and an `mpsc` channel |
| `E0599` no method named `try_collect` found | calling a stream method without its trait in scope | `use futures_util::TryStreamExt;` |
| `E0308` mismatched types: expected `std::io::Error`, found `axum::Error` | passing `into_data_stream()` to the port, which speaks I/O errors | `.map_err(std::io::Error::other)` |

## Tests

```bash
cargo test
```

17 unit tests and 43 integration tests (60, all green). The new `tests/files.rs` checks the statement (a header plus one line per transfer, in order, with `text/csv`), a proof uploaded by Alice and downloaded by Bob, the receiver (Carol, a stranger, gets `403`), and a 6 MB file and a PNG, both rejected with nothing left to download. Each test app gets its own temporary folder for proofs, so tests never share files.

## Try it

After `cargo run`, with a token in `$ALICE` (see [lesson 11](../11-authentication) for signing up and logging in):

```bash
curl -s -o statement.csv -w "first byte %{time_starttransfer}s, total %{time_total}s\n" \
  localhost:8080/accounts/1/statement.csv -H "authorization: Bearer $ALICE"
curl -s -T receipt.pdf localhost:8080/transfers/1/proof -H "authorization: Bearer $ALICE"
curl -s -o back.pdf localhost:8080/transfers/1/proof -H "authorization: Bearer $ALICE"
```

To load a million transfers for the statement (as in the video):

```bash
docker compose exec db psql -U wallet -c "INSERT INTO transfers (from_account, to_account, amount_cents, created_at) SELECT 1, 2, 100 + n % 5000, now() - n * interval '1 second' FROM generate_series(1, 1000000) n"
```

## Project structure

```
src/
  app/      proofs.rs (new: ProofService, ProofStore, MAX_PROOF_BYTES), accounts.rs (+ statement), repository.rs (+ statement, find_transfer), ...
  infra/    proofs.rs (new: DiskProofs), postgres/accounts.rs (the channel), cache.rs, memory.rs, ...
  http/     proofs.rs (new: upload, download), accounts.rs (+ statement), error.rs (+ 404/413/415), mod.rs (+ two routes), ...
  domain/   unchanged
tests/
  common/mod.rs (+ temp_proofs, send, read_bytes), files.rs (new), users.rs, accounts.rs, background.rs, platform.rs
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/23-streaming
docker compose up -d
sqlx migrate run
cargo test
cargo run
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes. Uploaded proofs go to `uploads/` in the working directory.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Checking the first bytes for `%PDF-` only rejects files that obviously aren't PDFs; it doesn't prove a file is a valid or safe PDF. A real service would also scan uploads, store them outside the app server (object storage), and limit how many uploads one user can make.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/GofKgLvamus) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
