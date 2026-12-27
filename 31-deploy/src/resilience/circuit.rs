use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::Instant;
use tower::{BoxError, Layer, Service};

#[derive(Debug, thiserror::Error)]
#[error("circuit open, call skipped")]
pub struct CircuitOpen;

enum Circuit {
    Closed { failures: u32 },
    Open { until: Instant },
    HalfOpen,
}

#[derive(Clone)]
pub struct CircuitBreakerLayer {
    threshold: u32,
    cooldown: Duration,
}

impl CircuitBreakerLayer {
    pub fn new(threshold: u32, cooldown: Duration) -> Self {
        Self {
            threshold,
            cooldown,
        }
    }
}

impl<S> Layer<S> for CircuitBreakerLayer {
    type Service = CircuitBreaker<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CircuitBreaker {
            inner,
            threshold: self.threshold,
            cooldown: self.cooldown,
            circuit: Arc::new(Mutex::new(Circuit::Closed { failures: 0 })),
        }
    }
}

#[derive(Clone)]
pub struct CircuitBreaker<S> {
    inner: S,
    threshold: u32,
    cooldown: Duration,
    circuit: Arc<Mutex<Circuit>>,
}

impl<S, Req> Service<Req> for CircuitBreaker<S>
where
    S: Service<Req>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        {
            let mut circuit = self.circuit.lock().unwrap();
            if let Circuit::Open { until } = *circuit {
                if Instant::now() < until {
                    return Box::pin(async { Err(CircuitOpen.into()) });
                }
                tracing::info!("circuit half-open, trying one call");
                *circuit = Circuit::HalfOpen;
            }
        }
        let future = self.inner.call(req);
        let circuit = self.circuit.clone();
        let (threshold, cooldown) = (self.threshold, self.cooldown);
        Box::pin(async move {
            let result = future.await.map_err(Into::into);
            let mut circuit = circuit.lock().unwrap();
            *circuit = match (&result, &*circuit) {
                (Ok(_), Circuit::HalfOpen) => {
                    tracing::info!("circuit closed");
                    Circuit::Closed { failures: 0 }
                }
                (Ok(_), _) => Circuit::Closed { failures: 0 },
                (Err(_), Circuit::Closed { failures }) if failures + 1 < threshold => {
                    Circuit::Closed {
                        failures: failures + 1,
                    }
                }
                (Err(_), _) => {
                    tracing::warn!(?cooldown, "circuit open");
                    Circuit::Open {
                        until: Instant::now() + cooldown,
                    }
                }
            };
            result
        })
    }
}
