# Lesson 31: Zero-Downtime Deploys in Rust: Draining, Secrets and Expand-and-Contract Migrations

We restart one copy of our API with a load test running, and 180 requests fail. This lesson, on top of [lesson 30](../30-resilience), ships a new version while the API serves traffic, and not one request fails: two replicas behind a proxy that checks `/ready`, a shutdown that drains traffic first, a JWT secret read from a file that stays out of the logs, migrations as their own step, and a column rename done with expand and contract, so the old code never breaks.

![Demo: a load test while api1 restarts, 180 bad gateways, then draining and zero errors](docs/demo.gif)

**Full video tutorial on YouTube (21 min):** https://youtu.be/iO2-Ie8NxRA

---

## The result

| Situation | What happens |
|---|---|
| `oha` for 20 s, 20 at a time, while `api1` restarts, before the drain | 180 `502 Bad Gateway`: Caddy checks once a second, and between two checks it still sends requests to a copy that's gone |
| The same test, with the drain | 0 errors: on SIGTERM `/ready` answers `503`, the copy keeps serving for 5 s, and only then stops |
| The config logged at startup | the whole `Config`, with the secret shown as `[REDACTED]` |
| The migration renames `name` to `full_name` while the old copies are live | a new user signs up: `500`, `column "name" of relation "users" does not exist` |
| A real deploy with expand and contract, `oha` for 2 minutes, `api1` and then `api2` recreated | over 800,000 requests, all `200`, and a `201` for the user who signed up in the middle |
| Contract, in two later deploys, with the load test running again | 0 errors; then `name` is dropped with no new code at all |

## How it works

### 1. A rolling deploy

The copies are replaced one at a time, so one is always serving. First the migration runs, while the old version is still live. Then each copy gets SIGTERM: it tells the proxy it's leaving, finishes what it's doing, and stops. The new copy starts, the proxy sees it's ready, and the next one goes. For a while, old and new code run side by side on the same database: that's the hard part.

### 2. Two replicas behind a proxy

`Caddyfile`: Caddy listens on `8080` and sends each request to `api1` or `api2`, and every second it asks each copy for `/ready`, skipping the one that doesn't answer `200`.

```
:8080 {
    reverse_proxy api1:8080 api2:8080 {
        health_uri /ready
        health_interval 1s
    }
}
```

In `docker-compose.yml`, the API settings live in one block with an anchor, `x-api: &api` (same image, same settings), and `api1: *api` and `api2: *api` are two containers of one build. They don't publish a port anymore: only the proxy does.

### 3. Drain before shutdown

`src/http/health.rs`: `Readiness` gets a Tokio `watch` channel. A watch holds one value, and anyone can read the latest one; ours is a `bool`, "are we draining?".

```rust
pub struct Readiness {
    pool: PgPool,
    cache: Option<Cache>,
    draining: Arc<watch::Sender<bool>>,
}

pub fn drain(&self) {
    self.draining.send_replace(true);
}
```

- The `Sender` sits in an `Arc`, because `Readiness` is cloned for every request. We keep no `Receiver`: `ready` reads the sender with `borrow()`, and `send_replace` works even when nobody is subscribed.
- `/ready` answers `200` only when Postgres is up and we're not draining, and the report now has `"draining": true|false`. `/health` stays `200` while we drain: the process is alive, it just doesn't want new traffic. `/ready` is for the proxy; `/health` is for whoever restarts dead containers.
- In `main`, the graceful shutdown from lesson 15 drains first: `draining.drain()`, the log `draining: /ready answers 503`, then 5 more seconds of serving, so Caddy, which checks every second, has time to notice. Only then does the server stop taking new connections. Docker waits 10 s before it kills a container, so 5 s of drain fits.

### 4. Secrets from a file

