# Lesson 10: Race Conditions in a Rust Axum API, `Arc<RwLock>` vs Database Locks

Lesson 9 ended with transfers that lock both accounts with `SELECT ... FOR UPDATE`. This lesson puts that code under load. It starts with an in-memory account repository (`Arc<std::sync::RwLock<...>>`) and a multi-threaded Tokio test that fires 50 transfers of 10.00 at an account with 100.00. All 50 pass and the balance ends at -400.00, even though every read and every write takes a lock: the gap between the check and the write is the race. Holding the write guard across the `.await` doesn't compile, because a `std::sync` guard is not `Send`. `tokio::sync::RwLock` compiles but makes every transfer wait in line, and the final fix is a short, synchronous critical section with the standard lock. Then the same experiment runs against Postgres in an integration test: exactly 10 transfers succeed and 40 are refused. Two experiments break it on purpose: without `FOR UPDATE` the `CHECK` constraint saves the money but clients get `500`, and locking the sender before the receiver causes a real Postgres deadlock. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [serde_json](https://github.com/serde-rs/json) 1.0.154.

![Demo: the crossed transfers test has just failed with "deadlock detected" errors from Postgres. After the fix, cargo test runs the whole suite: 9 unit tests pass, including concurrent_transfers_never_overdraw, and 9 integration tests pass, including concurrent_transfers_against_postgres and crossed_transfers_do_not_deadlock](docs/demo.gif)

**Full video tutorial on YouTube (21 min):** https://youtu.be/P-NiE71cFCI

---

## What it does

The routes are the same as in [lesson 9](../09-money-transfers): users, accounts, deposits and `POST /transfers`. The production code is unchanged. This lesson adds an in-memory account repository for unit tests and three concurrency tests that prove the transfer holds under load.

| Test | Runs against | Load | Expected result |
|---|---|---|---|
| `concurrent_transfers_never_overdraw` | `InMemoryAccountRepository` | 50 transfers of 1000 cents from an account with 10000 | 10 accepted, balance `0` |
| `concurrent_transfers_against_postgres` | the whole app and a real `postgres:18` | 50 `POST /transfers` of 1000 cents from an account with 10000 | 10 × `201`, 40 × `422`, balances `0` and `10000` |
| `crossed_transfers_do_not_deadlock` | the whole app and a real `postgres:18` | 25 transfers Alice → Bob and 25 Bob → Alice at the same time | all 50 `201`, total still `20000` |

## How it works

### Check, then act

A transfer reads the balance, checks it, then writes. If 50 requests read the balance before any of them writes, all 50 see 100.00 and all 50 pass the check. Taking a lock for the read and another lock for the write doesn't help: the check and the write need to be inside the same lock.

### The in-memory fake

`InMemoryAccountRepository` in [`src/repository.rs`](src/repository.rs) (in `mod in_memory`, compiled only for tests) keeps a `Ledger` with the accounts and the transfers behind an `Arc<RwLock<Ledger>>`, so every clone shares the same data. A real database takes time to answer, so the fake waits 5 ms for each transfer, like one round trip:

```rust
async fn round_trip() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}
```

The final `transfer` waits first, with no lock held. Then it takes the write lock once, and checks and moves the money with no `.await` until the guard is dropped at the end of the function:

```rust
async fn transfer(&self, new_transfer: NewTransfer) -> Result<Transfer, RepoError> {
    let NewTransfer { from, to, amount } = new_transfer;
    round_trip().await;
    let mut ledger = self.ledger.write().unwrap();
    let balance = ledger.sender_balance(from, to)?;
    if balance < amount.cents() {
        return Err(RepoError::InsufficientFunds);
    }
    Ok(ledger.move_money(from, to, amount.cents()))
}
```

`sender_balance` and `move_money` work on plain data and know nothing about locks.

### std lock or Tokio lock

- **`std::sync::RwLock` (or `Mutex`)** when there is no `.await` while the guard is alive. It's cheaper, and the compiler keeps you honest: the `AccountRepository` trait promises a future that is `Send` (Axum and `tokio::spawn` both need that), and a `std::sync` guard is not `Send`, so a guard held across an `.await` doesn't compile.
- **`tokio::sync::RwLock`** only when you must hold the lock across an `.await`, like a database connection. Its guard is `Send` and it never gets poisoned, but every task that holds it during a wait makes the others queue behind it. Keep it short anyway.
- **`Mutex` vs `RwLock`**: a mutex lets one task in at a time; a read-write lock lets readers share. Here, `find_account` only reads, so many lookups can run together.

### One lock per process

A lock in memory only protects one process. With two or ten API instances, each one has its own lock, so the lock has to live where the data lives: in Postgres. `PgAccountRepository::transfer`, unchanged from lesson 9, locks both rows inside one transaction, always in the same order:

