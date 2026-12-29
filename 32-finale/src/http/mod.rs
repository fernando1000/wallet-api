mod accounts;
mod admin;
mod auth;
mod docs;
mod error;
mod extract;
mod health;
mod live;
mod me;
mod proofs;
mod rate_limit;
mod users;

pub use auth::JwtKeys;
pub use health::Readiness;
pub use rate_limit::RateLimiter;

use axum::{
    Extension, Router,
    body::Body,
    extract::DefaultBodyLimit,
    http::Request,
    middleware,
    routing::{get, post, put},
};
use tokio::sync::mpsc;
use tower::ServiceBuilder;
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use tracing::Span;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::app::accounts::AccountService;
use crate::app::live::Live;
use crate::app::proofs::{ProofService, ProofStore};
use crate::app::repository::{AccountRepository, UserRepository};
use crate::domain::Transfer;
use crate::metrics;
use rate_limit::RateLimitLayer;

#[expect(
    clippy::too_many_arguments,
    reason = "one argument per dependency, wired once in main"
)]
pub fn router<R: UserRepository, A: AccountRepository, S: ProofStore>(
    user_repo: R,
    account_repo: A,
    keys: JwtKeys,
    receipts: mpsc::Sender<Transfer>,
    limiter: RateLimiter,
    readiness: health::Readiness,
    live: Live,
    proof_store: S,
) -> Router {
    let require_auth = middleware::from_fn_with_state(keys.clone(), auth::require_auth);
    let me_routes = Router::new()
        .route("/me", get(me::me::<R, A>))
        .route_layer(require_auth.clone())
        .with_state((user_repo.clone(), account_repo.clone()));
    let admin_routes = Router::new()
        .route("/webhooks/deliveries", get(admin::webhook_deliveries::<A>))
        .route("/events", get(admin::events::<A>))
        .route("/rate-limit", get(admin::rate_limit))
        .route_layer(middleware::from_fn(auth::require_admin))
        .route_layer(require_auth.clone())
        .layer(Extension(limiter.clone()))
        .with_state(account_repo.clone());
    let account_routes = Router::new()
        .route("/accounts", post(accounts::create_account::<A>))
        .route("/accounts/{id}", get(accounts::get_account::<A>))
        .route("/accounts/{id}/deposits", post(accounts::deposit::<A>))
        .route("/accounts/{id}/transfers", get(accounts::history::<A>))
        .route(
            "/accounts/{id}/statement.csv",
            get(accounts::statement::<A>),
        )
        .route(
            "/accounts/{id}/imports",
            post(accounts::import::<A>).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/transfers", post(accounts::transfer::<A>))
        .route_layer(RateLimitLayer::new(limiter))
        .route_layer(require_auth.clone())
        .with_state(AccountService::new(
            account_repo.clone(),
            receipts,
            live.clone(),
        ));
    let proof_routes = Router::new()
        .route(
            "/transfers/{id}/proof",
            put(proofs::upload::<A, S>).get(proofs::download::<A, S>),
        )
        .route_layer(require_auth.clone())
        .with_state(ProofService::new(account_repo, proof_store));
    let user_routes = Router::new()
        .route("/users", get(users::list_users::<R>))
        .route(
            "/users/{id}",
            get(users::get_user::<R>)
                .put(users::update_user::<R>)
                .delete(users::delete_user::<R>),
        )
        // the last layer added runs first
        .route_layer(middleware::from_fn(auth::require_admin))
        .route_layer(require_auth);
    let ops_routes = Router::new()
        .route("/health", get(health::health))
        .route("/ready", get(health::ready))
        .with_state(readiness);
    Router::new()
        .route("/auth/register", post(auth::register::<R>))
        .route("/auth/login", post(auth::login::<R>))
        .merge(user_routes)
        .with_state(user_repo)
        .merge(account_routes)
        .merge(proof_routes)
        .merge(admin_routes)
        .merge(me_routes)
        .merge(ops_routes)
        .route("/metrics", get(|| async { metrics::METRICS.render() }))
        .route("/ws", get(live::connect))
        .route("/live", get(live::page))
        .merge(SwaggerUi::new("/docs").url("/openapi.json", docs::ApiDoc::openapi()))
        .layer(Extension(keys))
        .layer(Extension(live))
        .layer(
            ServiceBuilder::new()
                .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
                .layer(TraceLayer::new_for_http().make_span_with(request_span))
                .layer(PropagateRequestIdLayer::x_request_id())
                .layer(middleware::from_fn(metrics::track_requests)),
        )
}

fn request_span(request: &Request<Body>) -> Span {
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    tracing::info_span!(
        "request",
        method = %request.method(),
        path = %request.uri().path(),
        request_id
    )
}
