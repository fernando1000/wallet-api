mod accounts;
mod auth;
pub mod cache;
pub mod config;
mod docs;
mod domain;
pub mod health;
mod idempotency;
pub mod jobs;
mod live;
pub mod metrics;
mod pagination;
pub mod rate_limit;
pub mod repository;
pub mod telemetry;
pub mod webhooks;

pub use accounts::Transfer;
pub use auth::JwtKeys;
pub use live::Live;

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{
        FromRequest, FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, Request, StatusCode, header::RETRY_AFTER},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::sync::mpsc;
use tower::ServiceBuilder;
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use tracing::Span;
use utoipa::{IntoParams, OpenApi, ToSchema};
use utoipa_swagger_ui::SwaggerUi;

use domain::{Email, UserName};
use rate_limit::{RateLimitLayer, RateLimiter};
use repository::{AccountRepository, RepoError, UserRepository};

#[derive(Clone, Serialize, ToSchema)]
pub struct User {
    id: i64,
    name: UserName,
    email: Email,
}

#[derive(Deserialize, ToSchema)]
struct UserInput {
    name: String,
    email: String,
}

pub struct NewUser {
    name: UserName,
    email: Email,
}

impl TryFrom<UserInput> for NewUser {
    type Error = ApiError;

    fn try_from(input: UserInput) -> Result<Self, Self::Error> {
        let mut errors = Vec::new();
        let name = UserName::try_from(input.name)
            .map_err(|message| {
                errors.push(FieldError {
                    field: "name",
                    message,
                })
            })
            .ok();
        let email = Email::try_from(input.email)
            .map_err(|message| {
                errors.push(FieldError {
                    field: "email",
                    message,
                })
            })
            .ok();
        match (name, email) {
            (Some(name), Some(email)) => Ok(NewUser { name, email }),
            _ => Err(ApiError::Validation(errors)),
        }
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListParams {
    /// Only users whose name contains this text
    name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
struct FieldError {
    field: &'static str,
    message: String,
}

#[derive(Debug, thiserror::Error)]
enum ApiError {
    #[error("user {0} not found")]
    UserNotFound(i64),
    #[error("email {0} is already taken")]
    EmailTaken(String),
    #[error("account {0} not found")]
    AccountNotFound(i64),
    #[error("insufficient funds")]
    InsufficientFunds,
    #[error("invalid email or password")]
    InvalidCredentials,
    #[error("missing or invalid token")]
    Unauthorized,
    #[error("this account belongs to another user")]
    Forbidden,
    #[error("admin role required")]
    AdminOnly,
    #[error("idempotency key was already used for a different transfer")]
    IdempotencyKeyReused,
    #[error("too many requests, try again in {} s", retry_after_secs(.0))]
    RateLimited(Duration),
    #[error("invalid JSON body: {0}")]
    InvalidJson(#[from] JsonRejection),
    #[error("invalid path: {0}")]
    InvalidPath(#[from] PathRejection),
    #[error("invalid query string: {0}")]
    InvalidQuery(#[from] QueryRejection),
    #[error("invalid request data")]
    Validation(Vec<FieldError>),
    #[error("internal server error")]
    Database(#[from] sqlx::Error),
    #[error("internal server error")]
    Internal(String),
}

impl From<RepoError> for ApiError {
    fn from(err: RepoError) -> Self {
        match err {
            RepoError::EmailTaken(email) => ApiError::EmailTaken(email),
            RepoError::UserNotFound(id) => ApiError::UserNotFound(id),
            RepoError::AccountNotFound(id) => ApiError::AccountNotFound(id),
            RepoError::InsufficientFunds => ApiError::InsufficientFunds,
            RepoError::Database(err) => ApiError::Database(err),
        }
    }
}

#[derive(Serialize, ToSchema)]
struct ErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<FieldError>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            ApiError::UserNotFound(_) => (StatusCode::NOT_FOUND, "user_not_found"),
            ApiError::EmailTaken(_) => (StatusCode::CONFLICT, "email_taken"),
            ApiError::AccountNotFound(_) => (StatusCode::NOT_FOUND, "account_not_found"),
            ApiError::InsufficientFunds => (StatusCode::UNPROCESSABLE_ENTITY, "insufficient_funds"),
            ApiError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            ApiError::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            ApiError::AdminOnly => (StatusCode::FORBIDDEN, "admin_only"),
            ApiError::IdempotencyKeyReused => {
                (StatusCode::UNPROCESSABLE_ENTITY, "idempotency_key_reused")
            }
            ApiError::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            ApiError::InvalidJson(rejection) => (rejection.status(), "invalid_json"),
            ApiError::InvalidPath(rejection) => (rejection.status(), "invalid_path"),
            ApiError::InvalidQuery(rejection) => (rejection.status(), "invalid_query"),
            ApiError::Validation(_) => (StatusCode::UNPROCESSABLE_ENTITY, "validation_failed"),
            ApiError::Database(_) | ApiError::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        if let ApiError::Database(err) = &self {
            tracing::error!(error = %err, "database error");
        }
        if let ApiError::Internal(reason) = &self {
            tracing::error!(reason = %reason, "internal error");
        }
        let message = self.to_string();
        let retry_after = match &self {
            ApiError::RateLimited(wait) => Some(retry_after_secs(wait)),
            _ => None,
        };
        let fields = match self {
            ApiError::Validation(fields) => fields,
            _ => Vec::new(),
        };
        let body = ErrorBody {
            code,
            message,
            fields,
        };
        let mut response = (status, Json(body)).into_response();
        if let Some(secs) = retry_after {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(secs));
        }
        response
    }
}

fn retry_after_secs(wait: &Duration) -> u64 {
    wait.as_secs_f64().ceil().max(1.0) as u64
}

#[derive(FromRequest)]
#[from_request(via(Json), rejection(ApiError))]
struct AppJson<T>(T);

#[derive(FromRequestParts)]
#[from_request(via(Path), rejection(ApiError))]
struct AppPath<T>(T);

#[derive(FromRequestParts)]
#[from_request(via(Query), rejection(ApiError))]
struct AppQuery<T>(T);

pub fn router<R: UserRepository, A: AccountRepository>(
    user_repo: R,
    account_repo: A,
    keys: JwtKeys,
    receipts: mpsc::Sender<Transfer>,
    limiter: RateLimiter,
    readiness: health::Readiness,
    live: live::Live,
) -> Router {
    let require_auth = middleware::from_fn_with_state(keys.clone(), auth::require_auth);
    let account_routes = Router::new()
        .route("/accounts", post(accounts::create_account::<A>))
        .route("/accounts/{id}", get(accounts::get_account::<A>))
        .route("/accounts/{id}/deposits", post(accounts::deposit::<A>))
        .route("/accounts/{id}/transfers", get(accounts::history::<A>))
        .route("/transfers", post(accounts::transfer::<A>))
        .route_layer(RateLimitLayer::new(limiter))
        .route_layer(require_auth.clone())
        .with_state(account_repo);
    let user_routes = Router::new()
        .route("/users", get(list_users::<R>))
        .route(
            "/users/{id}",
            get(get_user::<R>)
                .put(update_user::<R>)
                .delete(delete_user::<R>),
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
        .merge(ops_routes)
        .route("/metrics", get(|| async { metrics::METRICS.render() }))
        .route("/ws", get(live::connect))
        .route("/live", get(live::page))
        .merge(SwaggerUi::new("/docs").url("/openapi.json", docs::ApiDoc::openapi()))
        .layer(Extension(keys))
        .layer(Extension(receipts))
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

#[utoipa::path(
    get,
    path = "/users",
    tag = "users",
    params(ListParams),
    responses(
        (status = 200, description = "All users", body = Vec<User>),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "Admin role required", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
async fn list_users<R: UserRepository>(
    State(repo): State<R>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<User>>, ApiError> {
    let users = repo.list(params.name).await?;
    Ok(Json(users))
}

#[utoipa::path(
    get,
    path = "/users/{id}",
    tag = "users",
    params(("id" = i64, Path, description = "User id")),
    responses(
        (status = 200, description = "The user", body = User),
        (status = 404, description = "User not found", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
async fn get_user<R: UserRepository>(
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
) -> Result<Json<User>, ApiError> {
    let user = repo.find(id).await?;
    user.map(Json).ok_or(ApiError::UserNotFound(id))
}

#[utoipa::path(
    put,
    path = "/users/{id}",
    tag = "users",
    params(("id" = i64, Path, description = "User id")),
    request_body = UserInput,
    responses(
        (status = 200, description = "The updated user", body = User),
        (status = 404, description = "User not found", body = ErrorBody),
        (status = 422, description = "Invalid name or email", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
async fn update_user<R: UserRepository>(
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
    AppJson(input): AppJson<UserInput>,
) -> Result<Json<User>, ApiError> {
    let new_user = NewUser::try_from(input)?;
    let user = repo.update(id, new_user).await?;
    user.map(Json).ok_or(ApiError::UserNotFound(id))
}

#[utoipa::path(
    delete,
    path = "/users/{id}",
    tag = "users",
    params(("id" = i64, Path, description = "User id")),
    responses(
        (status = 204, description = "User deleted"),
        (status = 404, description = "User not found", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
async fn delete_user<R: UserRepository>(
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
) -> Result<StatusCode, ApiError> {
    if !repo.delete(id).await? {
        return Err(ApiError::UserNotFound(id));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use repository::in_memory::InMemoryUserRepository;

    #[tokio::test]
    async fn missing_user_is_not_found() {
        let repo = InMemoryUserRepository::default();
        let result = get_user(State(repo), AppPath(99)).await;
        assert!(matches!(result, Err(ApiError::UserNotFound(99))));
    }
}