```rust
let mut tx = self.pool.begin().await?;
let accounts = sqlx::query!(
    "SELECT id, balance_cents FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE",
    from,
    to
)
.fetch_all(&mut *tx)
.await?;
// check both accounts and the balance, debit, credit, INSERT INTO transfers
tx.commit().await?;
```

`FOR UPDATE` makes each transfer wait for the one before it, but only on those two rows. `ORDER BY id` means every transfer locks the lowest id first, so two transfers on the same pair of accounts wait in line instead of waiting for each other.

### Concurrency in the tests

All three tests use `#[tokio::test(flavor = "multi_thread")]`, like the real server, and a `JoinSet` to start 50 tasks at once and collect their results with `join_all`. `concurrent_transfers_never_overdraw` calls the real `transfer` handler, wrapping the fake in `State` and the input in `AppJson`, so validation and errors run like in production.

`spawn_app` in [`tests/api.rs`](tests/api.rs) has two small changes:

```rust
let _ = tracing_subscriber::fmt()
    .with_env_filter("wallet_api=error")
    .with_test_writer()
    .try_init();
...
let pool = PgPoolOptions::new()
    .min_connections(20)
    .max_connections(20)
```

- The pool opens 20 connections up front. Without that, connections open one at a time and the requests barely overlap, so the test would prove nothing.
- The app's error logs are on, so a failing request shows the real database error. `try_init` installs the logger only once; the other tests ignore the error.

## The errors from the video

1. **`left: -40000`, `right: 0`.** The first in-memory `transfer` read the balance under the read lock, released it, checked, waited for the round trip and then took the write lock. All 50 tasks read 10000 cents before any of them wrote.
2. **`future cannot be sent between threads safely`.** Taking the write lock first and keeping it until the money moved held a `std::sync::RwLockWriteGuard<'_, Ledger>` across `round_trip().await`. The guard is not `Send`, so the future returned by `transfer` is not `Send`, and the `+ Send` bound in `AccountRepository` rejects it at compile time.
3. **`violates check constraint "accounts_balance_cents_check"`.** Without `FOR UPDATE`, many transfers read 10000 cents and passed the check. The `CHECK (balance_cents >= 0)` constraint from lesson 9 stopped them, so the money stayed right, but only about half of the 40 were refused with `422`; the rest got `500`.
4. **`deadlock detected`.** Locking the sender first and then the receiver, in two queries: Alice → Bob locked Alice and waited for Bob, while Bob → Alice locked Bob and waited for Alice. Postgres found the cycle and killed one of the transactions, which the API turned into `500`. Going back to one query with `ORDER BY id FOR UPDATE` fixes it.

## Tests

New tests:

| Test | Where | What it proves |
|---|---|---|
| `concurrent_transfers_never_overdraw` | [`src/accounts.rs`](src/accounts.rs) | 50 concurrent transfers against the in-memory fake: exactly 10 accepted and the sender ends at 0, never negative |
| `concurrent_transfers_against_postgres` | [`tests/api.rs`](tests/api.rs) | 50 concurrent `POST /transfers` against Postgres: exactly 10 × `201` and 40 × `422 insufficient_funds`, balances `0` and `10000` |
| `crossed_transfers_do_not_deadlock` | [`tests/api.rs`](tests/api.rs) | 50 transfers in both directions between the same two accounts at once: all `201`, no deadlock, and the total is still `20000` |

The tests from lesson 9 are unchanged. One `cargo test` runs 9 unit tests and 9 integration tests.

## Project structure

```
10-race-conditions/
├── .env                  # DATABASE_URL for the local Postgres (development credentials only)
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── migrations/
│   ├── 20261120171858_create_users.sql      # users table, UNIQUE email
│   └── 20261206224101_create_accounts.sql   # accounts and transfers, CHECK constraints, foreign keys
├── src/
│   ├── accounts.rs       # Account, Transfer, NewTransfer, input DTOs, the 4 account handlers, concurrency unit test
│   ├── config.rs         # Config, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email and Amount newtypes, Amount tests
│   ├── repository.rs     # traits, RepoError, Postgres repositories, in-memory users and accounts (tests only)
│   ├── lib.rs            # ApiError, pub router with both repositories, user handlers, unit tests
│   └── main.rs           # main(): config, telemetry, pool, migrations, both repositories, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), request helpers, 9 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/10-race-conditions
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and both migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. The integration tests start their own `postgres:18` container, so Docker must be running.

Run only the concurrency tests:

```bash
cargo test concurrent                 # the in-memory test and the Postgres test
cargo test --test api transfers       # both Postgres concurrency tests
```

The API itself works as in [lesson 9](../09-money-transfers#running-it): `cargo run` listens on `http://localhost:8080`.

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`. Don't reuse these credentials outside your machine.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. It has no authentication yet, so anyone who can reach the API can move money between any accounts.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/P-NiE71cFCI) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
