# Lesson 12: Authorization in a Rust Axum API, Roles and Tower Middleware

Lesson 11 ended with an API that knew who you were, but the `/users` routes were still open: with no token at all, anyone could list, update or delete every user. This lesson adds authorization. Each user gets a role, `user` or `admin`, stored in Postgres with a `CHECK` constraint and modeled in Rust as a `Role` enum, so a typo in a role name doesn't compile. The role is signed into the JWT at login. Two Tower middlewares written with `middleware::from_fn_with_state` and `middleware::from_fn` guard the routes: `require_auth` checks the token once and leaves the `AuthUser` in the request extensions, and `require_admin` answers `403` to anyone who isn't an admin. Roles are checked in middleware, ownership is still checked in the handler, so an admin can read any account but can never spend someone else's money. The video hits a real bug in the order of the layers (a `500` instead of a `403`) and ends with a test that turns red when the layers are swapped. Built with Rust (edition 2024), [Axum](https://github.com/tokio-rs/axum) 0.8.9, [Tokio](https://tokio.rs/) 1.54.1, [tower](https://github.com/tower-rs/tower) 0.5.3, [jsonwebtoken](https://github.com/Keats/jsonwebtoken) 12.0.0 (`rust_crypto` backend), [argon2](https://github.com/RustCrypto/password-hashes) 0.6.0, [SQLx](https://github.com/launchbadge/sqlx) 0.9.1, PostgreSQL 18, tracing 0.1.44, tracing-subscriber 0.3.23, tower-http 0.7.1, [dotenvy](https://github.com/allan2/dotenvy) 0.15.7, [Serde](https://serde.rs/) 1.0.229, [thiserror](https://github.com/dtolnay/thiserror) 2.0.21 and [validator](https://github.com/Keats/validator) 0.21.0. The tests also use testcontainers-modules 0.15.0 and [serde_json](https://github.com/serde-rs/json) 1.0.154.

![Demo: with the two route_layer calls swapped on purpose, the test regular_user_cannot_list_users fails with left: 500, right: 403. After putting the layers back in the right order, the same test passes](docs/demo.gif)

**Full video tutorial on YouTube (18 min):** https://youtu.be/52NkFwPX9aE

---

## What it does

| Method | Route | Who | Success | Errors |
|---|---|---|---|---|
| `POST` | `/auth/register` | anyone | `201` with the user (`id`, `name`, `email`), role `user` | `422 validation_failed`, `409 email_taken` |
| `POST` | `/auth/login` | anyone | `200` with `{ "access_token": "...", "token_type": "Bearer" }`, the role is inside the token | `401 invalid_credentials` |
| `GET` | `/users` | admin | `200` with every user (`?name=` filters) | `401 unauthorized`, `403 admin_only` |
| `GET` / `PUT` / `DELETE` | `/users/{id}` | admin | `200` / `200` / `204` | `401`, `403 admin_only`, `404 user_not_found`, `422` |
| `POST` | `/accounts` | any logged-in user | `201`, the account belongs to the user in the token | `401 unauthorized` |
| `GET` | `/accounts/{id}` | owner, or any admin | `200` with the account | `401`, `403 forbidden`, `404 account_not_found` |
| `POST` | `/accounts/{id}/deposits` | owner only, admins included | `200` with the new balance | `401`, `403 forbidden`, `404`, `422` |
| `POST` | `/transfers` | owner of `from_account` only, admins included | `201` with the transfer | `401`, `403 forbidden`, `404`, `422 insufficient_funds` |

`POST /users` is gone: `/auth/register` is now the only way to create a user. `403 forbidden` means "this account isn't yours"; `403 admin_only` means "this route needs the admin role".

## How it works

### The role, in Postgres and in Rust

The migration [`20261213222141_add_user_role.sql`](migrations/20261213222141_add_user_role.sql) adds the column. Every existing user becomes a `user`, and Postgres refuses any other value:

```sql
ALTER TABLE users
    ADD COLUMN role TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('user', 'admin'));
```

