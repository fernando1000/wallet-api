use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use pin_project_lite::pin_project;

use super::Delay;

#[derive(Debug, PartialEq)]
pub struct Elapsed;

pin_project! {
    pub struct Timeout<F> {
        #[pin]
        future: F,
        delay: Delay,
    }
}

pub fn timeout<F: Future>(after: Duration, future: F) -> Timeout<F> {
    Timeout {
        future,
        delay: Delay::new(after),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_fast_future_gets_through() {
        assert_eq!(timeout(Duration::from_secs(1), async { 42 }).await, Ok(42));
    }

    #[tokio::test]
    async fn a_future_that_never_ends_is_cut() {
        let never = std::future::pending::<()>();
        assert_eq!(
            timeout(Duration::from_millis(50), never).await,
            Err(Elapsed)
        );
    }
}
