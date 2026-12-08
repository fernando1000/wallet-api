# Lesson 9: Money Transfers in a Rust Axum API, Without Losing a Cent

Lesson 8 ended with an API that only knew about users. This lesson starts the payments domain: accounts, balances, deposits and transfers between accounts. Money is stored as whole cents in an `i64`, wrapped in an `Amount` newtype that can only be built through `TryFrom`, because `f64` can't represent amounts like `0.1` exactly. A first, naive transfer loses money on a real request: sending to an account that doesn't exist returns `500`, but the debit is already saved. A SQLx transaction makes the transfer all or nothing, and `SELECT ... FOR UPDATE` locks both accounts and checks the rules before anything moves, so the API answers `404 account_not_found` and `422 insufficient_funds` instead of `500`. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [serde_json](https://github.com/serde-rs/json) 1.0.154.

![Demo: a transfer to account 99 returns 500 but the sender's balance stays at 7500 cents. After the lock-and-check version, the same request returns 404 account_not_found, a transfer of 1000000 cents returns 422 insufficient_funds, a transfer to the same account returns 422 validation_failed, and a transfer of 2500 cents returns 201. The balances end at 5000 and 2500 cents](docs/demo.gif)

**Full video tutorial on YouTube (26 min):** https://youtu.be/_rgANGT5mQI

---

## What it does

The user routes from lesson 8 are unchanged. New routes, in [`src/accounts.rs`](src/accounts.rs):

| Method | Route | Body | Success | Errors |
|---|---|---|---|---|
| `POST` | `/accounts` | `{"user_id": 1}` | `201` with `{"id", "user_id", "balance_cents": 0}` | `404 user_not_found` |
| `GET` | `/accounts/{id}` | | `200` with the account | `404 account_not_found` |
| `POST` | `/accounts/{id}/deposits` | `{"amount_cents": 10000}` | `200` with the new balance | `404 account_not_found`, `422 validation_failed` (amount not greater than zero) |
| `POST` | `/transfers` | `{"from_account": 1, "to_account": 2, "amount_cents": 2500}` | `201` with `{"id", "from_account", "to_account", "amount_cents"}` | `404 account_not_found`, `422 insufficient_funds`, `422 validation_failed` (amount not greater than zero, or both accounts the same) |

Every amount in the API, the code and the database is in cents and ends in `_cents`: `amount_cents: 1050` means 10.50.

## How it works: one transfer, one transaction

### Money is whole cents

[`src/domain.rs`](src/domain.rs) adds an `Amount` newtype, built the same way as `UserName` and `Email` in lesson 4. The field is private, so `TryFrom` is the only way to get one, and it is always greater than zero:

```rust
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Amount(i64);

impl TryFrom<i64> for Amount {
    type Error = String;

    fn try_from(cents: i64) -> Result<Self, Self::Error> {
        if cents <= 0 {
            return Err("must be greater than zero".into());
        }
        Ok(Self(cents))
    }
}
```

For several currencies or fractions of a cent you would use a decimal type such as `rust_decimal`. This API has one currency and no fractions, so an integer is exact and simple.

### Rules in the database too

The migration [`migrations/20261208145740_create_accounts.sql`](migrations/20261208145740_create_accounts.sql) creates `accounts` and `transfers`. `CHECK` constraints are the last line of defense: even with a bug in the code, a balance can't go below zero and a transfer can't be zero or negative.

```sql
balance_cents BIGINT NOT NULL DEFAULT 0 CHECK (balance_cents >= 0)
...
amount_cents BIGINT NOT NULL CHECK (amount_cents > 0)
```

### Lock, check, then move

`PgAccountRepository::transfer` in [`src/repository.rs`](src/repository.rs) runs everything inside one transaction. It locks both rows first, checks the rules, and only then writes:

```rust
let mut tx = self.pool.begin().await?;
let accounts = sqlx::query!(
    "SELECT id, balance_cents FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE",
    from,
    to
)
.fetch_all(&mut *tx)
.await?;
let sender = accounts
    .iter()
    .find(|account| account.id == from)
    .ok_or(RepoError::AccountNotFound(from))?;
if !accounts.iter().any(|account| account.id == to) {
    return Err(RepoError::AccountNotFound(to));
}
if sender.balance_cents < amount.cents() {
    return Err(RepoError::InsufficientFunds);
}
// debit, credit and INSERT INTO transfers, all with .execute(&mut *tx)
tx.commit().await?;
```

- `&mut *tx` reborrows the transaction as the executor, so every query runs on the same connection, inside the same transaction.
- Any early return or `?` drops `tx` without `commit()`, and SQLx rolls it back. Nothing is half written.
- `FOR UPDATE` locks both account rows until the transaction ends, so two transfers on the same account can't both read the old balance.
- `ORDER BY id` takes the locks in a fixed order for every transfer.

### Two repositories in one router

`router` in [`src/lib.rs`](src/lib.rs) is now generic over both traits. Each group of routes gets its own state, and `merge` joins them:

```rust
pub fn router<R: UserRepository, A: AccountRepository>(user_repo: R, account_repo: A) -> Router {
    let account_routes = Router::new()
        .route("/accounts", post(accounts::create_account::<A>))
        .route("/accounts/{id}", get(accounts::get_account::<A>))
        .route("/accounts/{id}/deposits", post(accounts::deposit::<A>))
        .route("/transfers", post(accounts::transfer::<A>))
        .with_state(account_repo);
    Router::new()
        // user routes from lesson 8
        .with_state(user_repo)
        .merge(account_routes)
        // request id and trace layers from lesson 8
}
```

In [`src/main.rs`](src/main.rs) both repositories share one pool: `PgUserRepository::new(pool.clone())` and `PgAccountRepository::new(pool)`. Cloning a `PgPool` only clones a handle to the same connections.

## Error handling

| Situation | Response |
|---|---|
| Account doesn't exist (`GET`, deposit, either side of a transfer) | `404` `account_not_found` |
| Account created for a user that doesn't exist (foreign key violation, mapped with `is_foreign_key_violation`) | `404` `user_not_found` |
| Balance lower than the amount | `422` `insufficient_funds` |
| `amount_cents` zero or negative | `422` `validation_failed`, field `amount_cents` |
| `from_account` equal to `to_account` | `422` `validation_failed`, field `to_account` |
| Any other database error | `500` `internal_error`, logged with `tracing::error!` |

## The errors from the video

1. **`left: 0.30000000000000004`.** A test with `assert_eq!(0.1 + 0.2, 0.3)` fails, because `f64` can't represent those values exactly. That's why every amount is an `i64` in cents.
2. **A transfer that loses money.** The first version debited, credited and inserted the transfer record, each straight on the pool. A transfer to account 99 credited 0 rows, the `INSERT INTO transfers` failed on the foreign key and returned `500`, but the debit was already saved: account 1 went from 10000 to 7500 cents. With a transaction the same request still returns `500`, but the balance doesn't change. With the lock-and-check version it returns `404 account_not_found`.

## Tests

Unit tests for `Amount` ([`src/domain.rs`](src/domain.rs)):

| Test | What it proves |
|---|---|
| `zero_amount_is_rejected` | `0` and `-500` cents are not valid amounts |
| `amount_keeps_exact_cents` | `1050` cents stay exactly `1050` |

New integration tests ([`tests/api.rs`](tests/api.rs)), each against its own `postgres:18` container:

| Test | What it proves |
|---|---|
| `transfer_moves_money` | Alice has 10000 cents and sends 2500 to Bob: `201`, then Alice has 7500 and Bob has 2500 |
| `refused_transfer_changes_nothing` | Alice has 1000 cents and tries to send 5000: `422 insufficient_funds`, and both balances are unchanged |

The 3 handler unit tests, the 3 config unit tests and the 5 integration tests from lesson 8 are unchanged. One `cargo test` runs 8 unit tests and 7 integration tests.

## Project structure

```
09-money-transfers/
├── .env                  # DATABASE_URL for the local Postgres (development credentials only)
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── migrations/
│   ├── 20261120171858_create_users.sql      # users table, UNIQUE email
│   └── 20261208145740_create_accounts.sql   # accounts and transfers, CHECK constraints, foreign keys
├── src/
│   ├── accounts.rs       # Account, Transfer, NewTransfer, input DTOs, the 4 account handlers
│   ├── config.rs         # Config, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email and Amount newtypes, Amount tests
│   ├── repository.rs     # UserRepository, AccountRepository, RepoError, PgUserRepository, PgAccountRepository
│   ├── lib.rs            # ApiError, pub router with both repositories, user handlers, unit tests
│   └── main.rs           # main(): config, telemetry, pool, migrations, both repositories, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), request helpers, 7 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/09-money-transfers
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and both migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, create a user with two accounts, deposit 100.00 and move 25.00:

```bash
curl -i -X POST localhost:8080/users -H 'content-type: application/json' -d '{"name":"Alice","email":"alice@example.com"}'
curl -i -X POST localhost:8080/accounts -H 'content-type: application/json' -d '{"user_id":1}'
curl -i -X POST localhost:8080/accounts -H 'content-type: application/json' -d '{"user_id":1}'
curl -i -X POST localhost:8080/accounts/1/deposits -H 'content-type: application/json' -d '{"amount_cents":10000}'
curl -i -X POST localhost:8080/transfers -H 'content-type: application/json' -d '{"from_account":1,"to_account":2,"amount_cents":2500}'
curl -i localhost:8080/accounts/1
curl -i localhost:8080/accounts/2
```

The requests that are refused, and leave both balances as they were:

```bash
curl -i -X POST localhost:8080/transfers -H 'content-type: application/json' -d '{"from_account":1,"to_account":99,"amount_cents":2500}'
curl -i -X POST localhost:8080/transfers -H 'content-type: application/json' -d '{"from_account":1,"to_account":2,"amount_cents":1000000}'
curl -i -X POST localhost:8080/transfers -H 'content-type: application/json' -d '{"from_account":1,"to_account":1,"amount_cents":2500}'
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`. Don't reuse these credentials outside your machine.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. It has no authentication yet, so anyone who can reach the API can move money between any accounts.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/_rgANGT5mQI) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
