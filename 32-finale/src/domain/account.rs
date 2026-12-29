use std::fmt::Write;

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

impl Transfer {
    pub const CSV_HEADER: &str = "id,from_account,to_account,amount_cents,created_at\n";

    pub fn csv_line(&self) -> String {
        format!(
            "{},{},{},{},{}\n",
            self.id,
            self.from_account,
            self.to_account,
            self.amount_cents,
            self.created_at.to_rfc3339()
        )
    }

    pub fn write_csv(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "{},{},{},{},{}",
            self.id,
            self.from_account,
            self.to_account,
            self.amount_cents,
            self.created_at.to_rfc3339()
        );
    }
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

#[cfg(test)]
mod csv_tests {
    use super::Transfer;
    use chrono::Utc;

    #[test]
    fn write_csv_matches_csv_line() {
        let transfer = Transfer {
            id: 7,
            from_account: 1,
            to_account: 2,
            amount_cents: 2_500,
            created_at: Utc::now(),
        };
        let mut out = String::new();
        transfer.write_csv(&mut out);
        assert_eq!(out, transfer.csv_line());
    }
}
