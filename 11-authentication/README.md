# Lesson 11: Authentication in a Rust Axum API, Argon2id Passwords and JWT

Lesson 10 ended with transfers that hold up under load, but every route was open: anyone could move money out of any account. This lesson adds users who sign up and log in. Passwords live in a `Password` newtype whose `Debug` prints `***`. They are hashed with Argon2id inside `tokio::task::spawn_blocking`, so a slow hash never blocks the async runtime, and Postgres stores only the PHC string. Login returns a JWT signed with HS256 that expires after 15 minutes. A custom `AuthUser` extractor built on `FromRequestParts` guards every account route, with `401` for a missing or bad token and `403` for an account that belongs to someone else. The tests caught two real bugs: a user spending someone else's money with a perfectly valid token, and a token that had expired 10 seconds earlier still getting in because of the default 60-second leeway. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [serde_json](https://github.com/serde-rs/json) 1.0.154.

![Demo: the test cannot_spend_someone_elses_money fails with left: 201, right: 403, because Bob could move money out of Alice's account with his own valid token. After the ownership check, cargo test runs the whole suite: 11 unit tests and 10 integration tests pass, including cannot_spend_someone_elses_money](docs/demo.gif)

**Full video tutorial on YouTube (29 min):** https://youtu.be/UKC7gNROOzE

---

## What it does

| Method | Route | Auth | Success | Errors |
|---|---|---|---|---|
| `POST` | `/auth/register` | none | `201` with the user (`id`, `name`, `email`) | `422 validation_failed` (password under 8 characters, invalid email or name), `409 email_taken` |
| `POST` | `/auth/login` | none | `200` with `{ "access_token": "...", "token_type": "Bearer" }` | `401 invalid_credentials` (same answer for an unknown email and a wrong password) |
| `POST` | `/accounts` | Bearer token | `201`, the account belongs to the user in the token | `401 unauthorized` |
| `GET` | `/accounts/{id}` | Bearer token, owner only | `200` with the account | `401 unauthorized`, `403 forbidden`, `404 account_not_found` |
| `POST` | `/accounts/{id}/deposits` | Bearer token, owner only | `200` with the new balance | `401`, `403`, `404`, `422` |
| `POST` | `/transfers` | Bearer token, owner of `from_account` | `201` with the transfer | `401`, `403`, `404`, `422 insufficient_funds` |

`POST /accounts` no longer takes a `user_id` in the body: the owner comes from the token. The `/users` routes from earlier lessons are unchanged and still open. Locking them down comes in the next lesson.

## How it works

### Storing passwords

A password is never stored, only a hash of it. Argon2id is slow and memory-hard on purpose, and each hash gets its own random salt, so two users with the same password get different hashes. The migration [`20261212162408_add_password_hash.sql`](migrations/20261212162408_add_password_hash.sql) adds a nullable column, because users created by the old `POST /users` have no password and can't log in:

```sql
ALTER TABLE users ADD COLUMN password_hash TEXT;
```

What Postgres stores is a PHC string: algorithm, version, parameters, salt and hash in one value.

```
$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>
```

### A password that never leaks

`Password` in [`src/domain.rs`](src/domain.rs) follows the newtype pattern from lesson 4: `TryFrom<String>` is the only way to build one (at least 8 characters), and `Debug` is written by hand, so a password printed by `{:?}` or by a `tracing` field shows up as `Password(***)`.

```rust
impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}
```

### Hashing without blocking Tokio

An Argon2 hash takes real CPU time. Run on a Tokio worker thread, it would stall every other request on that thread. [`src/auth.rs`](src/auth.rs) moves it to Tokio's blocking thread pool:

```rust
pub async fn hash_password(password: Password) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_str().as_bytes())
            .map(|hash| hash.to_string())
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}
```

`spawn_blocking` needs a `'static` closure, because the task can outlive the function that started it. Without `move` the closure only borrows `password`, and the compiler rejects it. `verify_password` works the same way.

### Login and the JWT

`login` looks up the hash by email, checks the password and issues a token with two claims: `sub` (the user id) and `exp` (now + 15 minutes), signed with HS256 and the `JWT_SECRET` from the config. A JWT is signed, not encrypted: anyone can read the claims, nobody can change them without the secret.

An unknown email and a wrong password get the same `401 invalid_credentials`, so the API doesn't tell which emails exist. An unknown email is also checked against a fixed dummy hash, created once in a `LazyLock`, so both cases take about the same time:

```rust
let Some(credentials) = repo.find_credentials(&email).await? else {
    verify_password(password, DUMMY_HASH.clone()).await?;
    return Err(ApiError::InvalidCredentials);
};
if !verify_password(password, credentials.password_hash).await? {
    return Err(ApiError::InvalidCredentials);
}
```

`Config` in [`src/config.rs`](src/config.rs) requires `JWT_SECRET` and refuses to start in production with one shorter than 32 bytes. The keys are built once in `main` and reach the handlers through `.layer(Extension(keys))` in the router.

### The `AuthUser` extractor

Any handler that takes an `AuthUser` argument requires a valid token. The extractor reads `Authorization: Bearer ...`, checks the signature and the expiry, and turns any failure into `401 unauthorized`:

```rust
impl<S: Send + Sync> FromRequestParts<S> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let keys = parts
            .extensions
            .get::<JwtKeys>()
            .ok_or_else(|| internal("JwtKeys extension is missing"))?;
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?;
        let claims = decode::<Claims>(token, &keys.decoding, &validation())
            .map_err(|_| ApiError::Unauthorized)?
            .claims;
        let id = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
        Ok(AuthUser { id })
    }
}
```

It uses `FromRequestParts`, not `FromRequest`, because it only needs the headers, so it can sit before `State` and `AppJson` in any handler.

### 401 vs 403: is it yours?

A valid token only says who you are. One helper in [`src/accounts.rs`](src/accounts.rs) checks that the account is yours, and `get_account`, `deposit` and `transfer` all go through it:

```rust
async fn owned_account<R: AccountRepository>(
    repo: &R,
    user: &AuthUser,
    id: i64,
) -> Result<Account, ApiError> {
    let account = repo.find_account(id).await?;
    let account = account.ok_or(ApiError::AccountNotFound(id))?;
    if account.user_id != user.id {
        return Err(ApiError::Forbidden);
    }
    Ok(account)
}
```

`401 Unauthorized` means "I don't know who you are". `403 Forbidden` means "I know who you are, and this isn't yours".

## The errors from the video

1. **`error[E0373]: closure may outlive the current function, but it borrows password`.** The first `hash_password` passed a closure without `move` to `spawn_blocking`, which needs `'static`. Adding `move` gives the closure ownership of the password.
2. **`left: 201`, `right: 403`.** With every account route behind `AuthUser`, Bob could still transfer money out of Alice's account using his own valid token, because nothing checked who owned `from_account`. `owned_account` fixes it.
3. **`token_expired_seconds_ago_is_rejected ... FAILED`.** A token that expired 10 seconds ago was accepted, because `jsonwebtoken` allows 60 seconds of clock skew by default. `validation()` sets the leeway to 5 seconds.

## Tests

New tests:

| Test | Where | What it proves |
|---|---|---|
| `cannot_spend_someone_elses_money` | [`tests/api.rs`](tests/api.rs) | Bob, logged in, tries to transfer 5000 cents out of Alice's account: `403`, and Alice still has 10000 |
| `token_expired_seconds_ago_is_rejected` | [`src/auth.rs`](src/auth.rs) | A token whose `exp` was 10 seconds ago is rejected by the extractor |
| `tampered_token_is_rejected` | [`src/auth.rs`](src/auth.rs) | Changing one character of the payload breaks the signature, and the extractor rejects it |

The integration tests from earlier lessons now log in first. Two new helpers in [`tests/api.rs`](tests/api.rs) do it: `sign_up` registers a user, logs in and returns the token, and `with_token` adds the `Authorization` header to a request. `open_account` and `balance` take the token. One `cargo test` runs 11 unit tests and 10 integration tests.

## Project structure

```
11-authentication/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── migrations/
│   ├── 20261120171858_create_users.sql          # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql       # accounts and transfers, CHECK constraints, foreign keys
│   └── 20261212162408_add_password_hash.sql     # nullable password_hash column
├── src/
│   ├── auth.rs           # hashing in spawn_blocking, register, login, JwtKeys, AuthUser extractor, token tests
│   ├── accounts.rs       # Account, Transfer, input DTOs, owned_account, the 4 account handlers, concurrency unit test
│   ├── config.rs         # Config with JWT_SECRET, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password and Amount newtypes, Amount tests
│   ├── repository.rs     # traits, RepoError, register and find_credentials, Postgres and in-memory repositories
│   ├── lib.rs            # ApiError (401 / 403 variants), pub router with the auth routes and the keys, user handlers
│   └── main.rs           # main(): config, telemetry, pool, migrations, JWT keys, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), sign_up(), with_token(), 10 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/11-authentication
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all three migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. If you ran lesson 10 before, its Postgres volume already has the first two migrations, and `sqlx migrate run` only adds the new one. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up, log in and keep the token:

```bash
curl -i -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Alice","email":"alice@example.com","password":"correct horse battery"}'
TOKEN=$(curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"alice@example.com","password":"correct horse battery"}' | sed -E 's/.*"access_token":"([^"]+)".*/\1/')
```

Open two accounts, deposit 100.00 and move 25.00:

```bash
curl -i -X POST localhost:8080/accounts -H "authorization: Bearer $TOKEN"
curl -i -X POST localhost:8080/accounts -H "authorization: Bearer $TOKEN"
curl -i -X POST localhost:8080/accounts/1/deposits -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{"amount_cents":10000}'
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{"from_account":1,"to_account":2,"amount_cents":2500}'
curl -i localhost:8080/accounts/1 -H "authorization: Bearer $TOKEN"
```

The requests that are refused:

```bash
curl -i localhost:8080/accounts/1                                    # 401 unauthorized: no token
curl -i -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"alice@example.com","password":"wrong password"}'   # 401 invalid_credentials
curl -i -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Carol","email":"carol@example.com","password":"short"}'   # 422: under 8 characters
```

To see a `403`, register and log in as a second user, then call `GET /accounts/1` with that user's token.

To see the PHC string that Postgres stores:

```bash
docker compose exec db psql -U wallet -d wallet -c "SELECT id, email, password_hash FROM users"
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Tokens can't be revoked before they expire and there is no refresh token. There are no roles yet, and the `/users` routes are still open: that is the next lesson.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/UKC7gNROOzE) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
