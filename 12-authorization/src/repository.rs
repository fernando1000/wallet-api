use sqlx::PgPool;

use crate::accounts::{Account, NewTransfer, Transfer};
use crate::domain::{Amount, Email, Role, UserName};
use crate::{NewUser, User};

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("email {0} is already taken")]
    EmailTaken(String),
    #[error("user {0} not found")]
    UserNotFound(i64),
    #[error("account {0} not found")]
    AccountNotFound(i64),
    #[error("insufficient funds")]
    InsufficientFunds,
    #[error("database error")]
    Database(#[from] sqlx::Error),
}

pub struct Credentials {
    pub user_id: i64,
    pub password_hash: String,
    pub role: Role,
}

pub trait UserRepository: Clone + Send + Sync + 'static {
    fn create(&self, new_user: NewUser) -> impl Future<Output = Result<User, RepoError>> + Send;
    fn list(
        &self,
        name: Option<String>,
    ) -> impl Future<Output = Result<Vec<User>, RepoError>> + Send;
    fn find(&self, id: i64) -> impl Future<Output = Result<Option<User>, RepoError>> + Send;
    fn update(
        &self,
        id: i64,
        new_user: NewUser,
    ) -> impl Future<Output = Result<Option<User>, RepoError>> + Send;
    fn delete(&self, id: i64) -> impl Future<Output = Result<bool, RepoError>> + Send;
    fn register(
        &self,
        new_user: NewUser,
        password_hash: String,
    ) -> impl Future<Output = Result<User, RepoError>> + Send;
    fn find_credentials(
        &self,
        email: &Email,
    ) -> impl Future<Output = Result<Option<Credentials>, RepoError>> + Send;
}

