# Lesson 28: How Async Really Works in Rust: a Future by Hand, the Waker, Pin and Async Closures

We write `.await` all the time, but what happens when a future isn't ready yet? This lesson, on top of [lesson 27](../27-grpc), builds three futures by hand in a new `timer` module: a delay, a timeout that wraps any other future, and a retry that takes an async closure. Then the API uses them for its calls to the outside world: the webhook sender and the NATS publish get a 2 s timeout, and connecting to NATS goes through the retry.

![Demo: a future answers poll with Ready or Pending, and the waker brings the poll back](docs/demo.gif)

**Full video tutorial on YouTube (16 min):** https://youtu.be/dbHh_7A_BNM

---

## The result

| Situation | What happens |
|---|---|
| The API starts while NATS is stopped | `attempt failed, retrying attempt=1 … Connection refused`, every 2 s, up to 10 attempts |
| NATS comes back during those attempts | the next attempt connects and the server starts, instead of crashing |
| The webhook receiver takes longer than 2 s (`SLOW=1`) | `webhook delivery failed … error="timed out after 2s"`, and the outbox schedules a retry |
| The receiver is back to normal | a later attempt is delivered (`webhook delivered … attempt=4`) |
| A NATS publish or its confirmation hangs | the relay logs `event relay failed, will retry` with `publish timed out after 2s`, and the row stays pending for the next round |

The HTTP routes didn't change. Every request answers exactly like lesson 27.

## How it works

### 1. A future is polled

A future is a value with one method, `poll`, which returns `Poll::Ready(value)` or `Poll::Pending`. `Pending` comes with a promise: the future keeps the `Waker` from the `Context`, and calls it when there's progress. The executor (Tokio here) only polls again after the waker is called, so there's no busy loop. An `async fn` compiles into a future like this, and each `.await` is a point where it can return `Pending`. Some futures point into themselves, so once polled they must not move: that's what `Pin` is about.

### 2. A delay, and the waker

`src/timer/delay.rs`:

```rust
pub struct Delay {
    when: Instant,
    waker: Option<Arc<Mutex<Waker>>>,
}

impl Future for Delay {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.when {
            return Poll::Ready(());
        }
        if let Some(waker) = &self.waker {
            *waker.lock().unwrap() = cx.waker().clone();
        } else {
            let waker = Arc::new(Mutex::new(cx.waker().clone()));
            self.waker = Some(waker.clone());
            let when = self.when;
            thread::spawn(move || {
                thread::sleep(when.saturating_duration_since(Instant::now()));
                waker.lock().unwrap().wake_by_ref();
            });
        }
        Poll::Pending
    }
}
```

- The first version had only `when`, and returned `Pending` without touching the context. Its test never finished: the poll ran once, said `Pending`, and nobody called it again (`has been running for over 60 seconds`).
- Now the first poll clones the waker and starts a thread that sleeps until the deadline and calls `wake_by_ref`. A future can move between tasks, so a later poll stores the newest waker.
- A real timer doesn't start a thread for every wait; Tokio keeps one timer for all of them. This one is for learning.

### 3. A timeout around any future

`src/timer/timeout.rs` holds two futures, the one we wait for and a `Delay`, and its output is `Result<F::Output, Elapsed>`:

```rust
pin_project! {
    pub struct Timeout<F> {
        #[pin]
        future: F,
        delay: Delay,
    }
}

impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if let Poll::Ready(output) = this.future.poll(cx) {
            return Poll::Ready(Ok(output));
        }
        match Pin::new(this.delay).poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(Elapsed)),
            Poll::Pending => Poll::Pending,
        }
    }
}
```

