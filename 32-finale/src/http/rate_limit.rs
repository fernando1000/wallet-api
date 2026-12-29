use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    extract::Request,
    response::{IntoResponse, Response},
};
use dashmap::DashMap;
use tower::{Layer, Service};

use super::auth::AuthUser;
use super::error::ApiError;

struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl Bucket {
    fn take(&mut self, now: Instant, burst: f64, per_second: f64) -> Result<(), Duration> {
        let elapsed = now.duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + elapsed * per_second).min(burst);
        self.updated = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - self.tokens) / per_second))
        }
    }
}

/// One user's bucket, as GET /rate-limit shows it.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct BucketState {
    pub user_id: i64,
    pub tokens_left: u32,
    pub burst: u32,
    pub per_second: f64,
}

#[derive(Clone)]
pub struct RateLimiter {
    buckets: Arc<DashMap<i64, Bucket>>,
    burst: f64,
    per_second: f64,
}

impl RateLimiter {
    pub fn new(burst: u32, per_second: f64) -> Self {
        Self {
            buckets: Arc::default(),
            burst: burst as f64,
            per_second,
        }
    }

    /// What each user has left right now, without taking anything.
    pub fn snapshot(&self, now: Instant) -> Vec<BucketState> {
        let mut states: Vec<BucketState> = self
            .buckets
            .iter()
            .map(|bucket| {
                let elapsed = now.duration_since(bucket.updated).as_secs_f64();
                let tokens = (bucket.tokens + elapsed * self.per_second).min(self.burst);
                BucketState {
                    user_id: *bucket.key(),
                    tokens_left: tokens.floor() as u32,
                    burst: self.burst as u32,
                    per_second: self.per_second,
                }
            })
            .collect();
        states.sort_by_key(|state| state.user_id);
        states
    }

    pub fn check(&self, user_id: i64, now: Instant) -> Result<(), Duration> {
        let mut bucket = self.buckets.entry(user_id).or_insert(Bucket {
            tokens: self.burst,
            updated: now,
        });
        bucket.take(now, self.burst, self.per_second)
    }
}

#[derive(Clone)]
pub struct RateLimit<S> {
    inner: S,
    limiter: RateLimiter,
}

impl<S> Service<Request> for RateLimit<S>
where
    S: Service<Request, Response = Response>,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        if let Some(user) = request.extensions().get::<AuthUser>()
            && let Err(wait) = self.limiter.check(user.id, Instant::now())
        {
            tracing::warn!(user_id = user.id, "rate limited");
            let response = ApiError::RateLimited(wait).into_response();
            return Box::pin(async move { Ok(response) });
        }
        Box::pin(self.inner.call(request))
    }
}

#[derive(Clone)]
pub struct RateLimitLayer {
    limiter: RateLimiter,
}

impl RateLimitLayer {
    pub fn new(limiter: RateLimiter) -> Self {
        Self { limiter }
    }
}

impl<S> Layer<S> for RateLimitLayer {
    type Service = RateLimit<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimit {
            inner,
            limiter: self.limiter.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_refills_over_time() {
        let limiter = RateLimiter::new(2, 1.0);
        let start = Instant::now();
        assert!(limiter.check(1, start).is_ok());
        assert!(limiter.check(1, start).is_ok());
        assert_eq!(limiter.check(1, start), Err(Duration::from_secs(1)));
        assert!(limiter.check(2, start).is_ok());
        assert!(limiter.check(1, start + Duration::from_secs(1)).is_ok());
    }
}
