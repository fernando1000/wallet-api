use serde::Serialize;
use utoipa::ToSchema;

use super::{Email, Role, UserName};
#[derive(Clone, Serialize, ToSchema)]
pub struct User {
    pub id: i64,
    pub name: UserName,
    pub email: Email,
}
pub struct NewUser {
    pub name: UserName,
    pub email: Email,
}
pub struct Credentials {
    pub user_id: i64,
    pub password_hash: String,
    pub role: Role,
}