`src/config.rs`, with the [secrecy](https://github.com/iqlusioninc/crates/tree/main/secrecy) crate:

```rust
let jwt_secret = match get("JWT_SECRET_FILE") {
    Some(path) => std::fs::read_to_string(&path)
        .map_err(|_| ConfigError::Unreadable {
            name: "JWT_SECRET_FILE",
            path,
        })?
        .trim()
        .to_string(),
    None => get("JWT_SECRET").ok_or(ConfigError::Missing("JWT_SECRET"))?,
};
let jwt_secret = SecretString::from(jwt_secret);
```

- A file that can't be read is a new `ConfigError::Unreadable`, with the path, never the content. Without the file, `JWT_SECRET` still works, for local runs and the tests.
- `SecretString` is a boxed `str` whose `Debug` output hides the value (`[REDACTED]`), and its memory is zeroed when it's dropped. It doesn't hand out its text, not even its length (`E0599`, below): to read it you call `expose_secret()`, a word that shows up in review every place the secret is used. `main` exposes it once, to build the JWT keys, and now logs the whole config at startup.
- In Compose, `JWT_SECRET_FILE: /run/secrets/jwt_secret`, and a `jwt_secret` secret from the local file `./secrets/jwt_secret`; `secrets/` is in `.gitignore`. A new secret signs out everyone who was logged in, so plan that change on its own.

### 5. Migrations as their own step

`src/main.rs`: `main` stops running migrations on every start.

```rust
if std::env::args().nth(1).as_deref() == Some("migrate") {
    sqlx::migrate!()
        .run(&pool)
        .await
        .expect("failed to run migrations");
    tracing::info!("migrations applied");
    return;
}
```

In Compose, `migrate` is one more service with the same image and `command: ["wallet-api", "migrate"]`. It waits for `db: condition: service_healthy` (Postgres gets a `pg_isready` health check, every second, up to 30 tries), and the API copies wait for `migrate: condition: service_completed_successfully`. Two copies starting at once won't race on the same migration, and a bad one stops the deploy before new code runs.

### 6. Expand and contract

Renaming `users.name` to `full_name` in one migration breaks the copies that are still live (`500`; in the video, since it's local, the database is dropped and started again; in production you'd add a migration that renames it back). Instead, three deploys:

1. **Expand** (`20261230180000_users_full_name.sql`): add `full_name` without `NOT NULL` and copy the names. The new code writes both columns and reads `COALESCE(full_name, name) AS "name!: UserName"`, so a row written by an old copy still has a name. The `!` tells sqlx the column is never null (it can't know that `COALESCE` never returns null).
2. **Contract, first move** (`20261231180000_users_full_name_required.sql`): fill the gaps (`UPDATE users SET full_name = name WHERE full_name IS NULL`), `full_name` becomes `NOT NULL`, and `name` drops its `NOT NULL`. The code forgets `name`: every query in `src/infra/postgres/users.rs` uses `full_name AS "name: UserName"`, with no `COALESCE` and no `!`. The live copies still write both columns, and `name` can still take a value.
3. **Contract, second move** (`20270101180000_drop_user_name.sql`): `ALTER TABLE users DROP COLUMN name`, once no copy reads or writes it. No new code at all.

The Rust `User` type never changes: `AS name` keeps the Rust side the same. Each deploy worked with the code that was live before it.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `502 Bad Gateway` (180 of them) | `api1` restarts during the load test, with two copies and no drain | the drain: `/ready` goes `503` first, and the copy keeps serving for 5 s |
| `E0599` (no method named `len` found for struct `SecretBox<S>`) | the production length check after `jwt_secret` became a `SecretString` | `jwt_secret.expose_secret().len()` |
| `500`, `column "name" of relation "users" does not exist` | the rename migration ran while the old copies were live | expand and contract |
| `E0277` (the trait bound `UserName: From<Option<UserName>>` is not satisfied), once per query | the expand queries read `COALESCE(full_name, name)`, which sqlx sees as nullable | `AS "name!: UserName"` |

## Tests

```bash
cargo test
```

29 unit tests and 45 integration tests (74 in all, green). Clippy with `-D warnings` stays clean. The CI workflow runs them as before; the `.sqlx` folder holds the new queries for the offline build.

## Try it

From this folder, with Docker running, create the secret (32 random bytes) and start everything:

```bash
mkdir -p secrets && openssl rand -hex 32 > secrets/jwt_secret
docker compose up -d --build
```

`migrate` runs once and exits with 0, then `api1` and `api2` start, behind Caddy on port 8080. The startup log shows the whole config, with the secret as `[REDACTED]`:

```bash
docker compose logs --no-log-prefix api1 | grep "starting server"
curl -s localhost:8080/ready
```

In another terminal, a load test with [oha](https://github.com/hatoo/oha):

```bash
oha -z 120s -c 20 --no-tui http://localhost:8080/health
```

And while it runs, a rolling restart, one copy at a time:

```bash
docker compose up -d --no-deps --force-recreate api1
sleep 15
docker compose up -d --no-deps --force-recreate api2
```

All the requests are `200`. `docker compose logs api1` shows the SIGTERM, `draining: /ready answers 503`, and 5 seconds later the server stopping.

## Project structure

```
Caddyfile                                         (new: reverse_proxy to api1 and api2, health_uri /ready every second)
docker-compose.yml                                (the x-api anchor, migrate, api1, api2, proxy, the jwt_secret secret, pg_isready)
src/http/health.rs                                (Readiness with a watch::Sender<bool>, drain, /ready 503 while draining)
src/main.rs                                       (wallet-api migrate, the drain before shutdown, the whole config in the log)
src/config.rs                                     (JWT_SECRET_FILE, ConfigError::Unreadable, SecretString)
src/infra/postgres/users.rs                       (every query on full_name)
migrations/20261230180000_users_full_name.sql            (new: expand)
migrations/20261231180000_users_full_name_required.sql   (new: fill the gaps, full_name NOT NULL, name nullable)
migrations/20270101180000_drop_user_name.sql             (new: drop name)
.gitignore                                        (+ secrets/)
Cargo.toml                                        (+ secrecy)
.sqlx/                                            (the user queries, saved again with sqlx prepare)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains; async closures since 1.85), Docker with Compose and the SQLx CLI 0.9. No `protoc` install needed. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

For local development, without the replicas:

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/31-deploy
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run --bin wallet-api
```

The API doesn't run migrations on start anymore: `sqlx migrate run` (or `cargo run --bin wallet-api -- migrate`) does. Without `JWT_SECRET_FILE`, the API reads `JWT_SECRET` from `.env`. The crate has more than one binary since lesson 26, so `cargo run` needs `--bin wallet-api`.

Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432. The full stack (`docker compose up -d`) also needs port 8080 free and `secrets/jwt_secret` (see [Try it](#try-it)).

The `.env` file is for local development only. Don't reuse it outside your machine; in production, set `APP_ENV=production` and a random secret of at least 32 bytes in `JWT_SECRET_FILE`.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. Two replicas on one machine with Compose show the idea, not a production setup: a real deploy usually runs on an orchestrator (Kubernetes, ECS, Nomad) that does the rolling update, health checks and secrets for you, and keeps the previous image to roll back. The 5 s drain fits Caddy's 1 s check and Docker's 10 s stop timeout; tune all three together. Long requests (a big CSV export, an open WebSocket) can outlive the drain. And expand and contract needs discipline more than code: every migration has to work with the code that's live before it.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/iO2-Ie8NxRA) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
