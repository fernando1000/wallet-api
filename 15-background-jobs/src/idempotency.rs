use axum::{extract::FromRequestParts, http::request::Parts};

use crate::{ApiError, FieldError};

pub(crate) struct IdempotencyKey(String);

impl TryFrom<&str> for IdempotencyKey {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let visible = value.bytes().all(|byte| byte.is_ascii_graphic());
        if value.is_empty() || value.len() > 255 || !visible {
            return Err("must be 1 to 255 visible characters".into());
        }
        Ok(Self(value.to_string()))
    }
}

impl IdempotencyKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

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
