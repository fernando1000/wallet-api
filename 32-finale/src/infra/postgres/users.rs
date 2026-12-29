use std::borrow::Cow;

use sqlx::PgPool;

use crate::app::repository::{RepoError, UserRepository};
use crate::domain::{Credentials, Email, NewUser, Role, User, UserName};

#[derive(Clone)]
pub struct PgUserRepository {
    pool: PgPool,
}

impl PgUserRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl UserRepository for PgUserRepository {
    async fn create(&self, new_user: NewUser) -> Result<User, RepoError> {
        let user = sqlx::query_as!(
            User,
            r#"INSERT INTO users (full_name, email) VALUES ($1, $2)
            RETURNING id, full_name AS "name: UserName", email AS "email: Email""#,
            new_user.name.as_str(),
            new_user.email.as_str()
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| email_taken(err, &new_user.email))?;
        Ok(user)
    }

    async fn list(&self, name: Option<String>) -> Result<Vec<User>, RepoError> {
        let pattern = name.as_deref().map(escape_like);
        let users = sqlx::query_as!(
            User,
            r#"SELECT id, full_name AS "name: UserName", email AS "email: Email" FROM users
            WHERE $1::text IS NULL OR full_name ILIKE '%' || $1 || '%'
            ORDER BY id"#,
            pattern.as_deref()
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(users)
    }

    async fn find(&self, id: i64) -> Result<Option<User>, RepoError> {
        let user = sqlx::query_as!(
            User,
            r#"SELECT id, full_name AS "name: UserName", email AS "email: Email" FROM users
            WHERE id = $1"#,
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(user)
    }

    async fn update(&self, id: i64, new_user: NewUser) -> Result<Option<User>, RepoError> {
        let user = sqlx::query_as!(
            User,
            r#"UPDATE users SET full_name = $1, email = $2 WHERE id = $3
            RETURNING id, full_name AS "name: UserName", email AS "email: Email""#,
            new_user.name.as_str(),
            new_user.email.as_str(),
            id
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| email_taken(err, &new_user.email))?;
        Ok(user)
    }

    async fn delete(&self, id: i64) -> Result<bool, RepoError> {
        let result = sqlx::query!("DELETE FROM users WHERE id = $1", id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn register(&self, new_user: NewUser, password_hash: String) -> Result<User, RepoError> {
        let user = sqlx::query_as!(
            User,
            r#"INSERT INTO users (full_name, email, password_hash) VALUES ($1, $2, $3)
            RETURNING id, full_name AS "name: UserName", email AS "email: Email""#,
            new_user.name.as_str(),
            new_user.email.as_str(),
            password_hash
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| email_taken(err, &new_user.email))?;
        Ok(user)
    }

    async fn find_credentials(&self, email: &Email) -> Result<Option<Credentials>, RepoError> {
        let credentials = sqlx::query_as!(
            Credentials,
            r#"SELECT id AS user_id, password_hash AS "password_hash!", role AS "role: Role"
            FROM users WHERE email = $1 AND password_hash IS NOT NULL"#,
            email.as_str()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(credentials)
    }
}

fn escape_like(input: &str) -> Cow<'_, str> {
    if !input.contains(['%', '_', '\\']) {
        return Cow::Borrowed(input);
    }
    let mut escaped = String::with_capacity(input.len() + 4);
    for c in input.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    Cow::Owned(escaped)
}

fn email_taken(err: sqlx::Error, email: &Email) -> RepoError {
    match err {
        sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
            RepoError::EmailTaken(email.as_str().to_string())
        }
        other => RepoError::from(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_search_is_borrowed() {
        assert!(matches!(escape_like("alice"), Cow::Borrowed("alice")));
    }

    #[test]
    fn wildcards_are_escaped() {
        assert_eq!(escape_like("50%_"), "50\\%\\_");
    }
}
