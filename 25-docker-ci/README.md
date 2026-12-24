# Lesson 25: Rust in Docker and CI: Multi-Stage Builds, Clippy, cargo-deny and GitHub Actions

After 24 lessons the API has accounts, transfers, a cache, webhooks, streaming and a flamegraph, and it runs in exactly one place: a machine with the right Rust, the right tools and the right environment. Nothing stops a commit that doesn't compile, or one that pulls in a vulnerable crate. This lesson adds two things on top of [lesson 24](../24-performance): a package that runs anywhere (a Docker image in two stages) and checks that run on every change (rustfmt, clippy, tests and [cargo-deny](https://github.com/EmbarkStudios/cargo-deny), written down as a GitHub Actions workflow).

![Demo: the Docker image shrinks from 4.49 GB to 475 MB to 143 MB, and five checks turn green on a push](docs/demo.gif)

**Full video tutorial on YouTube (13 min):** https://youtu.be/eSq5_Vw1asI

---

## The result

| Image | Size |
|---|---|
| One stage (`rust:1-slim-bookworm`, everything inside) | 4.49 GB |
| Two stages (Debian slim + the binary) | 475 MB |
| Two stages + a `dist` profile (no debug info, stripped) | 143 MB |

| Rebuild after changing one line | Time |
|---|---|
| No cache | almost 3 minutes (every crate from scratch) |
| Cache mounts for the registry and `target` | 28 seconds |

The routes didn't change. Every request answers exactly like lesson 24.

## How it works

### 1. A first image, and the two things that break it

The simplest Dockerfile copies the project into the official Rust image and runs `cargo build --release`. The `.dockerignore` keeps `target/` and `.env` out of the build context. Two things fail inside `docker build`:

- **`utoipa-swagger-ui` downloads Swagger UI with `curl` while it compiles**, and the slim image has no `curl`. Installing it would work, but a build that downloads from the internet can break any day. The `vendored` feature ships the files inside a crate instead (`cargo add utoipa-swagger-ui --features vendored`).
- **The SQLx macros check every query against a real database while compiling**, and there's no database inside `docker build`. `cargo sqlx prepare -- --all-targets` runs those checks once and saves the results in `.sqlx/`. That folder goes into Git; without a `DATABASE_URL`, the macros read it instead.

### 2. Two stages

Building Rust needs a compiler, every crate and a big `target/` folder. Running it needs one binary. So the first stage, named `build`, compiles, and the second starts from `debian:bookworm-slim`, with no Rust at all:

```dockerfile
FROM rust:1-slim-bookworm AS build
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --profile dist --locked && cp target/dist/wallet-api /wallet-api

FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
COPY --from=build /wallet-api /usr/local/bin/wallet-api
EXPOSE 8080
CMD ["wallet-api"]
```

It copies two things from the build stage: the certificate bundle, for HTTPS calls like our webhooks, and the binary. Rust binaries link against the system C library, so the runtime image uses the same Debian version as the build image.

### 3. A profile just for shipping

Lesson 24 turned on debug info in the release profile, for the flamegraph. We keep that for profiling and add a profile for the image:

```toml
[profile.dist]
inherits = "release"
debug = false
strip = true
```

The binary goes from almost 300 MB to 21 MB, and the image to 143 MB.

### 4. A build cache

Without a cache, changing one line recompiles every crate. A cache mount keeps a folder between builds without putting it in the image: one for the downloaded crates, one for `target/`. Because the mount isn't part of the image, the binary is copied out (`cp target/dist/wallet-api /wallet-api`) before the step ends.

### 5. Run it with Compose

`docker-compose.yml` already started Postgres and Redis; now it starts the API too. Inside Compose, services find each other by name, so the database host is `db`, not `localhost`:

```yaml
  api:
    build: .
    environment:
      DATABASE_URL: postgres://wallet:wallet@db:5432/wallet
      REDIS_URL: redis://redis:6379
      JWT_SECRET: local-development-secret-not-for-production
    ports:
      - "8080:8080"
    depends_on:
      - db
      - redis
```

The migrations run when the container starts.

### 6. Lints as gates

`cargo fmt --check` changes nothing; it only fails if a file isn't formatted. `cargo clippy --all-targets -- -D warnings` turns every warning into an error. It found two:

