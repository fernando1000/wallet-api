# Lesson 14: Idempotency Keys in a Rust Axum API, Safe Retries for Payments

A customer taps pay, the network drops after the server has already committed, and the app tries again. Until lesson 13, that retry charged twice: `POST /transfers` had no way to know it had seen the same request before. This lesson makes transfers safe to retry the way payment APIs do it. The client sends a UUID in the `Idempotency-Key` header, one key per payment and not per attempt, and a retry gets back the transfer that was already made, with the same `201` and an `Idempotent-Replayed: true` header. The key is its own type, read by a custom `FromRequestParts` extractor, and the repository answers with an enum, `TransferOutcome`, that the handler matches without a catch-all arm. Along the way the compiler catches a forgotten case (`E0004`), and a test that fires ten identical retries at once exposes a check-then-act race, fixed by claiming the key inside the transaction with `INSERT ... ON CONFLICT DO NOTHING`. No new crate in the API. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, [chrono](https://github.com/chronotope/chrono) 0.4.46, [base64](https://github.com/marshallpierce/rust-base64) 0.23.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0, [serde_json](https://github.com/serde-rs/json) 1.0.154 and [uuid](https://github.com/uuid-rs/uuid) 1.29.3.

![Demo: a UUID is generated as the key; the first curl to POST /transfers with that Idempotency-Key gets 201 Created with transfer 3; the same curl again gets 201 Created with idempotent-replayed: true and the same transfer 3; the balance shows Alice was charged once; the same key with a different amount gets 422 idempotency_key_reused; a request without the header gets 422 validation_failed for the field Idempotency-Key](docs/demo.gif)

**Full video tutorial on YouTube (19 min):** https://youtu.be/xcq5WtDP1xk

---

## What it does

Changed route:

| Method | Route | Header | Success | Errors |
|---|---|---|---|---|
| `POST` | `/transfers` | `Idempotency-Key` (required, 1 to 255 visible ASCII characters) | `201` with the transfer; a retry with the same key and the same request gets `201` again, the same transfer and `Idempotent-Replayed: true` | `422 validation_failed` with the field `Idempotency-Key` (missing or invalid), `422 idempotency_key_reused` (same key, different transfer), and the errors from lesson 9 to 12 (`401`, `403`, `404 account_not_found`, `422 insufficient_funds`) |

What the server does with a key:

| Request | Answer | Money moved |
|---|---|---|
| New key | `201 Created` | once |
| Same key, same `from_account`, `to_account` and `amount_cents` | `201 Created` + `Idempotent-Replayed: true`, the original transfer | no |
| Same key, different transfer | `422 idempotency_key_reused` | no |
| Same key after a refused transfer (for example `insufficient_funds`) | processed again as new | only if it succeeds |
| Same key, different user | a different key: keys belong to a user | yes |

The other routes are the same as in [lesson 13](../13-pagination).

## How it works

### One key per payment, not per attempt

A timeout after the commit leaves the client without an answer: it can't tell whether the server charged or not. Retrying is the right move, but it is only safe if the server can recognize the retry. So the client generates a key when the user decides to pay, sends it with every attempt of that payment, and only creates a new key for a new payment.

### The key as a type

[`src/idempotency.rs`](src/idempotency.rs) holds a newtype with a private field, so an `IdempotencyKey` that exists has already been checked. `TryFrom` is its only constructor:

```rust
pub(crate) struct IdempotencyKey(String);

impl TryFrom<&str> for IdempotencyKey {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let visible = value.bytes().all(|byte| byte.is_ascii_graphic());
        if value.is_empty() || value.len() > 255 || !visible {
            return Err("must be 1 to 255 visible characters".into());
        }
        Ok(Self(value.to_string()))
    }
}
```

The handler reads it with a custom extractor, the same shape as the `AuthUser` from lesson 11. A missing or invalid header becomes `422` in the API's JSON error body, with `Idempotency-Key` as the field:

```rust
impl<S: Send + Sync> FromRequestParts<S> for IdempotencyKey {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(value) = parts.headers.get("idempotency-key") else {
            return Err(invalid_key("is required".into()));
        };
        let value = value.to_str().unwrap_or_default();
        IdempotencyKey::try_from(value).map_err(invalid_key)
    }
}
```

### A table for keys

The migration [`20261216192439_idempotency_keys.sql`](migrations/20261216192439_idempotency_keys.sql) makes `(user_id, key)` the primary key, because two users can generate the same text:

```sql
CREATE TABLE idempotency_keys (
    user_id BIGINT NOT NULL REFERENCES users (id),
    key TEXT NOT NULL,
    transfer_id BIGINT REFERENCES transfers (id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, key)
);
```

`transfer_id` is nullable: the key is claimed first and points to the transfer once it exists, in the same transaction.

### Created, replayed or reused: an enum and an exhaustive `match`

The repository in [`src/repository.rs`](src/repository.rs) doesn't return a `Transfer` anymore, it returns what happened:

```rust
pub enum TransferOutcome {
    Created(Transfer),
    Replayed(Transfer),
    KeyReused,
}
```

A saved key is only a replay if the request is the same, compared field by field (no hash needed):

```rust
fn replay(saved: Transfer, from: i64, to: i64, cents: i64) -> TransferOutcome {
    let same_request =
        saved.from_account == from && saved.to_account == to && saved.amount_cents == cents;
    if same_request {
        TransferOutcome::Replayed(saved)
    } else {
        TransferOutcome::KeyReused
    }
}
```

The handler in [`src/accounts.rs`](src/accounts.rs) decides the response for each case, with no `_` arm, so a new variant can't be forgotten:

```rust
match repo.transfer(new_transfer).await? {
    TransferOutcome::Created(transfer) => {
        tracing::info!(
            transfer_id = transfer.id,
            amount_cents = transfer.amount_cents,
            "transfer completed"
        );
        Ok((StatusCode::CREATED, Json(transfer)).into_response())
    }
    TransferOutcome::Replayed(transfer) => {
        tracing::info!(transfer_id = transfer.id, "transfer replayed");
        let header = [("idempotent-replayed", "true")];
        Ok((StatusCode::CREATED, header, Json(transfer)).into_response())
    }
    TransferOutcome::KeyReused => Err(ApiError::IdempotencyKeyReused),
}
```

A replay answers `201` again because the request asked to create a resource: the same request gets the same response, and the header tells the client it was a retry.

### Claim the key inside the transaction

The fix for the race (see the errors below) is to let Postgres decide who owns the key. The first statement of the transfer's transaction claims it:

```rust
let mut tx = self.pool.begin().await?;
let claimed = sqlx::query!(
    "INSERT INTO idempotency_keys (user_id, key) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    user_id,
    key.as_str()
)
.execute(&mut *tx)
.await?;
if claimed.rows_affected() == 0 {
    let saved = sqlx::query_as!(
        Transfer,
        "SELECT t.id, t.from_account, t.to_account, t.amount_cents, t.created_at
        FROM idempotency_keys k JOIN transfers t ON t.id = k.transfer_id
        WHERE k.user_id = $1 AND k.key = $2",
        user_id,
        key.as_str()
    )
    .fetch_one(&mut *tx)
    .await?;
    return Ok(replay(saved, from, to, amount.cents()));
}
```

While the first transaction holds the uncommitted row, a second `INSERT` with the same primary key waits for it. When the first one commits, the second gets `ON CONFLICT DO NOTHING` (zero rows), reads the saved transfer and returns it as a replay. The rest of the transfer is the one from lessons 9 and 10 (`FOR UPDATE` in id order, debit, credit, insert), and at the end the key points to the new transfer:

```rust
sqlx::query!(
    "UPDATE idempotency_keys SET transfer_id = $3 WHERE user_id = $1 AND key = $2",
    user_id,
    key.as_str(),
    transfer.id
)
.execute(&mut *tx)
.await?;
tx.commit().await?;
Ok(TransferOutcome::Created(transfer))
```

### Failures are not saved

If the transfer is refused (`insufficient_funds`, `account_not_found`), the function returns before `commit`, the transaction rolls back, and the claimed key goes with it. The client can retry with the same key after a deposit.

### The in-memory repository

The repository used by the unit tests keeps a `HashMap<(i64, String), i64>` from `(user_id, key)` to the transfer id, inside the same lock as the ledger from lesson 10, so the lookup, the transfer and the insert of the key happen in one critical section.

## The errors from the video

1. **`error[E0004]: non-exhaustive patterns: TransferOutcome::KeyReused not covered`.** The first version of the enum only had `Created` and `Replayed`. Adding `KeyReused` made `cargo build` point at the `match` in the handler. This is why that `match` has no catch-all arm: the compiler finds every place that has to decide what to do with a new case.
2. **`concurrent_retries_charge_once ... FAILED` · `left: 1`, `right: 10`.** The first version was check-then-act: look for the key, don't find it, transfer, save the key. Ten identical retries at the same moment all passed the check before any of them saved the key: one transfer was created, and the other nine hit the primary key (`duplicate key value violates unique constraint "idempotency_keys_pkey"`) and came back as `500`. Claiming the key with `INSERT ... ON CONFLICT DO NOTHING` as the first statement of the transaction made the test pass: one `201` and nine replays.

## Tests

Every transfer request in the tests now sends a key (`with_key` in [`tests/api.rs`](tests/api.rs), with `Uuid::new_v4()`). New tests:

| Test | What it proves |
|---|---|
| `transfer_needs_an_idempotency_key` | No header: `422` with the field `Idempotency-Key`, and the balance doesn't change |
| `same_key_charges_once` | Same key twice: both `201`, only the second has `idempotent-replayed: true`, same transfer id, money moved once |
| `same_key_with_another_amount_is_rejected` | Same key with 9000 instead of 2500: `422 idempotency_key_reused`, nothing moves |
| `keys_belong_to_a_user` | Alice and Bob use the same key: both transfers happen |
| `refused_transfer_can_be_retried` | `insufficient_funds`, then a deposit, then the same key: `201` |
| `concurrent_retries_charge_once` | 10 identical requests at once on a multi-threaded runtime: 10 × `201`, 9 of them replays, Alice charged once |

One `cargo test` runs 11 unit tests and 25 integration tests.

## Project structure

```
14-idempotency-keys/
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
│   └── 20261216192439_idempotency_keys.sql           # (user_id, key) primary key, transfer_id
├── src/
│   ├── idempotency.rs    # IdempotencyKey newtype and its FromRequestParts extractor
│   ├── accounts.rs       # Account, Transfer, NewTransfer, the transfer handler and its match
│   ├── repository.rs     # TransferOutcome, replay, the key claimed with ON CONFLICT DO NOTHING, Postgres and in-memory repositories
│   ├── pagination.rs     # Cursor, Direction, Order, HistoryQuery, Page, into_page
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser
│   ├── config.rs         # Config with JWT_SECRET, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password, Amount and the Role enum
│   ├── lib.rs            # ApiError (idempotency_key_reused), extractors, router, user handlers
│   └── main.rs           # main(): config, telemetry, pool, migrations, JWT keys, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), sign_up(), with_token(), with_key(), 25 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/14-idempotency-keys
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all six migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up Alice and Bob, log in, open accounts 1 and 2, and deposit 50.00 for Alice:

```bash
reg() { curl -s -X POST localhost:8080/auth/register -H 'content-type: application/json' -d "{\"name\":\"$1\",\"email\":\"$2@example.com\",\"password\":\"correct horse battery\"}" >/dev/null; }
login() { curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d "{\"email\":\"$1@example.com\",\"password\":\"correct horse battery\"}" | cut -d'"' -f4; }
reg Alice alice; reg Bob bob
ALICE=$(login alice); BOB=$(login bob)
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{}'
curl -s -X POST localhost:8080/accounts -H 'content-type: application/json' -H "authorization: Bearer $BOB" -d '{}'
curl -s -X POST localhost:8080/accounts/1/deposits -H 'content-type: application/json' -H "authorization: Bearer $ALICE" -d '{"amount_cents":5000}'
```

Generate one key for one payment, and send the same transfer twice:

```bash
KEY=$(cat /proc/sys/kernel/random/uuid); echo $KEY   # or uuidgen
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "idempotency-key: $KEY" -H "content-type: application/json" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'; echo   # 201 Created
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "idempotency-key: $KEY" -H "content-type: application/json" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'; echo   # 201 Created, idempotent-replayed: true, same id
curl -s localhost:8080/accounts/1 -H "authorization: Bearer $ALICE"; echo                                                                                                                                 # balance_cents 2500: charged once
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "idempotency-key: $KEY" -H "content-type: application/json" -d '{"from_account":1,"to_account":2,"amount_cents":9000}'; echo   # 422 idempotency_key_reused
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "content-type: application/json" -d '{"from_account":1,"to_account":2,"amount_cents":2500}'; echo                                # 422, Idempotency-Key is required
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Only `POST /transfers` takes an idempotency key; the other `POST` routes (deposits, accounts, sign up) follow the same pattern. Keys are kept forever: a real API expires old keys, which needs a background job. Only successful transfers are saved, so an error response is computed again on a retry instead of being replayed.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/xcq5WtDP1xk) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
