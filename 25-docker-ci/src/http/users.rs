use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use super::error::{ApiError, ErrorBody, FieldError};
use super::extract::{AppJson, AppPath};
use crate::app::repository::UserRepository;
use crate::domain::{Email, NewUser, User, UserName};

#[derive(Deserialize, ToSchema)]
pub(super) struct UserInput {
    name: String,
    email: String,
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
pub(super) struct ListParams {
    /// Only users whose name contains this text
    name: Option<String>,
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
pub(super) async fn list_users<R: UserRepository>(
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
pub(super) async fn get_user<R: UserRepository>(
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
pub(super) async fn update_user<R: UserRepository>(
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
pub(super) async fn delete_user<R: UserRepository>(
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
    use crate::infra::memory::InMemoryUserRepository;

    #[tokio::test]
    async fn missing_user_is_not_found() {
        let repo = InMemoryUserRepository::default();
        let result = get_user(State(repo), AppPath(99)).await;
        assert!(matches!(result, Err(ApiError::UserNotFound(99))));
    }
}
