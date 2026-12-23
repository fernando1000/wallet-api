use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::Amount;
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct Account {
    pub id: i64,
    pub user_id: i64,
    pub balance_cents: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow, ToSchema)]
pub struct Transfer {
    pub id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    pub created_at: DateTime<Utc>,
}

pub struct NewTransfer {
    pub user_id: i64,
    pub(crate) key: IdempotencyKey,
    pub from: i64,
    pub to: i64,
    pub amount: Amount,
}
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
