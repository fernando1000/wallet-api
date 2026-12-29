use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::ValidateEmail;

#[derive(Clone, Debug, PartialEq, Serialize, sqlx::Type, ToSchema)]
#[sqlx(transparent)]
#[schema(example = "Alice")]
pub struct UserName(String);

impl TryFrom<String> for UserName {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let name = value.trim();
        if name.is_empty() {
            return Err("cannot be empty".into());
        }
        if name.chars().count() > 50 {
            return Err("must be at most 50 characters".into());
        }
        Ok(Self(name.to_string()))
    }
}

impl UserName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, sqlx::Type, ToSchema)]
#[sqlx(transparent)]
#[schema(example = "alice@example.com")]
pub struct Email(String);

impl TryFrom<String> for Email {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let email = value.trim().to_lowercase();
        if !email.validate_email() {
            return Err("must be a valid email".into());
        }
        Ok(Self(email))
    }
}

impl Email {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub struct Password(String);

impl TryFrom<String> for Password {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.chars().count() < 8 {
            return Err("must be at least 8 characters".into());
        }
        Ok(Self(value))
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}

impl Password {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Amount(i64);

impl TryFrom<i64> for Amount {
    type Error = String;

    fn try_from(cents: i64) -> Result<Self, Self::Error> {
        if cents <= 0 {
            return Err("must be greater than zero".into());
        }
        Ok(Self(cents))
    }
}

impl Amount {
    pub fn cents(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Role {
    User,
    Admin,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_amount_is_rejected() {
        assert!(Amount::try_from(0).is_err());
        assert!(Amount::try_from(-500).is_err());
    }

    #[test]
    fn amount_keeps_exact_cents() {
        assert_eq!(Amount::try_from(1050).unwrap().cents(), 1050);
    }
}
