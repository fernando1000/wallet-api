# Lesson 29: Zero-Copy Parsing in Rust: Lifetimes in Structs, Cow and Bytes

A bank sends us a statement with 100,000 lines. Do we need to copy every piece of text? This lesson, on top of [lesson 28](../28-futures), adds an endpoint that imports a bank statement into an account. The parser borrows the text instead of copying it, the compiler teaches lifetimes with two real errors, `Cow` copies only the descriptions that must change, and the same file, imported twice, adds the money only once.

![Demo: the statement borrowed as &str instead of copied into Strings, and the second import adding nothing](docs/demo.gif)

**Full video tutorial on YouTube (22 min):** https://youtu.be/QSMN4xL9vnU

---

## The result

| Situation | What happens |
|---|---|
| `POST /accounts/{id}/imports` with a 5.5 MB CSV, before the route had its own limit | `413`, `length limit exceeded`: Axum refuses bodies over 2 MB by default |
| The same request with the route's 64 MB limit | `"imported":100001`, the amount added to the balance, and the bad line (line 6) in `rejected`, exactly as it was in the file |
| The same file again | `"imported":0`, `"duplicates":100001`, and the balance doesn't move |
| A body that isn't UTF-8 | `422`, `validation_failed`, with `body`: `is not UTF-8` |
| The criterion benchmark, 100,000 lines | about 27 ms with Strings, about 15 ms borrowing (`-45%, Performance has improved` on our machine) |

The file has four columns: `date,reference,amount,description`. The other routes didn't change, and they keep Axum's 2 MB default.

## How it works

### 1. Owned or borrowed

A `String` owns its text: making one means asking for memory and copying the bytes into it. A `&str` just points at text that already lives somewhere else. A reference must never outlive the text it points at, and lifetimes are how the compiler checks that. When a copy can't be avoided, `Cow` holds either one: the borrowed text or an owned copy.

### 2. The parser borrows from the file

`src/domain/statement.rs` knows nothing about HTTP or the database:

```rust
pub struct Line<'a> {
    pub date: NaiveDate,
    pub reference: &'a str,
    pub amount_cents: i64,
    pub description: Cow<'a, str>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Rejected<'a> {
    pub line: usize,
    pub text: &'a str,
    pub reason: &'static str,
}

pub fn parse(text: &str) -> Statement<'_> {
```

- The first version used `String` for every text field and `.to_string()` for every copy. The criterion benchmark (`benches/statement.rs`) gave the number to beat.
- Turning the fields into `&str` fails with `E0106` (missing lifetime specifier): a struct that holds a reference needs a name for how long it lives. `Line<'a>` holds text that lives at least as long as `'a`, and `Rejected` and `Statement` get the same parameter.
- `parse` first took `&[u8]` and called `String::from_utf8_lossy`. That fails with `E0515` (cannot return value referencing local variable `text`): with bad bytes it builds a new `String` that belongs to `parse` and dies when it returns, so our lines would point at nothing. Now `parse` takes a `&str` that already exists, and checking the bytes is the caller's job.
- `splitn(4, ',')` cuts at the first three commas only, so the description can have commas of its own. The amount is units, a dot and exactly two digits of cents, parsed to an `i64` with `checked_mul` and `checked_add`: no floats for money.

### 3. Cow: borrow when we can, copy when we must

```rust
fn unquote(field: &str) -> Cow<'_, str> {
    match field
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        Some(inner) if inner.contains("\"\"") => Cow::Owned(inner.replace("\"\"", "\"")),
        Some(inner) => Cow::Borrowed(inner),
        None => Cow::Borrowed(field),
    }
}
```

