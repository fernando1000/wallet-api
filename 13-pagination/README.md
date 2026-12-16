# Lesson 13: Cursor Pagination in a Rust Axum API, Filters, Sorting and SQLx QueryBuilder

Lesson 12 ended with an API that could move money, but there was no way to read the transfer history. This lesson adds a paginated statement for each account, `GET /accounts/{id}/transfers`, built the way a production backend does it: cursor (keyset) pagination instead of `OFFSET`, an opaque base64 cursor, filters by direction and minimum amount, and newest or oldest first. The SQL is built at runtime with the SQLx `QueryBuilder`, with every value from the request passed through `push_bind`, and a `UNION ALL` of sent and received transfers so each side reads its own index. Along the way the video hits a real lifetime error (`build_query_as` borrows the builder), cuts each page with iterators (`by_ref`, `take` and one extra row), and catches a classic pagination bug with a test that walks every page: transfers created in the same transaction share the same timestamp, and the cursor silently skipped 15 of 25 of them. It ends with `EXPLAIN ANALYZE` on 100,000 transfers and `Cow` to escape `LIKE` wildcards in the user search. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [serde_json](https://github.com/serde-rs/json) 1.0.154.

![Demo: curl asks for Alice's transfer history with limit=2 and gets transfers 6 and 5 plus a next_cursor; the same request with that cursor returns transfers 4 and 3; direction=in returns only the transfers Bob sent her, with next_cursor null; direction=sideways gets a 400 with the API's JSON error, code invalid_query](docs/demo.gif)

**Full video tutorial on YouTube (25 min):** https://youtu.be/fTlMaT9EJPo

---

## What it does

New route:

| Method | Route | Who | Success | Errors |
|---|---|---|---|---|
| `GET` | `/accounts/{id}/transfers` | owner, or any admin | `200` with `{ "items": [...], "next_cursor": "..." }`, `next_cursor` is `null` on the last page | `401`, `403 forbidden`, `404 account_not_found`, `422 validation_failed` (`limit`, `cursor`), `400 invalid_query` |

Query parameters, all optional:

| Parameter | Values | Default |
|---|---|---|
| `limit` | `1` to `100` | `20` |
| `cursor` | the `next_cursor` of the previous page | first page |
| `direction` | `in` (received) or `out` (sent) | both |
| `min_cents` | minimum amount in cents | no minimum |
| `order` | `newest` or `oldest` | `newest` |

Every transfer now has a `created_at` in the JSON. `GET /users?name=` (admin only, from lesson 12) now treats `%` and `_` in the search text as plain characters, not wildcards.

The other routes are the same as in [lesson 12](../12-authorization).

## How it works

### Offset versus cursor

With `OFFSET`, page 2 is "skip 20 rows, take 20". If a new transfer arrives between two requests, every row shifts by one and page 2 repeats a transfer the user already saw. Deep pages also get slow, because the database still reads and sorts every row it skips. A cursor says "continue after the last transfer you saw" instead, so a new transfer can't shift the pages, and the database jumps straight to that point in an index.

### The cursor

[`src/pagination.rs`](src/pagination.rs) holds the cursor: the `created_at` of the last transfer on the page plus its `id`, encoded as URL-safe base64 so the client treats it as an opaque token:

```rust
pub struct Cursor {
    pub created_at: DateTime<Utc>,
    pub id: i64,
}

impl Cursor {
    pub fn encode(&self) -> String {
        let text = format!("{}:{}", self.created_at.timestamp_micros(), self.id);
        URL_SAFE_NO_PAD.encode(text)
    }
}
```

`Cursor::decode` returns an `Option`, and every step that can fail (base64, UTF-8, the `:` split, both numbers) is a `?`. The handler turns `None` into `422` with the field `cursor`.

### A query built at runtime

The filters only enter the SQL when they come in the request, so [`src/repository.rs`](src/repository.rs) builds the query with `QueryBuilder`. Table and column names come from the code (`match` on `Direction` and `Order`); every value from the request goes through `push_bind`, so nothing the user typed is concatenated into the SQL:

```rust
fn history_query(query: &HistoryQuery) -> QueryBuilder<Postgres> {
    let sides: &[&str] = match query.direction {
        None => &["from_account", "to_account"],
        Some(Direction::Out) => &["from_account"],
        Some(Direction::In) => &["to_account"],
    };
    let (operator, order_by) = match query.order {
        Order::Newest => (" < ", " ORDER BY created_at DESC, id DESC"),
        Order::Oldest => (" > ", " ORDER BY created_at ASC, id ASC"),
    };
    let mut builder = QueryBuilder::new("SELECT * FROM (");
    for (i, side) in sides.iter().enumerate() {
        if i > 0 {
            builder.push(" UNION ALL ");
        }
        builder.push("(SELECT id, from_account, to_account, amount_cents, created_at");
        builder.push(" FROM transfers WHERE ").push(*side);
        builder.push(" = ").push_bind(query.account_id);
        if let Some(min_cents) = query.min_cents {
            builder.push(" AND amount_cents >= ").push_bind(min_cents);
        }
        if let Some(cursor) = &query.cursor {
            builder.push(" AND (created_at, id)").push(operator);
            builder.push("(").push_bind(cursor.created_at);
            builder.push(", ").push_bind(cursor.id).push(")");
        }
        builder.push(order_by);
        builder.push(" LIMIT ").push_bind(query.limit + 1).push(")");
    }
    builder.push(") AS history").push(order_by);
    builder.push(" LIMIT ").push_bind(query.limit + 1);
    builder
}
```

Why a `UNION ALL` and not `WHERE from_account = $1 OR to_account = $1`: each side of the union reads its own index and stops after `limit + 1` rows, and the outer query only merges those few rows.

The function returns the `QueryBuilder`, not a ready query. `build_query_as` takes `&mut self` and the query it returns borrows the builder, so returning that query from the function that owns the builder is error `E0515` (see the errors below). The caller keeps the builder alive instead:

```rust
async fn history(&self, query: HistoryQuery) -> Result<Vec<Transfer>, RepoError> {
    let mut builder = history_query(&query);
    let rows = builder
        .build_query_as::<Transfer>()
        .fetch_all(&self.pool)
        .await?;
    Ok(rows)
}
```

`Transfer` derives `sqlx::FromRow` for this, since a query built at runtime can't use the compile-time checked `query_as!` macro.

### One extra row tells you if there's a next page

The repository asks for `limit + 1` rows. [`into_page`](src/pagination.rs) cuts the page with iterators: `by_ref()` lets `take` borrow the iterator instead of consuming it, so `next()` can still look at the row after the page:

```rust
pub fn into_page<T>(rows: Vec<T>, limit: usize, cursor_of: impl Fn(&T) -> Cursor) -> Page<T> {
    let mut rows = rows.into_iter();
    let items: Vec<T> = rows.by_ref().take(limit).collect();
    let has_more = rows.next().is_some();
    let next_cursor = if has_more {
        items.last().map(|item| cursor_of(item).encode())
    } else {
        None
    };
    Page { items, next_cursor }
}
```

No `COUNT(*)`, and no second query. The in-memory repository used by the unit tests implements the same history with a chain of `filter` calls on an iterator.

### The handler, and query errors in the API's format

[`src/accounts.rs`](src/accounts.rs) checks `limit` and `cursor`, then reuses the read rule from lesson 12 (`readable_account`: the owner, or any admin) before reading the history. In [`src/lib.rs`](src/lib.rs), an `AppQuery` extractor works like `AppPath` and `AppJson`: a bad query string such as `?direction=sideways` becomes `400 invalid_query` in the same JSON error body as every other error, instead of Axum's plain-text rejection.

```rust
#[derive(FromRequestParts)]
#[from_request(via(Query), rejection(ApiError))]
struct AppQuery<T>(T);
```

### The tie bug, and a unique sort key

The first version sorted and cut by `created_at` only. The test `history_pages_never_skip_or_repeat` inserts 25 transfers in a single `INSERT`, and Postgres gives all of them the same `now()`. After page 1, "older than the last `created_at`" matched nothing, so the walk ended after 10 transfers. The fix is a sort key that is unique: `id` breaks the tie, in the `ORDER BY`, in the cursor and in a row comparison:

```sql
WHERE from_account = $1 AND (created_at, id) < ($2, $3)
ORDER BY created_at DESC, id DESC
```

### Fast with a hundred thousand transfers

The migration [`20261215233321_transfer_history_indexes.sql`](migrations/20261215233321_transfer_history_indexes.sql) adds one index per side of the union, in the same order as the query:

```sql
CREATE INDEX transfers_sent ON transfers (from_account, created_at DESC, id DESC);
CREATE INDEX transfers_received ON transfers (to_account, created_at DESC, id DESC);
```

The [`bench/`](bench) folder holds the three scripts from the video: [`seed.sql`](bench/seed.sql) inserts 100,000 fake transfers between accounts 1 and 2, [`offset.sql`](bench/offset.sql) asks for page 4,500 with `OFFSET`, and [`cursor.sql`](bench/cursor.sql) asks for the same page with the cursor, using the repository's query. Measured in the video with `EXPLAIN ANALYZE`:

| Page 4,500 | Plan | Execution time |
|---|---|---|
| `OFFSET 89980 LIMIT 20` | Seq Scan over 100,006 rows, then a sort of 90,000 rows on disk (`external merge`) | 30.319 ms |
| Cursor | Two Index Scans (`transfers_sent` and `transfers_received`), 22 rows read | 0.061 ms |

The `OFFSET` time grows with the page number; the cursor's doesn't.

### `Cow`: copy the search text only when it has to

`GET /users?name=_` returned every user, because `_` and `%` are wildcards in `ILIKE`. `escape_like` in [`src/repository.rs`](src/repository.rs) escapes them. Most searches have nothing to escape, so it returns the input borrowed, and only allocates a new `String` when it really changes something:

```rust
fn escape_like(input: &str) -> Cow<'_, str> {
    if !input.contains(['%', '_', '\\']) {
        return Cow::Borrowed(input);
    }
    let mut escaped = String::with_capacity(input.len() + 4);
    for c in input.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    Cow::Owned(escaped)
}
```

The `'_` is the lifetime of `input`: a `Cow::Borrowed` can't outlive the text it points to.

## The errors from the video

1. **`error[E0515]: cannot return value referencing local variable builder`.** The first `history_query` returned `builder.build_query_as()`, a query that borrows the builder created inside the function. Returning the `QueryBuilder` itself, which owns its values, and calling `build_query_as` in the caller fixed it.
2. **`history_pages_never_skip_or_repeat ... FAILED` · `left: 10`, `right: 25`.** The cursor used only `created_at`, and the 25 transfers inserted in one statement share the same timestamp, so the second page came back empty. Adding `id` to the cursor and to the sort made the test pass.

## Tests

New tests:

| Test | Where | What it proves |
|---|---|---|
| `history_pages_never_skip_or_repeat` | [`tests/api.rs`](tests/api.rs) | 25 transfers with the same timestamp, walked 10 at a time by following `next_cursor`: exactly 25 ids, all different |
| `history_filters_by_direction` | [`tests/api.rs`](tests/api.rs) | `direction=in` returns only the transfer Bob sent to Alice |
| `history_rejects_a_bad_limit` | [`tests/api.rs`](tests/api.rs) | `limit=0` gets `422 validation_failed` with the field `limit` |
| `history_of_someone_elses_account_is_forbidden` | [`tests/api.rs`](tests/api.rs) | Bob reading Alice's history gets `403 forbidden` |
| `plain_search_is_borrowed` | [`src/repository.rs`](src/repository.rs) | `escape_like("alice")` returns `Cow::Borrowed`, no allocation |
| `wildcards_are_escaped` | [`src/repository.rs`](src/repository.rs) | `escape_like("50%_")` returns `50\%\_` |

One `cargo test` runs 11 unit tests and 19 integration tests.

## Project structure

```
13-pagination/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── bench/
│   ├── seed.sql          # 100,000 fake transfers between accounts 1 and 2
│   ├── offset.sql        # EXPLAIN ANALYZE of page 4,500 with OFFSET
│   └── cursor.sql        # EXPLAIN ANALYZE of the same page with the cursor
├── migrations/
│   ├── 20261120171858_create_users.sql               # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql            # accounts and transfers, CHECK constraints, foreign keys
│   ├── 20261212142355_add_password_hash.sql          # nullable password_hash column
│   ├── 20261213170000_add_user_role.sql              # role column, 'user' or 'admin'
│   └── 20261215233321_transfer_history_indexes.sql   # one index per side of the history
├── src/
│   ├── pagination.rs     # Cursor (base64), Direction, Order, HistoryQuery, Page, into_page
│   ├── accounts.rs       # Account, Transfer with created_at, readable_account, the history handler
│   ├── repository.rs     # traits, history_query with QueryBuilder, escape_like with Cow, Postgres and in-memory repositories
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── config.rs         # Config with JWT_SECRET, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password, Amount and the Role enum
│   ├── lib.rs            # ApiError (invalid_query), AppQuery, router, user handlers
│   └── main.rs           # main(): config, telemetry, pool, migrations, JWT keys, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), sign_up(), with_token(), 19 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/13-pagination
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all five migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up Alice, Bob and Carol, make Carol an admin, and log in:

```bash
reg() { curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d "{\"name\":\"$1\",\"email\":\"$2@example.com\",\"password\":\"correct horse battery\"}" >/dev/null; }
login() { curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d "{\"email\":\"$1@example.com\",\"password\":\"correct horse battery\"}" | cut -d'"' -f4; }
reg Alice alice; reg Bob bob; reg Carol carol
docker compose exec -T db psql -U wallet -qc "UPDATE users SET role = 'admin' WHERE email = 'carol@example.com'"
ALICE=$(login alice); BOB=$(login bob); CAROL=$(login carol)
```

Alice and Bob open accounts 1 and 2, Alice deposits 100.00, and they make six transfers, one second apart:

```bash
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $BOB" -d '{}'
curl -s -X POST localhost:8080/accounts/1/deposits -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{"amount_cents":10000}'
t() { curl -s -X POST localhost:8080/transfers -H 'content-type: application/json' -H "authorization: Bearer $1" -d "{\"from_account\":$2,\"to_account\":$3,\"amount_cents\":$4}" >/dev/null; sleep 1; }
t $ALICE 1 2 2500; t $ALICE 1 2 1200; t $BOB 2 1 500; t $ALICE 1 2 800; t $BOB 2 1 300; t $ALICE 1 2 1500
```

Page through Alice's history, two transfers at a time (paste the `next_cursor` from the first answer into the second request):

```bash
curl -s "localhost:8080/accounts/1/transfers?limit=2" -H "authorization: Bearer $ALICE"; echo                    # transfers 6 and 5, and a next_cursor
curl -s "localhost:8080/accounts/1/transfers?limit=2&cursor=<next_cursor>" -H "authorization: Bearer $ALICE"; echo   # transfers 4 and 3
curl -s "localhost:8080/accounts/1/transfers?direction=in" -H "authorization: Bearer $ALICE"; echo                # only what Bob sent: 5 and 3
curl -s "localhost:8080/accounts/1/transfers?order=oldest&min_cents=1000" -H "authorization: Bearer $ALICE"; echo # 1, 2 and 6, oldest first
curl -i "localhost:8080/accounts/1/transfers?direction=sideways" -H "authorization: Bearer $ALICE"                # 400 invalid_query
```

The user search no longer treats `_` as a wildcard:

```bash
curl -s "localhost:8080/users?name=_" -H "authorization: Bearer $CAROL"; echo   # []
```

To repeat the `EXPLAIN ANALYZE` from the video (after the six transfers above, so accounts 1 and 2 exist):

```bash
docker compose exec -T db psql -U wallet < bench/seed.sql
docker compose exec -T db psql -U wallet < bench/offset.sql
docker compose exec -T db psql -U wallet < bench/cursor.sql
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Only the transfer history is paginated: `GET /users` still returns every user, and the same cursor pattern applies there. A cursor can't jump to page 37 or tell how many pages there are; that is the trade-off for pages that stay stable and fast. There is no filter by date range yet.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/fTlMaT9EJPo) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
