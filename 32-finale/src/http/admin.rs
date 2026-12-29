//! Read-only routes for the admin screens of the front-end (lesson 32).
//! The lessons built these features but never exposed them; nothing here changes any data.

use std::time::Instant;

use axum::{
    Extension, Json,
    extract::{Query, State},
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::error::{ApiError, ErrorBody};
use super::rate_limit::{BucketState, RateLimiter};
use crate::app::repository::{AccountRepository, StoredEvent, WebhookDelivery};

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct RecentParams {
    /// How many rows, newest first (1 to 200, default 50)
    limit: Option<i64>,
}

impl RecentParams {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(50).clamp(1, 200)
    }
}

/// Webhook deliveries from the outbox (lesson 16), newest first
#[utoipa::path(
    get,
    path = "/webhooks/deliveries",
    tag = "admin",
    params(RecentParams),
    responses(
        (status = 200, description = "Deliveries, newest first", body = [WebhookDelivery]),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "Admin role required", body = ErrorBody),
    ),
    security(("bearer" = []))
)]
pub(super) async fn webhook_deliveries<A: AccountRepository>(
    State(repo): State<A>,
    Query(params): Query<RecentParams>,
) -> Result<Json<Vec<WebhookDelivery>>, ApiError> {
    Ok(Json(repo.webhook_deliveries(params.limit()).await?))
}

/// Events from the event outbox (lesson 26), newest first
#[utoipa::path(
    get,
    path = "/events",
    tag = "admin",
    params(RecentParams),
    responses(
        (status = 200, description = "Events, newest first", body = [StoredEvent]),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "Admin role required", body = ErrorBody),
    ),
    security(("bearer" = []))
)]
pub(super) async fn events<A: AccountRepository>(
    State(repo): State<A>,
    Query(params): Query<RecentParams>,
) -> Result<Json<Vec<StoredEvent>>, ApiError> {
    Ok(Json(repo.recent_events(params.limit()).await?))
}

/// What each user has left in the rate limiter (lesson 17)
#[utoipa::path(
    get,
    path = "/rate-limit",
    tag = "admin",
    responses(
        (status = 200, description = "One bucket per user", body = [BucketState]),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "Admin role required", body = ErrorBody),
    ),
    security(("bearer" = []))
)]
pub(super) async fn rate_limit(
    Extension(limiter): Extension<RateLimiter>,
) -> Json<Vec<BucketState>> {
    Json(limiter.snapshot(Instant::now()))
}