- `self.future.poll(cx)` doesn't compile (`E0599`): `poll` only exists on a pinned future. `Pin::new(&mut self.future)` doesn't either (`E0277`, `F` cannot be unpinned): `Pin::new` is only for `Unpin` types, and many futures aren't.
- What we need is a pinned field taken from our own pinned self, a projection. [pin-project-lite](https://github.com/taiki-e/pin-project-lite) writes it safely (Tokio uses the same crate): `#[pin]` marks the field that stays pinned, and `project()` gives it as `Pin<&mut F>` and the delay as a plain `&mut Delay`.
- The delay is `Unpin` (an `Instant` and an `Arc`), so `Pin::new` is fine for it. The inner future goes first, so a result that arrives right at the deadline still wins, and both got our waker, so whichever moves first wakes us up.

### 4. A retry with an async closure

`src/timer/retry.rs`:

```rust
pub async fn retry<T, E: std::fmt::Display>(
    attempts: u32,
    wait: Duration,
    mut call: impl AsyncFnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut attempt = 1;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(err) if attempt == attempts => return Err(err),
            Err(err) => {
                tracing::warn!(attempt, error = %err, "attempt failed, retrying");
                Delay::new(wait).await;
                attempt += 1;
            }
        }
    }
}
```

The first version took `FnMut() -> Fut` and a `Fut: Future`. Its test counts the calls in a variable outside the closure, and fails to compile: `captured variable cannot escape FnMut closure body`, because the returned future borrows `calls` and the closure may be called again. Async closures (stable since Rust 1.85) are made for this: `AsyncFnMut` is a closure we call many times whose future may borrow from it, the `Fut` parameter goes away, and the test writes `async || { … }`.

### 5. Using them in the API

- `src/infra/webhooks.rs`: the reqwest client loses its own `.timeout(5 s)`. `send()` returns a future that we don't await; we hand it to `timeout(Duration::from_secs(2), request)`, and `Elapsed` becomes `timed out after 2s`. The outbox from lesson 16 already retries with backoff.
- `src/infra/events.rs`: connecting to NATS goes through `retry(10, Duration::from_secs(2), async || { async_nats::connect(nats_url).await })`, so if NATS is still starting, the API waits for it. Each publish and its stored confirmation go in one `async` block with a 2 s timeout, so the timeout covers both; the first `?` handles `Elapsed`, the second one the NATS error.
- `examples/webhook_receiver.rs`: with the `SLOW` variable set, it sleeps 10 s before answering, to watch the timeout happen.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `has been running for over 60 seconds` | the first `Delay`, which never uses the context | keep the waker and call `wake_by_ref` from a thread at the deadline |
| `E0599` (no method named `poll` found for type parameter `F`) | `self.future.poll(cx)` in `Timeout` | poll a pinned reference |
| `E0277` (`F` cannot be unpinned) | `Pin::new(&mut self.future)` | a pinned projection with `pin_project!` and `#[pin]` |
| `captured variable cannot escape FnMut closure body` | the retry test with `FnMut() -> Fut` | `impl AsyncFnMut() -> Result<T, E>` and `async ||` |

## Tests

```bash
cargo test
```

25 unit tests and 44 integration tests (69 in all, green): the lesson 27 suite plus four for the timer: the delay waits at least 50 ms, a fast future gets through the timeout, `std::future::pending` is cut after 50 ms, and the retry gives up after 3 attempts with the error. Clippy with `-D warnings` stays clean.

## Try it

From this folder, after the steps in [Running it](#running-it):

```bash
docker compose stop nats
cargo run
```

The API logs `attempt failed, retrying` every 2 s. In another terminal, `docker compose start nats`: the next attempt connects and the server starts. Then the slow receiver, in a second terminal:

```bash
SLOW=1 cargo run --example webhook_receiver
```

Make a transfer (log in as in lesson 11, then `POST /transfers` with the token and an `Idempotency-Key` header). It answers right away; 2 s later the API logs `timed out after 2s`. Stop the receiver, start it again without `SLOW`, and a later attempt is delivered.

## Project structure

```
src/timer/mod.rs          (new: Delay, Timeout, Elapsed, timeout and retry)
src/timer/delay.rs        (new: a future by hand, with the waker)
src/timer/timeout.rs      (new: a timeout around any future, with pin-project-lite)
src/timer/retry.rs        (new: a retry that takes an AsyncFnMut closure)
src/lib.rs                (+ pub mod timer)
src/infra/webhooks.rs     (the 2 s timeout instead of reqwest's)
src/infra/events.rs       (retry on the NATS connect, timeout on each publish)
examples/webhook_receiver.rs  (SLOW mode)
Cargo.toml                (+ pin-project-lite)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains; async closures since 1.85), Docker with Compose and the SQLx CLI 0.9. No `protoc` install needed. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/28-futures
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run
```

Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The hand-written `Delay` starts one thread per wait, which is fine for a few timers but not for thousands; in real code, use `tokio::time::sleep` and `tokio::time::timeout`, which share one timer. The retry waits the same time between attempts, with no backoff or jitter.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/dbHh_7A_BNM) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