- `collapsible_if` in the rate limiter: since edition 2024, two `if let`s can be chained with `&&` (let chains).
- `too_many_arguments` on the router, which really does take one argument per dependency and is called once, in `main`. So we expect the lint, with a reason. Unlike `allow`, `expect` warns us if the lint ever goes away:

```rust
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per dependency, wired once in main"
)]
```

### 7. cargo-deny

`cargo deny init` writes a default `deny.toml`; `cargo deny check` checks every crate in `Cargo.lock` against the [RustSec](https://rustsec.org/) advisories and a license policy. The first run failed twice:

- **Advisories:** known vulnerabilities in `url` and `serde_json` (already fixed upstream, so `cargo update` moved every crate to the newest compatible version), and `chrono` marked unmaintained, with no safe upgrade yet. That one advisory is ignored, with a reason we can read next year:

  ```toml
  ignore = [
      { id = "RUSTSEC-2026-0543", reason = "chrono is unmaintained and has no safe upgrade yet" },
  ]
  ```

- **Licenses:** the default policy allows nothing, and our own crate had no license. `deny.toml` now lists the licenses we accept (MIT, Apache-2.0, BSD, ISC, Unicode-3.0, Zlib, and a few more), and `Cargo.toml` says `license = "MIT"`.

### 8. GitHub Actions

`.github/workflows/ci.yml` runs on every push to `main` and on every pull request, with three jobs:

- `check`: installs Rust with rustfmt and clippy, restores a build cache, and runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. `SQLX_OFFLINE: true` makes the macros use `.sqlx/`, so CI needs no database to compile. The tests start their own Postgres and Redis containers, and GitHub's runners have Docker.
- `deny`: the official [cargo-deny action](https://github.com/EmbarkStudios/cargo-deny-action).
- `docker`: runs only after both pass, and builds the same image.

In the video, the same steps run locally in one line before the push, with the same offline setting:

```bash
export SQLX_OFFLINE=true
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo deny check && docker build -t wallet-api .
```

In this repository the workflow sits inside the lesson folder, so GitHub doesn't run it from here: GitHub only reads `.github/workflows` at the root of a repository. Copy the folder into a repository of its own and it runs on every push.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| failed to download Swagger UI: `curl` command not found | `docker build` with the slim image | the `vendored` feature of `utoipa-swagger-ui` |
| set `DATABASE_URL` to use query macros online, or run `cargo sqlx prepare` | `docker build`: no database while compiling | `cargo sqlx prepare -- --all-targets` and commit `.sqlx/` |
| `clippy::collapsible_if` | `cargo clippy -- -D warnings` | chain the `if let`s with `&&` |
| `clippy::too_many_arguments` | `cargo clippy -- -D warnings` | `#[expect(..., reason = "...")]` |
| advisories FAILED, licenses FAILED | `cargo deny check` | `cargo update`, one ignored advisory with a reason, an allow list and `license = "MIT"` |

## Tests

```bash
cargo test
```

18 unit tests and 43 integration tests (61, all green), the same as lesson 24. They ran again after `cargo update` moved dozens of crates.

## Try it

```bash
docker build -t wallet-api .
docker images wallet-api
docker compose up -d --build
curl -s localhost:8080/health; echo
curl -s localhost:8080/ready; echo
```

`/ready` answers `{"postgres":"up","redis":"up"}`. For the checks, install cargo-deny first (`cargo install cargo-deny --locked`), then run the two lines from step 8. Your image sizes and build times will differ from the video's: what matters is before versus after on the same machine.

## Project structure

```
.github/workflows/ci.yml  (new: check, deny and docker jobs)
.sqlx/                    (new: 28 saved query checks, for offline builds)
.dockerignore             (new)
Dockerfile                (new: two stages, cache mounts, dist profile)
deny.toml                 (new: advisories and license policy)
docker-compose.yml        (+ the api service)
Cargo.toml                (+ license, vendored Swagger UI, [profile.dist])
src/http/mod.rs           (#[expect(clippy::too_many_arguments)])
src/http/rate_limit.rs    (let chains)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains), Docker with Compose and the SQLx CLI 0.9. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/25-docker-ci
docker compose up -d db redis
sqlx migrate run
cargo test
cargo run
```

Or run everything in containers with `docker compose up -d --build`. Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. An ignored advisory is a debt, not a fix: check it again when `chrono` gets a safe upgrade. A real pipeline also pins its tool versions, scans the final image, and publishes it to a registry; this lesson stops at building it.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/eSq5_Vw1asI) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
