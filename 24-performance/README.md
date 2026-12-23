# Lesson 24: Rust Performance: Benchmark, Profile, Fix (oha, Flamegraphs, Criterion)

The CSV statement from lesson 23 streams: the first byte arrives in milliseconds and memory stays flat. But a million rows still took 1.3 seconds, and the export holds a database connection the whole time. This lesson makes it faster the right way: we measure first, find where the time goes, and only then change code. Three tools, three questions: a load test (how fast is it for many users at once?), a profiler (where does the time go inside the program?) and a benchmark (did this one function get faster?). On top of [lesson 23](../23-streaming): [criterion](https://github.com/bheisler/criterion.rs) as a dev dependency, debug info in the release profile, and batches in two places.

![Demo: one export of a million CSV rows goes from 1.32 s to 0.72 s, the load test from 1.10 to 2.69 requests per second, cmp says the two files are the same bytes, and a flamegraph of the server](docs/demo.gif)

**Full video tutorial on YouTube (15 min):** https://youtu.be/S_b40t9yyvY

---

## The result

| | Before | After |
|---|---|---|
| One export of 1,000,000 rows (`curl`, release build) | 1.32 s | 0.72 s |
| `oha -n 10 -c 10` (10 exports at once) | 1.10 requests/s, 6.75 s average wait | 2.69 requests/s, 2.76 s average wait |
| The file | | identical, byte for byte (`cmp`) |

The query and the routes didn't change. Every other route answers exactly like lesson 23.

## How it works

### 1. Measure a release build

In debug, this export took almost 10 seconds. In release, 1.3. Optimizing debug numbers is optimizing the wrong program, so every number here comes from `cargo run --release`.

### 2. A number to beat: oha

[oha](https://github.com/hatoo/oha) is an HTTP load generator written in Rust. Ten requests, all ten at once (exactly the burst the rate limiter from lesson 17 allows):

```bash
oha -n 10 -c 10 --no-tui -H "authorization: Bearer $ALICE" http://localhost:8080/accounts/1/statement.csv
```

1.1 exports per second; on average each one waited 6.7 seconds. That's the number to beat.

### 3. Where the time goes: a flamegraph

[cargo flamegraph](https://github.com/flamegraph-rs/flamegraph) runs the program under `perf`, the Linux profiler, which stops it thousands of times per second and writes down the stack. Release builds drop the information that maps machine code back to the source, so the release profile keeps it (the code stays just as fast; only the binary gets bigger):

```toml
[profile.release]
debug = true
```

```bash
cargo flamegraph --no-inline -o before.svg --bin wallet-api
```

`--no-inline` skips resolving inlined functions, which otherwise makes writing the graph take minutes. While it runs, two exports from another terminal; then Ctrl+C, and perf writes the SVG.

Each box is a function; its width is how often it was on the stack. The graph has three towers: on the left SQLx reading rows and decoding them, in the middle our CSV line (formatting and allocations), on the right Hyper sending each piece of the body. There's no single hot spot: the cost is spread across every row, a million times. One row means one channel message, one `String` and one body frame.

### 4. One function, in isolation: criterion

The allocations look like an easy target, so we measure them first. A benchmark lives outside the crate, in `benches/`, and `harness = false` lets criterion bring its own `main`:

```toml
[[bench]]
name = "csv"
harness = false
```

The benchmark can't reach a private function in the HTTP layer (`E0603`), and the line format belongs to the transfer anyway, so `CSV_HEADER` and `csv_line` moved to `domain::Transfer`. Next to it, a version that appends into a buffer we pass in, with `writeln!` and `std::fmt::Write`:

```rust
pub fn write_csv(&self, out: &mut String) {
    let _ = writeln!(out, "{},{},{},{},{}", self.id, self.from_account, self.to_account,
        self.amount_cents, self.created_at.to_rfc3339());
}
```

```bash
cargo bench
```

`csv_line`: about 230 ns. `write_csv` into a reused buffer: about 130 ns, almost twice as fast. But do the math: 100 ns times a million rows is a tenth of a second, out of 1.3. The allocation is real, but it's not the main cost. That's what a benchmark is for: it tells you how much a fix can possibly buy before you make it.

### 5. Fewer, bigger chunks

The flamegraph said the cost is per row, so we pay it less often. First the body: instead of one frame per line, one frame per batch of up to 512 lines. `ready_chunks` collects whatever rows are ready, and never waits to fill a batch:

```rust
let lines = rows.ready_chunks(512).map(|batch| {
    let mut out = String::with_capacity(batch.len() * 64);
    for row in batch {
        row?.write_csv(&mut out);
    }
    Ok::<_, RepoError>(out)
});
```

Without the `Ok::<_, RepoError>` the compiler stops with `E0282`: the `?` converts the error into whatever we return, and we never said what we return. One export: 0.96 s, down from 1.32.

Then the channel, one layer down. Each message wakes up the other task, so in `src/infra/postgres/accounts.rs` the task now sends batches of rows with `try_chunks(512)`, and `flat_map` turns them back into single rows on the other side, so the trait, the service and the handler never know:

```rust
let mut rows = sqlx::query_as!(Transfer, "... ORDER BY id", account_id)
    .fetch(&pool)
    .try_chunks(512);
while let Some(batch) = rows.next().await {
    let batch = batch.map_err(|err| RepoError::from(err.1));
    if rows_tx.send(batch).await.is_err() {
        break;
    }
}
// ...
ReceiverStream::new(rows_rx)
    .flat_map(|batch| match batch {
        Ok(rows) => stream::iter(rows.into_iter().map(Ok)).left_stream(),
        Err(err) => stream::once(async { Err(err) }).right_stream(),
    })
    .boxed()
```

A failed `try_chunks` batch gives back the rows it already had in field `.0` and the database error in `.1` (without `.1`, `E0277`: `RepoError` can't be built from a `TryChunksError`). `left_stream` and `right_stream` let the two arms return different stream types. The channel still holds 64 items, so backpressure works the same, just with bigger boxes.

One export: 0.72 s, the same bytes as before. Under load: 2.69 requests per second. And the new flamegraph agrees: the towers for the channel and for sending frames got much thinner.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| warning: profiling without debug info | `cargo flamegraph` on a release build | `debug = true` in `[profile.release]` |
| `E0603` module `accounts` is private | the benchmark imports a function from the HTTP layer | move `csv_line` to the domain, as a method on `Transfer` |
| `E0282` type annotations needed | `?` inside the `ready_chunks` closure, with nothing saying what it returns | `Ok::<_, RepoError>(out)` |
| `E0277` the trait `From<TryChunksError<..>>` is not implemented for `RepoError` | `?` / `RepoError::from` on a `try_chunks` error | keep only the database error: `err.1` |

## Tests

```bash
cargo test
```

18 unit tests and 43 integration tests (61, all green). The new unit test, `write_csv_matches_csv_line`, pins down that the two ways to write a line stay the same line. The statement test from lesson 23 still passes, batches and all.

## Try it

You need [oha](https://github.com/hatoo/oha) and [cargo flamegraph](https://github.com/flamegraph-rs/flamegraph) (which needs `perf` on Linux):

```bash
cargo install oha --locked
cargo install flamegraph --locked
```

Load a million transfers (as in the video), then run a release build. With a token in `$ALICE` (see [lesson 11](../11-authentication) for signing up and logging in):

```bash
docker compose exec db psql -U wallet -c "INSERT INTO transfers (from_account, to_account, amount_cents, created_at) SELECT 1, 2, 100 + n % 5000, now() - n * interval '1 second' FROM generate_series(1, 1000000) n"
cargo run --release
curl -s -o /tmp/after.csv -w "%{time_total}s\n" localhost:8080/accounts/1/statement.csv -H "authorization: Bearer $ALICE"
oha -n 10 -c 10 --no-tui -H "authorization: Bearer $ALICE" http://localhost:8080/accounts/1/statement.csv
cargo bench
```

For a flamegraph, stop the server and run `cargo flamegraph --no-inline -o after.svg --bin wallet-api` instead, make a couple of requests, then Ctrl+C. If perf refuses to start, your system may need `sudo sysctl kernel.perf_event_paranoid=1`. Your numbers will differ from the video's: what matters is before versus after on the same machine.

## Project structure

```
benches/
  csv.rs (new: csv_line vs write_csv)
src/
  domain/   account.rs (+ Transfer::CSV_HEADER, csv_line, write_csv, a unit test)
  infra/    postgres/accounts.rs (statement: try_chunks through the channel, flat_map back to rows)
  http/     accounts.rs (statement: ready_chunks, one body frame per batch)
  app/      unchanged
Cargo.toml  (+ criterion, [[bench]], debug info in release)
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL). The flamegraph needs `perf`, so Linux.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/24-performance
docker compose up -d
sqlx migrate run
cargo test
cargo run --release
```

`docker compose up -d` starts both Postgres and Redis. Postgres must be running and all seven migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` and `redis:8` containers, so Docker must be running.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres and Redis: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The numbers come from one machine and a handful of runs; a real performance check repeats the measurements, watches the variance (criterion reports it for you), and tests on hardware close to production. A batch of 512 is a choice, not a law: measure before you tune it.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/S_b40t9yyvY) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
