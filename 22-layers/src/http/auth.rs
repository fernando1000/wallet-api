use std::sync::LazyLock;

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::{
    Extension, Json,
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION, request::Parts},
    middleware::Next,
    response::Response,
};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode, get_current_timestamp,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::error::{ApiError, ErrorBody, FieldError};
use super::extract::AppJson;
use crate::app::repository::UserRepository;
use crate::domain::{Email, NewUser, Password, Role, User};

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

#[derive(Deserialize, ToSchema)]
pub struct RegisterInput {
    #[schema(example = "Alice")]
    name: String,
    #[schema(example = "alice@example.com")]
    email: String,
    #[schema(example = "correct horse battery")]
    password: String,
}

#[utoipa::path(
    post,
    path = "/auth/register",
    tag = "auth",
    request_body = RegisterInput,
    responses(
        (status = 201, description = "The new user", body = User),
        (status = 409, description = "Email already taken", body = ErrorBody),
        (status = 422, description = "Invalid name, email or password", body = ErrorBody),
    ),
)]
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
    role: Role,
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

    fn issue(&self, user_id: i64, role: Role) -> Result<String, ApiError> {
        let claims = Claims {
            sub: user_id.to_string(),
            role,
            exp: get_current_timestamp() + TOKEN_LIFETIME_SECS,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding).map_err(internal)
    }
}

#[derive(Deserialize, ToSchema)]
pub struct LoginInput {
    #[schema(example = "alice@example.com")]
    email: String,
    #[schema(example = "correct horse battery")]
    password: String,
}

#[derive(Serialize, ToSchema)]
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

#[utoipa::path(
    post,
    path = "/auth/login",
    tag = "auth",
    request_body = LoginInput,
    responses(
        (status = 200, description = "A token that lasts 15 minutes", body = TokenResponse),
        (status = 401, description = "Wrong email or password", body = ErrorBody),
    ),
)]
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
    let access_token = keys.issue(credentials.user_id, credentials.role)?;
    tracing::info!(user_id = credentials.user_id, "user logged in");
    Ok(Json(TokenResponse {
        access_token,
        token_type: "Bearer",
    }))
}

#[derive(Clone)]
pub(crate) struct AuthUser {
    pub id: i64,
    pub role: Role,
}

pub async fn require_auth(
    State(keys): State<JwtKeys>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let user = AuthUser::authenticate(&keys, request.headers())?;
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}

pub async fn require_admin(
    Extension(user): Extension<AuthUser>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if user.role != Role::Admin {
        return Err(ApiError::AdminOnly);
    }
    Ok(next.run(request).await)
}

impl<S: Send + Sync> FromRequestParts<S> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<AuthUser>()
            .cloned()
            .ok_or_else(|| internal("AuthUser extension is missing"))
    }
}

impl AuthUser {
    fn authenticate(keys: &JwtKeys, headers: &HeaderMap) -> Result<Self, ApiError> {
        let token = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?;
        Self::from_token(keys, token)
    }

    pub(crate) fn from_token(keys: &JwtKeys, token: &str) -> Result<Self, ApiError> {
        let claims = decode::<Claims>(token, &keys.decoding, &validation())
            .map_err(|_| ApiError::Unauthorized)?
            .claims;
        let id = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
        Ok(AuthUser {
            id,
            role: claims.role,
        })
    }
}

fn validation() -> Validation {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 5;
    validation
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_token(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let value = format!("Bearer {token}").parse().unwrap();
        headers.insert(AUTHORIZATION, value);
        headers
    }

    #[test]
    fn token_expired_seconds_ago_is_rejected() {
        let keys = JwtKeys::new(b"test secret").unwrap();
        let claims = Claims {
            sub: "1".into(),
            role: Role::User,
            exp: get_current_timestamp() - 10,
        };
        let token = encode(&Header::new(Algorithm::HS256), &claims, &keys.encoding).unwrap();
        let result = AuthUser::authenticate(&keys, &headers_with_token(&token));
        assert!(result.is_err());
    }

    #[test]
    fn tampered_token_is_rejected() {
        let keys = JwtKeys::new(b"test secret").unwrap();
        let token = keys.issue(1, Role::User).unwrap();
        let (header, rest) = token.split_once('.').unwrap();
        let tampered = format!("{header}.X{}", &rest[1..]);
        let result = AuthUser::authenticate(&keys, &headers_with_token(&tampered));
        assert!(result.is_err());
    }
}