In [`src/domain.rs`](src/domain.rs) the role is an enum, mapped to lowercase text by both Serde (for the JWT) and SQLx (for the column):

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Role {
    User,
    Admin,
}
```

A `match` on `Role` has to handle both variants, and `Role::Admn` is a compile error, not a silent string that never matches.

### The role inside the token

`login` reads the role together with the password hash (`find_credentials` in [`src/repository.rs`](src/repository.rs)) and signs it into the token, next to `sub` and `exp`:

```rust
#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    role: Role,
    exp: u64,
}
```

The trade-off: the middleware trusts the role in the token and never asks the database. Promote or demote someone, and the change only shows up when they log in again (at most 15 minutes, the token lifetime). Reading the role from the database on every request is the alternative, at the cost of one query per request.

### `require_auth`: check the token once

The token checking that lived in the `AuthUser` extractor moved into `AuthUser::authenticate`, and a middleware in [`src/auth.rs`](src/auth.rs) calls it once per request and stores the result in the request extensions:

```rust
pub async fn require_auth(
    State(keys): State<JwtKeys>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let user = AuthUser::authenticate(&keys, request.headers())?;
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}
```

The `AuthUser` extractor keeps its name, so the handlers don't change. It now only reads `parts.extensions.get::<AuthUser>()`. If it isn't there, a route forgot the middleware, and that is a bug on the server: `500`, not `401`.

### `require_admin`: admins only

The second middleware takes the `AuthUser` that `require_auth` left behind and checks the role:

```rust
pub async fn require_admin(
    Extension(user): Extension<AuthUser>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if user.role != Role::Admin {
        return Err(ApiError::AdminOnly);
    }
    Ok(next.run(request).await)
}
```

### Three groups of routes, and the order of the layers

The router in [`src/lib.rs`](src/lib.rs) splits the routes into three groups: public (`/auth/*`), logged in (accounts and transfers, behind `require_auth`) and admin (`/users*`, behind both). `route_layer` is used instead of `layer`, so the middleware only runs for routes that exist, and an unknown path is still a `404`, not a `401`.

```rust
let user_routes = Router::new()
    .route("/users", get(list_users::<R>))
    .route(
        "/users/{id}",
        get(get_user::<R>)
            .put(update_user::<R>)
            .delete(delete_user::<R>),
    )
    // the last layer added runs first
    .route_layer(middleware::from_fn(auth::require_admin))
    .route_layer(require_auth);
```

Each `.route_layer` wraps everything above it, like the layers of an onion, so the last one added is the outermost and runs first. Here `require_auth` runs first and `require_admin` finds the user in the extensions. Swap the two lines and `require_admin` runs before anyone has checked the token: its `Extension<AuthUser>` is missing and every request gets a `500`.

### Roles in middleware, ownership in the handler

The middleware knows your role from the token, but only the handler knows who owns account 42. [`src/accounts.rs`](src/accounts.rs) lets an admin read any account:

```rust
let account = match user.role {
    Role::Admin => repo.find_account(id).await?,
    Role::User => Some(owned_account(&repo, &user, id).await?),
};
```

`deposit` and `transfer` still go through `owned_account` for everyone, so being an admin doesn't make someone else's money yours.

### The first admin

There's no endpoint that makes someone an admin. The first one is promoted directly in the database, and gets the new role on the next login:

```bash
docker compose exec db psql -U wallet -c "UPDATE users SET role = 'admin' WHERE email = 'carol@example.com'"
```

## The errors from the video

1. **`HTTP/1.1 500 Internal Server Error` · `Missing request extension: Extension of type wallet_api::auth::AuthUser was not found`.** The first version added the layers in the wrong order, so `require_admin` ran before `require_auth`. Swapping the two `route_layer` calls fixed it.
2. **`6 passed; 4 failed`, all with `left: 401`.** `missing_user_returns_404`, `create_and_get_user`, `duplicate_email_returns_409` and `invalid_email_returns_422` still used `POST /users` and called the user routes without a token. They now sign up through `/auth/register` and read users with an admin token.
3. **`regular_user_cannot_list_users ... FAILED` · `left: 500`, `right: 403`.** On purpose: with the layers swapped again, the test catches the wrong order. Putting them back turns it green.

## Tests

New tests:

| Test | Where | What it proves |
|---|---|---|
| `users_need_a_token` | [`tests/api.rs`](tests/api.rs) | `GET /users` with no `Authorization` header gets `401 unauthorized` |
| `regular_user_cannot_list_users` | [`tests/api.rs`](tests/api.rs) | A regular user gets `403 admin_only`. It checks the status before reading the body, so swapped layers fail with `500` instead of a JSON error |
| `admin_can_list_users` | [`tests/api.rs`](tests/api.rs) | An admin gets `200` and both users |
| `admin_can_read_any_account` | [`tests/api.rs`](tests/api.rs) | An admin reads Alice's balance, 10000 cents |
| `admin_cannot_spend_someone_elses_money` | [`tests/api.rs`](tests/api.rs) | An admin who transfers 5000 cents out of Alice's account gets `403 forbidden`, and Alice still has 10000 |

A new helper, `sign_up_admin`, signs a user up, promotes them with the same `UPDATE` through the pool and logs in again, so the token carries the admin role. `spawn_app` now also returns the `PgPool`. The user tests from earlier lessons create users through `/auth/register` and read them with an admin token. One `cargo test` runs 9 unit tests and 15 integration tests.

## Project structure

```
12-authorization/
├── .env                  # DATABASE_URL and JWT_SECRET for local development only
├── docker-compose.yml    # PostgreSQL 18 with a named volume
├── Cargo.toml
├── Cargo.lock
├── docs/demo.gif
├── migrations/
│   ├── 20261120171858_create_users.sql          # users table, UNIQUE email
│   ├── 20261206224101_create_accounts.sql       # accounts and transfers, CHECK constraints, foreign keys
│   ├── 20261212142355_add_password_hash.sql     # nullable password_hash column
│   └── 20261213222141_add_user_role.sql         # role column, 'user' or 'admin'
├── src/
│   ├── auth.rs           # hashing, register, login, JwtKeys, require_auth, require_admin, AuthUser, token tests
│   ├── accounts.rs       # Account, Transfer, owned_account, admins read any account, the 4 account handlers
│   ├── config.rs         # Config with JWT_SECRET, AppEnv, ConfigError, config tests
│   ├── telemetry.rs      # tracing subscriber: EnvFilter, text or JSON
│   ├── domain.rs         # UserName, Email, Password, Amount and the Role enum
│   ├── repository.rs     # traits, RepoError, Credentials with the role, Postgres and in-memory repositories
│   ├── lib.rs            # ApiError (admin_only), router with public, logged-in and admin route groups, user handlers
│   └── main.rs           # main(): config, telemetry, pool, migrations, JWT keys, server
└── tests/
    └── api.rs            # integration tests: spawn_app(), sign_up(), sign_up_admin(), with_token(), 15 tests
```

## Running it

Requirements: Rust 1.85 or newer (edition 2024), Docker with Compose and the SQLx CLI 0.9.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/12-authorization
docker compose up -d
sqlx migrate run
cargo test
```

Postgres from `docker-compose.yml` must be running and all four migrations must be applied before `cargo build` or `cargo test`, because the SQLx query macros check the SQL against the database while compiling. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The integration tests start their own `postgres:18` container, so Docker must be running.

Start the server in one terminal:

```bash
cargo run
```

Then, in another terminal, sign up Alice and Carol, and log in as Alice:

```bash
curl -i -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Alice","email":"alice@example.com","password":"correct horse battery"}'
curl -i -X POST localhost:8080/auth/register -H 'content-type: application/json' -d '{"name":"Carol","email":"carol@example.com","password":"correct horse battery"}'
TOKEN=$(curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"alice@example.com","password":"correct horse battery"}' | cut -d'"' -f4)
```

The `/users` routes are closed to everyone but admins:

```bash
curl -i localhost:8080/users                                     # 401 unauthorized: no token
curl -i localhost:8080/users -H "authorization: Bearer $TOKEN"   # 403 admin_only: Alice is a regular user
```

Promote Carol, then log in again, because the role lives in the token:

```bash
docker compose exec db psql -U wallet -c "UPDATE users SET role = 'admin' WHERE email = 'carol@example.com'"
CAROL=$(curl -s -X POST localhost:8080/auth/login -H 'content-type: application/json' -d '{"email":"carol@example.com","password":"correct horse battery"}' | cut -d'"' -f4)
curl -i localhost:8080/users -H "authorization: Bearer $CAROL"   # 200 with both users
```

Alice opens an account with 100.00. Carol can read it, but can't move the money:

```bash
curl -i -X POST localhost:8080/accounts -H "authorization: Bearer $TOKEN"
curl -i -X POST localhost:8080/accounts/1/deposits -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{"amount_cents":10000}'
curl -i localhost:8080/accounts/1 -H "authorization: Bearer $CAROL"   # 200: an admin reads any account
curl -i -X POST localhost:8080/accounts -H "authorization: Bearer $CAROL"
curl -i -X POST localhost:8080/transfers -H "authorization: Bearer $CAROL" -H 'content-type: application/json' -d '{"from_account":1,"to_account":2,"amount_cents":5000}'   # 403 forbidden
curl -i localhost:8080/accounts/1 -H "authorization: Bearer $CAROL"   # still 10000
```

The `.env` file holds the local development connection string (`postgres://wallet:wallet@localhost:5432/wallet`), matching `docker-compose.yml`, and a development-only `JWT_SECRET`. Don't reuse either outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop Postgres: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. There are two fixed roles and no fine-grained permissions (no permissions table). A role change only takes effect on the next login, and tokens can't be revoked before they expire. `GET /users` returns every user with no pagination yet: that is the next lesson.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/52NkFwPX9aE) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
