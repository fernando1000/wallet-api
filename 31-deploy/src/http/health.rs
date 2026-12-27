use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::watch;
use utoipa::ToSchema;

use crate::infra::cache::Cache;

#[utoipa::path(
    get,
    path = "/health",
    tag = "ops",
    responses((status = 200, description = "The process is alive", body = String, example = "ok")),
)]
// Liveness: answers without touching Postgres or Redis.
pub async fn health() -> &'static str {
    "ok"
}

#[derive(Clone)]
pub struct Readiness {
    pool: PgPool,
    cache: Option<Cache>,
    draining: Arc<watch::Sender<bool>>,
}

impl Readiness {
    pub fn new(pool: PgPool, cache: Option<Cache>) -> Self {
        let (draining, _) = watch::channel(false);
        Self {
            pool,
            cache,
            draining: Arc::new(draining),
        }
    }

    pub fn drain(&self) {
        self.draining.send_replace(true);
    }
}

#[derive(Serialize, ToSchema)]
pub struct ReadyReport {
    postgres: &'static str,
    redis: &'static str,
    draining: bool,
}

#[utoipa::path(
    get,
    path = "/ready",
    tag = "ops",
    responses(
        (status = 200, description = "Postgres answers; Redis is up, down or off", body = ReadyReport),
        (status = 503, description = "Postgres does not answer", body = ReadyReport),
    ),
)]
// Readiness: Postgres and Redis both answer.
pub async fn ready(State(checks): State<Readiness>) -> (StatusCode, Json<ReadyReport>) {
    let draining = *checks.draining.borrow();
    let query = sqlx::query("SELECT 1").execute(&checks.pool);
    let postgres = within_a_second(async { query.await.is_ok() }).await;
    let redis = match &checks.cache {
        Some(cache) if within_a_second(cache.ping()).await => "up",
        Some(_) => "down",
        None => "off",
    };
    let report = ReadyReport {
        postgres: if postgres { "up" } else { "down" },
        redis,
        draining,
    };
    if postgres && !draining {
        (StatusCode::OK, Json(report))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(report))
    }
}

async fn within_a_second(check: impl Future<Output = bool>) -> bool {
    tokio::time::timeout(Duration::from_secs(1), check)
        .await
        .unwrap_or(false)
}
