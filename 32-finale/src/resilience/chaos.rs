use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::future::BoxFuture;
use tower::{BoxError, Layer, Service, ServiceBuilder, ServiceExt};

use super::{Attempts, CircuitBreakerLayer, CircuitOpen};

#[derive(Clone, Default)]
struct Receiver {
    calls: Arc<AtomicU32>,
    down: Arc<AtomicBool>,
    flaky: bool,
}

impl Receiver {
    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Service<u32> for Receiver {
    type Response = ();
    type Error = &'static str;
    type Future = BoxFuture<'static, Result<(), &'static str>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: u32) -> Self::Future {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let down = self.down.load(Ordering::SeqCst);
        let flaky = self.flaky;
        Box::pin(async move {
            if down {
                return Err("receiver is down");
            }
            if !flaky {
                return Ok(());
            }
            match call % 3 {
                1 => Err("connection reset"),
                2 => {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    Ok(())
                }
                _ => Ok(()),
            }
        })
    }
}

async fn send<S>(service: &mut S) -> Result<(), BoxError>
where
    S: Service<u32, Response = (), Error = BoxError>,
{
    service.ready().await?.call(7).await
}

#[tokio::test(start_paused = true)]
async fn retries_ride_out_a_flaky_receiver() {
    let receiver = Receiver {
        flaky: true,
        ..Receiver::default()
    };
    let mut service = ServiceBuilder::new()
        .retry(Attempts::new(3, Duration::from_millis(200)))
        .timeout(Duration::from_secs(2))
        .service(receiver.clone());
    for _ in 0..10 {
        send(&mut service).await.unwrap();
    }
    assert_eq!(receiver.calls(), 30);
}

#[tokio::test(start_paused = true)]
async fn the_circuit_opens_and_closes_again() {
    let receiver = Receiver::default();
    receiver.down.store(true, Ordering::SeqCst);
    let mut service = CircuitBreakerLayer::new(3, Duration::from_secs(30)).layer(
        ServiceBuilder::new()
            .timeout(Duration::from_secs(2))
            .service(receiver.clone()),
    );
    for _ in 0..3 {
        assert!(send(&mut service).await.is_err());
    }
    let skipped = send(&mut service).await.unwrap_err();
    assert!(skipped.is::<CircuitOpen>());
    assert_eq!(receiver.calls(), 3);

    receiver.down.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(31)).await;
    send(&mut service).await.unwrap();
    assert_eq!(receiver.calls(), 4);
}
