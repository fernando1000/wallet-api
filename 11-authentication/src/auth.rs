use std::sync::LazyLock;

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::{
    Extension, Json,
    extract::{FromRequestParts, State},
    http::{StatusCode, header::AUTHORIZATION, request::Parts},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode, get_current_timestamp,
};
use serde::{Deserialize, Serialize};

use crate::domain::{Email, Password};
use crate::repository::UserRepository;
use crate::{ApiError, AppJson, FieldError, NewUser, User};

pub async fn hash_password(password: Password) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_str().as_bytes())
            .map(|hash| hash.to_string())
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

pub async fn verify_password(password: Password, hash: String) -> Result<bool, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .verify_password(password.as_str().as_bytes(), hash.as_str())
            .is_ok()
    })
    .await
    .map_err(internal)
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

#[derive(Deserialize)]
pub struct RegisterInput {
    name: String,
    email: String,
    password: String,
}

pub async fn register<R: UserRepository>(
    State(repo): State<R>,
    AppJson(input): AppJson<RegisterInput>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    let mut errors = Vec::new();
    let name = parse_field("name", input.name, &mut errors);
    let email = parse_field("email", input.email, &mut errors);
    let password = parse_field("password", input.password, &mut errors);
    let (Some(name), Some(email), Some(password)) = (name, email, password) else {
        return Err(ApiError::Validation(errors));
    };
    let hash = hash_password(password).await?;
    let user = repo.register(NewUser { name, email }, hash).await?;
    tracing::info!(user_id = user.id, "user registered");
    Ok((StatusCode::CREATED, Json(user)))
}

fn parse_field<T>(field: &'static str, value: String, errors: &mut Vec<FieldError>) -> Option<T>
where
    T: TryFrom<String, Error = String>,
{
    T::try_from(value)
        .map_err(|message| errors.push(FieldError { field, message }))
        .ok()
}

const TOKEN_LIFETIME_SECS: u64 = 15 * 60;

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: u64,
}

#[derive(Clone)]
pub struct JwtKeys {
    encoding: EncodingKey,
    decoding: DecodingKey,
}

impl JwtKeys {
    pub fn new(secret: &[u8]) -> jsonwebtoken::errors::Result<Self> {
        Ok(Self {
            encoding: EncodingKey::from_secret(secret)?,
            decoding: DecodingKey::from_secret(secret)?,
        })
    }

    fn issue(&self, user_id: i64) -> Result<String, ApiError> {
        let claims = Claims {
            sub: user_id.to_string(),
            exp: get_current_timestamp() + TOKEN_LIFETIME_SECS,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding).map_err(internal)
    }
}

#[derive(Deserialize)]
pub struct LoginInput {
    email: String,
    password: String,
}

#[derive(Serialize)]
pub struct TokenResponse {
    access_token: String,
    token_type: &'static str,
}

static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    Argon2::default()
        .hash_password(b"dummy password")
        .map(|hash| hash.to_string())
        .unwrap_or_default()
});

pub async fn login<R: UserRepository>(
    Extension(keys): Extension<JwtKeys>,
    State(repo): State<R>,
    AppJson(input): AppJson<LoginInput>,
) -> Result<Json<TokenResponse>, ApiError> {
    let (Ok(email), Ok(password)) = (
        Email::try_from(input.email),
        Password::try_from(input.password),
    ) else {
        return Err(ApiError::InvalidCredentials);
    };
    let Some(credentials) = repo.find_credentials(&email).await? else {
        verify_password(password, DUMMY_HASH.clone()).await?;
        return Err(ApiError::InvalidCredentials);
    };
    if !verify_password(password, credentials.password_hash).await? {
        return Err(ApiError::InvalidCredentials);
    }
    let access_token = keys.issue(credentials.user_id)?;
    tracing::info!(user_id = credentials.user_id, "user logged in");
    Ok(Json(TokenResponse {
        access_token,
        token_type: "Bearer",
    }))
}

pub(crate) struct AuthUser {
    pub id: i64,
}

impl<S: Send + Sync> FromRequestParts<S> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let keys = parts
            .extensions
            .get::<JwtKeys>()
            .ok_or_else(|| internal("JwtKeys extension is missing"))?;
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?;
        let claims = decode::<Claims>(token, &keys.decoding, &validation())
            .map_err(|_| ApiError::Unauthorized)?
            .claims;
        let id = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
        Ok(AuthUser { id })
    }
}

fn validation() -> Validation {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 5;
    validation
}

#[cfg(test)]
mod tests {
    use axum::http::Request;

    use super::*;

    fn parts_with_token(keys: &JwtKeys, token: &str) -> Parts {
        let request = Request::builder()
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .body(())
            .unwrap();
        let (mut parts, ()) = request.into_parts();
        parts.extensions.insert(keys.clone());
        parts
    }

    #[tokio::test]
    async fn token_expired_seconds_ago_is_rejected() {
        let keys = JwtKeys::new(b"test secret").unwrap();
        let claims = Claims {
            sub: "1".into(),
            exp: get_current_timestamp() - 10,
        };
        let token = encode(&Header::new(Algorithm::HS256), &claims, &keys.encoding).unwrap();
        let mut parts = parts_with_token(&keys, &token);
        let result = AuthUser::from_request_parts(&mut parts, &()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn tampered_token_is_rejected() {
        let keys = JwtKeys::new(b"test secret").unwrap();
        let token = keys.issue(1).unwrap();
        let (header, rest) = token.split_once('.').unwrap();
        let tampered = format!("{header}.X{}", &rest[1..]);
        let mut parts = parts_with_token(&keys, &tampered);
        let result = AuthUser::from_request_parts(&mut parts, &()).await;
        assert!(result.is_err());
    }
}
