use std::time::Duration;

use axum::{
    Json,
    extract::rejection::{JsonRejection, PathRejection, QueryRejection},
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::ToSchema;

use crate::app::accounts::AppError;
use crate::app::proofs::{MAX_PROOF_BYTES, ProofError};
use crate::app::repository::RepoError;

#[derive(Debug, Serialize, ToSchema)]
pub struct FieldError {
    pub field: &'static str,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("user {0} not found")]
    UserNotFound(i64),
    #[error("email {0} is already taken")]
    EmailTaken(String),
    #[error("account {0} not found")]
    AccountNotFound(i64),
    #[error("transfer {0} not found")]
    TransferNotFound(i64),
    #[error("transfer {0} has no proof of payment")]
    ProofNotFound(i64),
    #[error("the file is larger than {MAX_PROOF_BYTES} bytes")]
    ProofTooLarge,
    #[error("the file is not a PDF")]
    NotPdf,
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
pub(crate) struct ErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<FieldError>,
}

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        match err {
            AppError::AccountNotFound(id) => ApiError::AccountNotFound(id),
            AppError::Forbidden => ApiError::Forbidden,
            AppError::KeyReused => ApiError::IdempotencyKeyReused,
            AppError::Invalid { field, message } => {
                ApiError::Validation(vec![FieldError { field, message }])
            }
            AppError::TransferNotFound(id) => ApiError::TransferNotFound(id),
            AppError::ProofNotFound(id) => ApiError::ProofNotFound(id),
            AppError::Proof(ProofError::TooLarge) => ApiError::ProofTooLarge,
            AppError::Proof(ProofError::NotPdf) => ApiError::NotPdf,
            AppError::Proof(ProofError::Io(err)) => ApiError::Internal(err.to_string()),
            AppError::Repo(err) => err.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            ApiError::UserNotFound(_) => (StatusCode::NOT_FOUND, "user_not_found"),
            ApiError::EmailTaken(_) => (StatusCode::CONFLICT, "email_taken"),
            ApiError::AccountNotFound(_) => (StatusCode::NOT_FOUND, "account_not_found"),
            ApiError::TransferNotFound(_) => (StatusCode::NOT_FOUND, "transfer_not_found"),
            ApiError::ProofNotFound(_) => (StatusCode::NOT_FOUND, "proof_not_found"),
            ApiError::ProofTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "proof_too_large"),
            ApiError::NotPdf => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "not_pdf"),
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
