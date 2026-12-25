use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Path, Query},
    http::request::Parts,
};

use super::error::{ApiError, FieldError};
use crate::domain::IdempotencyKey;

#[derive(FromRequest)]
#[from_request(via(Json), rejection(ApiError))]
pub(crate) struct AppJson<T>(pub(crate) T);

#[derive(FromRequestParts)]
#[from_request(via(Path), rejection(ApiError))]
pub(crate) struct AppPath<T>(pub(crate) T);

#[derive(FromRequestParts)]
#[from_request(via(Query), rejection(ApiError))]
pub(crate) struct AppQuery<T>(pub(crate) T);

impl<S: Send + Sync> FromRequestParts<S> for IdempotencyKey {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(value) = parts.headers.get("idempotency-key") else {
            return Err(invalid_key("is required".into()));
        };
        let value = value.to_str().unwrap_or_default();
        IdempotencyKey::try_from(value).map_err(invalid_key)
    }
}

fn invalid_key(message: String) -> ApiError {
    ApiError::Validation(vec![FieldError {
        field: "Idempotency-Key",
        message,
    }])
}
