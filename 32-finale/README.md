# Lesson 32: The Series Finale: a React Front-End for the Whole Rust API

Thirty-one lessons built one API in Rust: accounts, transfers, auth, webhooks, events, imports, streaming, deploys. This finale puts a face on it. A React front-end, in its own folder, uses every part of the API, and every screen shows the lesson that built it. Then we look under the hood: Swagger, the tests, and Prometheus, Grafana and RedisInsight watching it like production.

The front is optional. The API doesn't know it exists: it keeps working with curl, the tests or the Swagger page, exactly as before.

![Demo: Alice sends $10 and Bob's balance updates live, pushed by the server over a WebSocket](docs/demo.gif)

**Full video tutorial on YouTube (15 min):** https://youtu.be/i7Gl0joR8Lo

---

## What's new in the API

Three read-only routes, all admin only, that the lessons never needed but the screens do. Plus one for any signed-in user:

| Route | Who | What it returns |
|---|---|---|
| `GET /me` | any signed-in user | the user and their accounts with balances, for the overview screen |
| `GET /webhooks/deliveries` | admin | the latest webhook deliveries: attempts, next try, last error (lessons 15 and 16) |
| `GET /events` | admin | the latest rows of the event outbox and when each was published to NATS (lessons 26 and 27) |
| `GET /rate-limit` | admin | how many tokens each client has left in the bucket (lesson 17) |

A user who isn't an admin gets `403 {"code":"admin_only","message":"admin role required"}`. All four are typed with utoipa, so they show up in Swagger with the rest.

Nothing else in the back changes. `docker-compose.yml` gets two edits: NATS opens its monitoring port (`-m 8222`), for the exporter in `monitoring/`, and a test webhook receiver, `hooks` (`demo/hooks.py`), now gets the webhooks. Stop it with `docker compose stop hooks` and the Webhooks screen shows the retries; `docker compose start hooks` and they're delivered.

## The screens

| Screen | Lessons | What it shows |
|---|---|---|
| Sign in | 11 | email and password, a JWT for every call after it |
| Create an account | 3, 4, 11 | `201`, `422 validation_failed` with each field, `409 email_taken` |
| Overview | 9, 10, 13, 14, 18 | balances from `GET /me`, a transfer, the latest history |
| Live | 21 | two windows: a transfer in one shows up in the other over the WebSocket |
| Webhooks | 15, 16 | deliveries, retries with exponential backoff, the receiver down and back up |
| Events | 26, 27 | the outbox, the `TRANSFERS` stream on NATS, the event envelope |
| Bank imports | 23, 29 | a CSV of 100,001 lines streamed in, duplicates and rejected lines, the same file twice |
| Statement & proofs | 12, 13, 23 | paged history, `statement.csv` streamed out, PDF proofs (`201`, `415`, `404`) |
| Users | 2, 11, 12 | admin search, edit and delete; anyone else gets `403` |
| API docs | 20 | the Swagger UI the API serves at `/docs/` |
| Monitoring | 18, 19 | requests per second and cache hits, read from `/metrics`, with links to Grafana and RedisInsight |

## Try it

From this folder, with Docker running, create the secret and start the API, as in lesson 31:

```bash
mkdir -p secrets && openssl rand -hex 32 > secrets/jwt_secret
docker compose up -d --build
```

Then the front, in another terminal (Node 20.19 or newer):

```bash
cd web
npm install
npm run dev
```

Open http://localhost:5173, choose **Create one** and sign up. To see the admin screens, make that user an admin:

```bash
docker compose exec db psql -U wallet -c "UPDATE users SET role = 'admin' WHERE email = 'you@example.com'"
```

Sign in again, so the new token carries `role: admin`.

The monitoring stack is its own Compose file, also optional. See [monitoring/README.md](monitoring/README.md):

```bash
docker compose -f monitoring/compose.yml up -d
```

## Project structure

```
src/http/me.rs                 (new: GET /me)
src/http/admin.rs              (new: GET /webhooks/deliveries, GET /events, GET /rate-limit, admin only)
src/http/mod.rs                (the four routes, behind require_auth and require_admin)
src/http/docs.rs               (the new paths in OpenAPI)
src/http/rate_limit.rs         (a snapshot of every bucket)
src/repository.rs              (WebhookDelivery, StoredEvent, accounts_of)
src/infra/                     (the new queries in Postgres, the cache and the in-memory repository)
tests/admin.rs                 (new: the admin routes, 403 for anyone else)
.sqlx/                         (the new queries, saved again with sqlx prepare)
docker-compose.yml             (NATS with -m 8222, the hooks service, WEBHOOK_URL pointing to it)
demo/hooks.py                  (new: a test webhook receiver that answers 200 and prints what it got)
web/                           (new: the React front-end, see web/README.md)
monitoring/                    (new: Prometheus, Grafana, the NATS exporter and RedisInsight)
```

## Running it

Requirements: Rust 1.88 or newer, Docker with Compose, the SQLx CLI 0.9, and Node 20.19 or newer for the front.

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/32-finale
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run --bin wallet-api
```

`cargo test` runs 77 tests; the integration tests start Postgres and Redis in containers of their own. Without `JWT_SECRET_FILE`, the API reads `JWT_SECRET` from `.env`. The API listens on port 8080, the same port the front's dev server forwards to; if you change `PORT`, start the front with `WALLET_API=http://localhost:PORT npm run dev`.

To stop everything: `docker compose -f monitoring/compose.yml down`, then `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The front is a demo of the API, not a banking app: it keeps the token in memory, has no refresh, and trusts the API for every rule. The monitoring stack runs with anonymous admin access to Grafana, which is fine on your machine and nowhere else.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/i7Gl0joR8Lo) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
