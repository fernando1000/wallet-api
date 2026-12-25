# Lesson 30: Resilience in Rust: Timeouts, Retries and a Circuit Breaker with Tower

Our API calls other people's servers. What should it do when one of them stops answering? This lesson, on top of [lesson 29](../29-zerocopy), wraps the webhook call in a [tower](https://github.com/tower-rs/tower) stack: a timeout, a retry, a concurrency limit, and a circuit breaker we write ourselves as a generic layer. A chaos test on Tokio's paused clock proves it, without waiting a single real second.

![Demo: five deliveries fail, the circuit opens and skips calls, then half-open tests the receiver and the circuit closes](docs/demo.gif)

**Full video tutorial on YouTube (21 min):** https://youtu.be/qXOCMYw9nng

---

## The result

| Situation | What happens |
|---|---|
| The receiver is down, one delivery | 3 attempts, 200 ms apart, each with its own 2 s timeout; then the outbox schedules it for later, as in lesson 16 |
| Five transfers in a row with the receiver down | after the fifth failed delivery, `circuit open` with `cooldown=30s` |
| The outbox tries again while the circuit is open | nobody is called: `webhook delivery failed ... error="circuit open, call skipped"` |
| The receiver comes back, and the 30 s are over | `circuit half-open, trying one call`, then `circuit closed`, and all five webhooks arrive (`webhook received id=1` ... `id=5`) |
| A flaky receiver (a failure, a 10 s hang, a success, again and again) | 10 sends, all of them get through, 30 calls, in no real time |

Nothing else changed: the outbox still keeps every event until it's delivered, and the breaker only chooses when to try.

## How it works

### 1. Layers around a call

Tower sees everything as a `Service`: something you call with a request, which answers later with a result. A `Layer` wraps one service in another, and the outer one decides when, and whether, the inner one is called. A timeout gives up on a slow call, a retry tries again, a limit caps parallel calls. A circuit breaker counts failures; after too many in a row it opens and stops calling for a while, then lets one call through to test, and closes again if it works.

### 2. The webhook call as a service

`src/infra/webhooks.rs`: `PostWebhook` holds the `reqwest::Client` and the URL, and implements `Service<Delivery>` by hand:

```rust
impl Service<Delivery> for PostWebhook {
    type Response = ();
    type Error = reqwest::Error;
    type Future = Pin<Box<dyn Future<Output = Result<(), reqwest::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, delivery: Delivery) -> Self::Future {
        let request = self
            .client
            .post(&self.url)
            .header("webhook-id", delivery.id.to_string())
            .json(&delivery.body);
        Box::pin(async move {
            request.send().await?.error_for_status()?;
            Ok(())
        })
    }
}
```

- The request is built before the `async` block, so the block owns it and borrows nothing from `self`. `error_for_status` turns a `4xx` or `5xx` answer into an error, so it counts as a failure.
- `HttpWebhooks` keeps the whole stack behind one type, `BoxCloneSyncService<Delivery, (), BoxError>`: `BoxError` because each layer has its own error, `Sync` because the sender is shared between threads. `send` clones the stack and calls it with `oneshot`, which waits until it's ready, then calls. Every error still becomes a `String`, so the outbox doesn't change.
- Tower's timeout replaces the one we wrote by hand in lesson 28 for this call (the NATS publish keeps it).

### 3. The stack

```rust
let service = ServiceBuilder::new()
    .layer(CircuitBreakerLayer::new(5, Duration::from_secs(30)))
    .retry(Attempts::new(3, Duration::from_millis(200)))
    .concurrency_limit(4)
    .timeout(Duration::from_secs(2))
    .service(PostWebhook { client, url });
```

Read it from top to bottom: the first layer is the outermost one. The retry sits outside the timeout, so each attempt gets its own two seconds. The breaker sits outside the retry, so three failed attempts count as one failed delivery. Never more than four calls to that server at the same time. The quick retries handle a blip; the outbox still handles the long waits.

### 4. A retry policy of our own

`src/resilience/retry.rs`: tower's retry layer asks a `Policy` what to do.

```rust
impl<Req: Clone, Res, E> Policy<Req, Res, E> for Attempts {
    type Future = Sleep;

    fn retry(&mut self, _req: &mut Req, result: &mut Result<Res, E>) -> Option<Self::Future> {
        if result.is_ok() || self.left == 0 {
            return None;
        }
        self.left -= 1;
        Some(sleep(self.wait))
    }

    fn clone_request(&mut self, req: &Req) -> Option<Req> {
        Some(req.clone())
    }
}
```

`Attempts::new(3, ...)` starts with `left` at 2, because the first attempt isn't a retry. Tower clones the policy for every request, so each delivery has its own count. `clone_request` keeps a copy before each try, because `call` takes the request by value: that's why `Delivery` derives `Clone`.

### 5. A circuit breaker as a generic layer

`src/resilience/circuit.rs` (tower has no circuit breaker). The circuit is `Closed { failures }`, `Open { until }` or `HalfOpen`, behind an `Arc<Mutex<_>>` that every clone of the breaker shares. `CircuitBreakerLayer::layer` makes a fresh circuit, so two stacks never share their state. `Open` uses `tokio::time::Instant`, so a paused test clock can move it.

```rust
impl<S, Req> Service<Req> for CircuitBreaker<S>
where
    S: Service<Req>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;
```