A description in quotes loses its quotes, and two quotes in a row become one (that's how CSV escapes them). Only then is the text not in the file as it is, so only then do we build a `String`. `Cow` derefs to `str`, so the rest of the code reads it like any other text. The test checks the side we got: `Cow::Borrowed` for `"Coffee, milk"`, `Cow::Owned` for `"The ""good"" shop"`.

### 4. Saving the import

`migrations/20261228180000_bank_imports.sql` adds a `bank_imports` table whose primary key is `(account_id, reference)`, so the same reference can never be imported twice into the same account. The repository gets `import(account_id, lines: &[Line<'_>])`, and the Postgres version sends each column as an array, the text ones as `&[&str]` (still no copies; `as_ref()` gives the `str` inside each `Cow`):

```sql
WITH added AS (
    INSERT INTO bank_imports (account_id, reference, booked_on, amount_cents, description)
    SELECT $1, * FROM UNNEST($2::text[], $3::date[], $4::bigint[], $5::text[])
    ON CONFLICT (account_id, reference) DO NOTHING
    RETURNING amount_cents
)
SELECT count(*) AS "imported!", coalesce(sum(amount_cents), 0)::bigint AS "amount_cents!"
FROM added
```

`UNNEST` turns the arrays back into rows, so the whole file goes in with one statement; `ON CONFLICT DO NOTHING` skips references we already have; `RETURNING` only gives the rows that really went in. The balance grows by exactly that amount in the same transaction. The in-memory repository keeps a `HashSet<(i64, String)>`: it lives longer than any request, so it owns its references. The cache from lesson 18 passes the import through and forgets the cached account, because the balance just changed.

### 5. The endpoint takes Bytes

`src/http/accounts.rs`: the handler takes the body as `Bytes`, the buffer the request arrived in, and `std::str::from_utf8` gives back a `&str` that borrows it (bad bytes are a validation error). Everything the parser returns borrows from that one buffer, and the report, with the rejected lines pointing into the body, is turned into JSON with `into_response()` while the body is still alive. `#[serde(flatten)]` puts `imported`, `amount_cents` and `balance_cents` at the top level, next to `duplicates` and `rejected`.

`src/http/mod.rs` gives only this route a bigger limit:

```rust
.route(
    "/accounts/{id}/imports",
    post(accounts::import::<A>).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
)
```

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `E0106` (missing lifetime specifier) | `reference: &str` in `Line` | `Line<'a>` with `&'a str`, the same `'a` on `Rejected` and `Statement` |
| `E0515` (cannot return value referencing local variable `text`) | `parse(bytes: &[u8])` with `String::from_utf8_lossy` | `parse(text: &str)`; the caller checks the bytes |
| `E0046` (not all trait items implemented) | the cache from lesson 18 also implements the repository | pass `import` through and forget the cached account |
| `413` (length limit exceeded) | the 5.5 MB statement against Axum's 2 MB default | `DefaultBodyLimit::max(64 MB)` on this route only |

## Tests

```bash
cargo test
```

27 unit tests and 45 integration tests (72 in all, green): the lesson 28 suite plus the parser tests (borrowed or owned descriptions, a bad line keeps its number and text) and `tests/imports.rs`, which imports 50,000 lines with escaped quotes (over 2 MB, so it also checks the route's limit), gets the bad line 50,002 back, imports the same file again with 50,000 duplicates, and checks the balance is 5,000,000 cents. Clippy with `-D warnings` stays clean. The new queries are in the `.sqlx` offline cache for the Docker build from lesson 25.

The benchmark:

```bash
cargo bench --bench statement
```

## Try it

From this folder, after the steps in [Running it](#running-it), make a statement with 100,001 lines (one with escaped quotes, line 6 with a bad amount):

```bash
python3 - <<'EOF'
lines = ["date,reference,amount,description"]
for i in range(100000):
    lines.append(f"2026-12-{i % 28 + 1:02},TX-{i},{i % 900 + 1}.{i % 100:02},Payment from customer {i}")
lines.insert(3, '2026-12-03,TX-Q,10.00,"The ""good"" shop, downtown"')
lines.insert(5, "2026-12-04,TX-BAD,ten,Oops")
open("statement.csv", "w").write("\n".join(lines) + "\n")
EOF
cargo run --bin wallet-api
```

Log in as in lesson 11, open an account, and send the file twice, with the token in `$TOKEN` and the account id instead of `1`:

```bash
curl -s localhost:8080/accounts/1/imports -H "authorization: Bearer $TOKEN" --data-binary @statement.csv
```

## Project structure

```
src/domain/statement.rs          (new: Line<'a>, Rejected<'a>, Statement<'a>, parse, Cow descriptions)
src/domain/mod.rs                (+ pub mod statement)
migrations/20261228180000_bank_imports.sql  (new: bank_imports, primary key (account_id, reference))
src/app/repository.rs            (+ import and Imported)
src/app/accounts.rs              (import checks the account is yours)
src/infra/postgres/accounts.rs   (UNNEST + ON CONFLICT DO NOTHING, balance in the same transaction)
src/infra/memory.rs              (a HashSet of (account, reference))
src/infra/cache.rs               (import passes through and forgets the cached account)
src/http/accounts.rs             (the handler takes Bytes, ImportReport borrows from the body)
src/http/mod.rs                  (the route with its own 64 MB limit)
benches/statement.rs             (new: criterion, 100,000 lines)
tests/imports.rs                 (new: importing twice adds the money once)
Cargo.toml                       (+ the statement bench)
.sqlx/                           (the two new queries)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains; async closures since 1.85), Docker with Compose and the SQLx CLI 0.9. No `protoc` install needed. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/29-zerocopy
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run --bin wallet-api
```

The crate has more than one binary since lesson 26, so `cargo run` needs `--bin wallet-api`.

Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The parser handles the four columns of this statement, with quotes only around the description; for any other CSV, use a real parser like the [csv](https://github.com/BurntSushi/rust-csv) crate. The whole file is held in memory while it's parsed and imported, which is why the route has a 64 MB limit; a much bigger file would need streaming.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/QSMN4xL9vnU) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
