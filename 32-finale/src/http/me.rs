//! GET /me (lesson 32): who is signed in, and their accounts.
//! The token only carries the user id and the role, so the front asks for the rest here.

use axum::{Json, extract::State};
use serde::Serialize;
use utoipa::ToSchema;

use super::auth::AuthUser;
use super::error::{ApiError, ErrorBody};
use crate::app::repository::{AccountRepository, UserRepository};
use crate::domain::{Account, Role, User};

#[derive(Serialize, ToSchema)]
pub(super) struct Me {
    #[serde(flatten)]
    user: User,
    role: Role,
    accounts: Vec<Account>,
}

/// The signed-in user, their role and their accounts
#[utoipa::path(
    get,
    path = "/me",
    tag = "auth",
    responses(
        (status = 200, description = "The signed-in user", body = Me),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ),
    security(("bearer" = []))
)]
pub(super) async fn me<R: UserRepository, A: AccountRepository>(
    user: AuthUser,
    State((users, accounts)): State<(R, A)>,
) -> Result<Json<Me>, ApiError> {
    let found = users.find(user.id).await?.ok_or(ApiError::Unauthorized)?;
    let owned = accounts.accounts_of(user.id).await?;
    Ok(Json(Me {
        user: found,
        role: user.role,
        accounts: owned,
    }))
}