- In `call`, an open circuit that's still cooling down answers right away with `CircuitOpen` ("circuit open, call skipped", from `thiserror`). When the cooldown is over, it goes `HalfOpen` and this one call is the test. The lock lives in its own block, so it's released before the inner call starts.
- After the inner future, one `match` on the result and the old state gives the new state: a success closes it (and logs `circuit closed` after `HalfOpen`), a failure adds one, and enough failures in a row, or a failed test, open it until now plus the cooldown (`circuit open`, as a warning). The lock is only taken after the `.await`, so the mutex is never held while we wait.
- The two bounds on `S::Future` come from the compiler (see the errors below): it must be `Send`, because our boxed future promises to be, and `'static`, because a boxed future with no lifetime must be able to live forever.

### 6. A chaos test with time on pause

`src/resilience/chaos.rs`, declared under `#[cfg(test)]`: a fake `Receiver` that is also a tower service. It counts its calls in an `Arc<AtomicU32>`, can be `down` (an `Arc<AtomicBool>` the test flips), or `flaky`: `call % 3` picks a failure, a 10 s hang, or a success.

- `retries_ride_out_a_flaky_receiver`: retry and timeout over the flaky receiver. `#[tokio::test(start_paused = true)]` stops Tokio's clock, so a sleep moves it forward at once: the 10 s hang takes no real time and the 2 s timeout still fires. 10 sends, all `Ok`, 30 calls.
- `the_circuit_opens_and_closes_again`: a breaker that opens after 3 failures, over a timeout with no retry. Three sends fail; the fourth fails with `CircuitOpen` (`is::<CircuitOpen>()` checks the boxed error's real type) and the receiver still has 3 calls. Then `down` goes back to `false`, `tokio::time::advance` moves the clock 31 s, and the next send is the half-open test: it works, and the receiver gets its 4th call.

## The errors from the video

| Error | When | Fix |
|---|---|---|
| `E0277` (the trait bound `Timeout<PostWebhook>: Clone` is not satisfied) | `BoxCloneSyncService::new` with the timeout around `PostWebhook` | `#[derive(Clone)]` on `PostWebhook`; a `reqwest::Client` is cheap to clone, the copies share one connection pool |
| `future cannot be sent between threads safely` | the breaker's boxed future holds `S::Future`, and `S` could be anything | `S::Future: Send` |
| `E0310` (the associated type may not live long enough) | a boxed future with no lifetime holds `S::Future` | `S::Future: Send + 'static` |

## Tests

```bash
cargo test
```

29 unit tests and 45 integration tests (74 in all, green): the lesson 29 suite plus the two chaos tests, which run in no real time. Clippy with `-D warnings` stays clean.

## Try it

From this folder, after the steps in [Running it](#running-it), start the API with no webhook receiver running:

```bash
cargo run --bin wallet-api
```

Log in as in lesson 11, with the token in `$ALICE`, and make five transfers:

```bash
for i in 1 2 3 4 5; do curl -s -o /dev/null -w "%{http_code}\n" localhost:8080/transfers -H "authorization: Bearer $ALICE" -H "content-type: application/json" -H "idempotency-key: $(cat /proc/sys/kernel/random/uuid)" -d '{"from_account":1,"to_account":2,"amount_cents":100}'; done
```

The API logs each failed delivery, then `circuit open`, then `circuit open, call skipped` on the outbox's next tries. Now start the receiver from lesson 16, in another terminal:

```bash
cargo run --example webhook_receiver
```

Once the 30 seconds are over: `circuit half-open, trying one call`, `circuit closed`, and the receiver logs `webhook received` for all five.

## Project structure

```
src/resilience/mod.rs            (new: exports Attempts, CircuitBreakerLayer and CircuitOpen; chaos only in tests)
src/resilience/retry.rs          (new: Attempts, a tower retry Policy)
src/resilience/circuit.rs        (new: CircuitOpen, Circuit, CircuitBreakerLayer, CircuitBreaker<S>)
src/resilience/chaos.rs          (new: a fake Receiver and the two chaos tests)
src/lib.rs                       (+ pub mod resilience)
src/infra/webhooks.rs            (Delivery, PostWebhook as a Service, the stack behind a BoxCloneSyncService)
Cargo.toml                       (tower gets limit, retry, timeout and util; tokio's test-util in the tests)
```

## Running it

Requirements: Rust 1.88 or newer (edition 2024; let chains; async closures since 1.85), Docker with Compose and the SQLx CLI 0.9. No `protoc` install needed. The shutdown code listens for SIGTERM with `tokio::signal::unix`, so it runs on Linux and macOS (on Windows, use WSL).

```bash
cargo install sqlx-cli
git clone https://github.com/fernando1000/wallet-api.git
cd wallet-api/30-resilience
docker compose up -d db redis nats
sqlx migrate run
cargo test
cargo run --bin wallet-api
```

The crate has more than one binary since lesson 26, so `cargo run` needs `--bin wallet-api`.

Each lesson folder is its own Compose project with its own volume, so this one starts with an empty database; if another lesson's Postgres is still running, stop it first (`docker compose down` in that folder), because both use port 5432.

The `.env` file and the `JWT_SECRET` in `docker-compose.yml` are for local development only. Don't reuse them outside your machine; in production, set `APP_ENV=production` and a random `JWT_SECRET` of at least 32 bytes.

To stop everything: `docker compose down` (add `-v` to also delete the data).

## Important note

This project is for learning. The breaker counts consecutive failures for one receiver URL and keeps its state in memory, so each API instance has its own circuit; a real system may want a failure rate over a time window, per-host circuits, and metrics on every state change. A retry can deliver the same event twice (a call that timed out may still have arrived), so a real receiver should use the `webhook-id` header to treat the same id twice as one event; the example receiver only logs it.

---

Made by Fernando Santos · [YouTube tutorial](https://youtu.be/qXOCMYw9nng) · [LinkedIn](https://www.linkedin.com/in/fernando-blockchain)