pub trait AccountRepository: Clone + Send + Sync + 'static {
    fn create_account(
        &self,
        user_id: i64,
    ) -> impl Future<Output = Result<Account, RepoError>> + Send;
    fn find_account(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<Option<Account>, RepoError>> + Send;
    fn deposit(
        &self,
        id: i64,
        amount: Amount,
    ) -> impl Future<Output = Result<Option<Account>, RepoError>> + Send;
    fn transfer(
        &self,
        new_transfer: NewTransfer,
    ) -> impl Future<Output = Result<Transfer, RepoError>> + Send;
}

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
            r#"INSERT INTO users (name, email) VALUES ($1, $2)
            RETURNING id, name AS "name: UserName", email AS "email: Email""#,
            new_user.name.as_str(),
            new_user.email.as_str()
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| email_taken(err, &new_user.email))?;
        Ok(user)
    }

    async fn list(&self, name: Option<String>) -> Result<Vec<User>, RepoError> {
        let users = sqlx::query_as!(
            User,
            r#"SELECT id, name AS "name: UserName", email AS "email: Email" FROM users
            WHERE $1::text IS NULL OR name ILIKE '%' || $1 || '%'
            ORDER BY id"#,
            name
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(users)
    }

    async fn find(&self, id: i64) -> Result<Option<User>, RepoError> {
        let user = sqlx::query_as!(
            User,
            r#"SELECT id, name AS "name: UserName", email AS "email: Email" FROM users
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
            r#"UPDATE users SET name = $1, email = $2 WHERE id = $3
            RETURNING id, name AS "name: UserName", email AS "email: Email""#,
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
            r#"INSERT INTO users (name, email, password_hash) VALUES ($1, $2, $3)
            RETURNING id, name AS "name: UserName", email AS "email: Email""#,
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

fn email_taken(err: sqlx::Error, email: &Email) -> RepoError {
    match err {
        sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
            RepoError::EmailTaken(email.as_str().to_string())
        }
        other => RepoError::from(other),
    }
}

#[derive(Clone)]
pub struct PgAccountRepository {
    pool: PgPool,
}

impl PgAccountRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl AccountRepository for PgAccountRepository {
    async fn create_account(&self, user_id: i64) -> Result<Account, RepoError> {
        let account = sqlx::query_as!(
            Account,
            "INSERT INTO accounts (user_id) VALUES ($1) RETURNING id, user_id, balance_cents",
            user_id
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| user_missing(err, user_id))?;
        Ok(account)
    }

    async fn find_account(&self, id: i64) -> Result<Option<Account>, RepoError> {
        let account = sqlx::query_as!(
            Account,
            "SELECT id, user_id, balance_cents FROM accounts WHERE id = $1",
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(account)
    }

    async fn deposit(&self, id: i64, amount: Amount) -> Result<Option<Account>, RepoError> {
        let account = sqlx::query_as!(
            Account,
            "UPDATE accounts SET balance_cents = balance_cents + $1 WHERE id = $2
            RETURNING id, user_id, balance_cents",
            amount.cents(),
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(account)
    }

    async fn transfer(&self, new_transfer: NewTransfer) -> Result<Transfer, RepoError> {
        let NewTransfer { from, to, amount } = new_transfer;
        let mut tx = self.pool.begin().await?;
        let accounts = sqlx::query!(
            "SELECT id, balance_cents FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE",
            from,
            to
        )
        .fetch_all(&mut *tx)
        .await?;
        let sender = accounts
            .iter()
            .find(|account| account.id == from)
            .ok_or(RepoError::AccountNotFound(from))?;
        if !accounts.iter().any(|account| account.id == to) {
            return Err(RepoError::AccountNotFound(to));
        }
        if sender.balance_cents < amount.cents() {
            return Err(RepoError::InsufficientFunds);
        }
        sqlx::query!(
            "UPDATE accounts SET balance_cents = balance_cents - $1 WHERE id = $2",
            amount.cents(),
            from
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "UPDATE accounts SET balance_cents = balance_cents + $1 WHERE id = $2",
            amount.cents(),
            to
        )
        .execute(&mut *tx)
        .await?;
        let transfer = sqlx::query_as!(
            Transfer,
            "INSERT INTO transfers (from_account, to_account, amount_cents) VALUES ($1, $2, $3)
            RETURNING id, from_account, to_account, amount_cents",
            from,
            to,
            amount.cents()
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(transfer)
    }
}

fn user_missing(err: sqlx::Error, user_id: i64) -> RepoError {
    match err {
        sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
            RepoError::UserNotFound(user_id)
        }
        other => RepoError::from(other),
    }
}

#[cfg(test)]
pub mod in_memory {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::Duration;

    use super::*;

    #[derive(Clone, Default)]
    pub struct InMemoryUserRepository {
        users: Arc<Mutex<Vec<User>>>,
        passwords: Arc<Mutex<HashMap<i64, String>>>,
    }

    impl UserRepository for InMemoryUserRepository {
        async fn create(&self, new_user: NewUser) -> Result<User, RepoError> {
            let mut users = self.users.lock().unwrap();
            if users.iter().any(|user| user.email == new_user.email) {
                return Err(RepoError::EmailTaken(new_user.email.as_str().to_string()));
            }
            let id = users.last().map_or(1, |user| user.id + 1);
            let user = User {
                id,
                name: new_user.name,
                email: new_user.email,
            };
            users.push(user.clone());
            Ok(user)
        }

        async fn list(&self, name: Option<String>) -> Result<Vec<User>, RepoError> {
            let users = self.users.lock().unwrap();
            let name = name.map(|name| name.to_lowercase());
            Ok(users
                .iter()
                .filter(|user| {
                    name.as_ref()
                        .is_none_or(|name| user.name.as_str().to_lowercase().contains(name))
                })
                .cloned()
                .collect())
        }

        async fn find(&self, id: i64) -> Result<Option<User>, RepoError> {
            let users = self.users.lock().unwrap();
            Ok(users.iter().find(|user| user.id == id).cloned())
        }

        async fn update(&self, id: i64, new_user: NewUser) -> Result<Option<User>, RepoError> {
            let mut users = self.users.lock().unwrap();
            if users
                .iter()
                .any(|user| user.id != id && user.email == new_user.email)
            {
                return Err(RepoError::EmailTaken(new_user.email.as_str().to_string()));
            }
            let Some(user) = users.iter_mut().find(|user| user.id == id) else {
                return Ok(None);
            };
            user.name = new_user.name;
            user.email = new_user.email;
            Ok(Some(user.clone()))
        }

        async fn delete(&self, id: i64) -> Result<bool, RepoError> {
            let mut users = self.users.lock().unwrap();
            let before = users.len();
            users.retain(|user| user.id != id);
            Ok(users.len() < before)
        }

        async fn register(
            &self,
            new_user: NewUser,
            password_hash: String,
        ) -> Result<User, RepoError> {
            let user = self.create(new_user).await?;
            let mut passwords = self.passwords.lock().unwrap();
            passwords.insert(user.id, password_hash);
            Ok(user)
        }

        async fn find_credentials(&self, email: &Email) -> Result<Option<Credentials>, RepoError> {
            let users = self.users.lock().unwrap();
            let passwords = self.passwords.lock().unwrap();
            let credentials = users
                .iter()
                .find(|user| &user.email == email)
                .and_then(|user| {
                    let password_hash = passwords.get(&user.id)?.clone();
                    Some(Credentials {
                        user_id: user.id,
                        password_hash,
                        role: Role::User,
                    })
                });
            Ok(credentials)
        }
    }

    #[derive(Default)]
    struct Ledger {
        accounts: Vec<Account>,
        transfers: Vec<Transfer>,
    }

    impl Ledger {
        fn sender_balance(&self, from: i64, to: i64) -> Result<i64, RepoError> {
            let sender = self
                .accounts
                .iter()
                .find(|account| account.id == from)
                .ok_or(RepoError::AccountNotFound(from))?;
            if !self.accounts.iter().any(|account| account.id == to) {
                return Err(RepoError::AccountNotFound(to));
            }
            Ok(sender.balance_cents)
        }

        fn move_money(&mut self, from: i64, to: i64, cents: i64) -> Transfer {
            for account in &mut self.accounts {
                if account.id == from {
                    account.balance_cents -= cents;
                } else if account.id == to {
                    account.balance_cents += cents;
                }
            }
            let id = self.transfers.last().map_or(1, |transfer| transfer.id + 1);
            let transfer = Transfer {
                id,
                from_account: from,
                to_account: to,
                amount_cents: cents,
            };
            self.transfers.push(transfer.clone());
            transfer
        }
    }

    #[derive(Clone, Default)]
    pub struct InMemoryAccountRepository {
        ledger: Arc<RwLock<Ledger>>,
    }

    async fn round_trip() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    impl AccountRepository for InMemoryAccountRepository {
        async fn create_account(&self, user_id: i64) -> Result<Account, RepoError> {
            let mut ledger = self.ledger.write().unwrap();
            let id = ledger.accounts.last().map_or(1, |account| account.id + 1);
            let account = Account {
                id,
                user_id,
                balance_cents: 0,
            };
            ledger.accounts.push(account.clone());
            Ok(account)
        }

        async fn find_account(&self, id: i64) -> Result<Option<Account>, RepoError> {
            let ledger = self.ledger.read().unwrap();
            let account = ledger.accounts.iter().find(|account| account.id == id);
            Ok(account.cloned())
        }

        async fn deposit(&self, id: i64, amount: Amount) -> Result<Option<Account>, RepoError> {
            let mut ledger = self.ledger.write().unwrap();
            let Some(account) = ledger.accounts.iter_mut().find(|account| account.id == id) else {
                return Ok(None);
            };
            account.balance_cents += amount.cents();
            Ok(Some(account.clone()))
        }

        async fn transfer(&self, new_transfer: NewTransfer) -> Result<Transfer, RepoError> {
            let NewTransfer { from, to, amount } = new_transfer;
            round_trip().await;
            let mut ledger = self.ledger.write().unwrap();
            let balance = ledger.sender_balance(from, to)?;
            if balance < amount.cents() {
                return Err(RepoError::InsufficientFunds);
            }
            Ok(ledger.move_money(from, to, amount.cents()))
        }
    }
}
