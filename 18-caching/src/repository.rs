use std::borrow::Cow;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::accounts::{Account, NewTransfer, Transfer};
use crate::domain::{Amount, Email, Role, UserName};
use crate::pagination::{Direction, HistoryQuery, Order};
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

pub enum TransferOutcome {
    Created(Transfer),
    Replayed(Transfer),
    KeyReused,
}

fn replay(saved: Transfer, from: i64, to: i64, cents: i64) -> TransferOutcome {
    let same_request =
        saved.from_account == from && saved.to_account == to && saved.amount_cents == cents;
    if same_request {
        TransferOutcome::Replayed(saved)
    } else {
        TransferOutcome::KeyReused
    }
}

#[derive(Clone)]
pub struct OutboxEvent {
    pub id: i64,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
}

pub enum DeliveryOutcome {
    Delivered,
    Retry { at: DateTime<Utc>, error: String },
    GaveUp { error: String },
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
    ) -> impl Future<Output = Result<TransferOutcome, RepoError>> + Send;
    fn history(
        &self,
        query: HistoryQuery,
    ) -> impl Future<Output = Result<Vec<Transfer>, RepoError>> + Send;
    fn delete_expired_keys(
        &self,
        older_than: DateTime<Utc>,
    ) -> impl Future<Output = Result<u64, RepoError>> + Send;
    fn due_webhooks(
        &self,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<OutboxEvent>, RepoError>> + Send;
    fn record_delivery(
        &self,
        id: i64,
        outcome: DeliveryOutcome,
    ) -> impl Future<Output = Result<(), RepoError>> + Send;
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
        let pattern = name.as_deref().map(escape_like);
        let users = sqlx::query_as!(
            User,
            r#"SELECT id, name AS "name: UserName", email AS "email: Email" FROM users
            WHERE $1::text IS NULL OR name ILIKE '%' || $1 || '%'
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

    async fn transfer(&self, new_transfer: NewTransfer) -> Result<TransferOutcome, RepoError> {
        let NewTransfer {
            user_id,
            key,
            from,
            to,
            amount,
        } = new_transfer;
        let mut tx = self.pool.begin().await?;
        let claimed = sqlx::query!(
            "INSERT INTO idempotency_keys (user_id, key) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            user_id,
            key.as_str()
        )
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            let saved = sqlx::query_as!(
                Transfer,
                "SELECT t.id, t.from_account, t.to_account, t.amount_cents, t.created_at
                FROM idempotency_keys k JOIN transfers t ON t.id = k.transfer_id
                WHERE k.user_id = $1 AND k.key = $2",
                user_id,
                key.as_str()
            )
            .fetch_one(&mut *tx)
            .await?;
            return Ok(replay(saved, from, to, amount.cents()));
        }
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
            RETURNING id, from_account, to_account, amount_cents, created_at",
            from,
            to,
            amount.cents()
        )
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query!(
            "INSERT INTO webhook_outbox (event_type, payload) VALUES ('transfer.created', $1)",
            sqlx::types::Json(&transfer) as _
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "UPDATE idempotency_keys SET transfer_id = $3 WHERE user_id = $1 AND key = $2",
            user_id,
            key.as_str(),
            transfer.id
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(TransferOutcome::Created(transfer))
    }

    async fn history(&self, query: HistoryQuery) -> Result<Vec<Transfer>, RepoError> {
        let mut builder = history_query(&query);
        let rows = builder
            .build_query_as::<Transfer>()
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    async fn delete_expired_keys(&self, older_than: DateTime<Utc>) -> Result<u64, RepoError> {
        let deleted = sqlx::query!(
            "DELETE FROM idempotency_keys WHERE created_at < $1",
            older_than
        )
        .execute(&self.pool)
        .await?;
        Ok(deleted.rows_affected())
    }

    async fn due_webhooks(&self, limit: i64) -> Result<Vec<OutboxEvent>, RepoError> {
        let events = sqlx::query_as!(
            OutboxEvent,
            "SELECT id, event_type, payload, attempts FROM webhook_outbox
            WHERE delivered_at IS NULL AND failed_at IS NULL AND next_attempt_at <= now()
            ORDER BY id LIMIT $1",
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(events)
    }

    async fn record_delivery(&self, id: i64, outcome: DeliveryOutcome) -> Result<(), RepoError> {
        let query = match outcome {
            DeliveryOutcome::Delivered => sqlx::query!(
                "UPDATE webhook_outbox SET attempts = attempts + 1, delivered_at = now()
                WHERE id = $1",
                id
            ),
            DeliveryOutcome::Retry { at, error } => sqlx::query!(
                "UPDATE webhook_outbox SET attempts = attempts + 1, next_attempt_at = $2,
                last_error = $3 WHERE id = $1",
                id,
                at,
                error
            ),
            DeliveryOutcome::GaveUp { error } => sqlx::query!(
                "UPDATE webhook_outbox SET attempts = attempts + 1, failed_at = now(),
                last_error = $2 WHERE id = $1",
                id,
                error
            ),
        };
        query.execute(&self.pool).await?;
        Ok(())
    }
}

fn history_query(query: &HistoryQuery) -> QueryBuilder<Postgres> {
    let sides: &[&str] = match query.direction {
        None => &["from_account", "to_account"],
        Some(Direction::Out) => &["from_account"],
        Some(Direction::In) => &["to_account"],
    };
    let (operator, order_by) = match query.order {
        Order::Newest => (" < ", " ORDER BY created_at DESC, id DESC"),
        Order::Oldest => (" > ", " ORDER BY created_at ASC, id ASC"),
    };
    let mut builder = QueryBuilder::new("SELECT * FROM (");
    for (i, side) in sides.iter().enumerate() {
        if i > 0 {
            builder.push(" UNION ALL ");
        }
        builder.push("(SELECT id, from_account, to_account, amount_cents, created_at");
        builder.push(" FROM transfers WHERE ").push(*side);
        builder.push(" = ").push_bind(query.account_id);
        if let Some(min_cents) = query.min_cents {
            builder.push(" AND amount_cents >= ").push_bind(min_cents);
        }
        if let Some(cursor) = &query.cursor {
            builder.push(" AND (created_at, id)").push(operator);
            builder.push("(").push_bind(cursor.created_at);
            builder.push(", ").push_bind(cursor.id).push(")");
        }
        builder.push(order_by);
        builder.push(" LIMIT ").push_bind(query.limit + 1).push(")");
    }
    builder.push(") AS history").push(order_by);
    builder.push(" LIMIT ").push_bind(query.limit + 1);
    builder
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

    use chrono::Utc;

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
        keys: HashMap<(i64, String), (i64, DateTime<Utc>)>,
        outbox: Vec<OutboxRow>,
    }

    #[derive(Clone)]
    pub struct OutboxRow {
        pub event: OutboxEvent,
        pub next_attempt_at: DateTime<Utc>,
        pub delivered: bool,
        pub failed: bool,
        pub last_error: Option<String>,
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
                created_at: Utc::now(),
            };
            self.transfers.push(transfer.clone());
            transfer
        }

        fn record_event(&mut self, transfer: &Transfer) {
            let event = OutboxEvent {
                id: self.outbox.len() as i64 + 1,
                event_type: "transfer.created".to_string(),
                payload: serde_json::to_value(transfer).unwrap(),
                attempts: 0,
            };
            self.outbox.push(OutboxRow {
                event,
                next_attempt_at: Utc::now(),
                delivered: false,
                failed: false,
                last_error: None,
            });
        }
    }

    #[derive(Clone, Default)]
    pub struct InMemoryAccountRepository {
        ledger: Arc<RwLock<Ledger>>,
    }

    impl InMemoryAccountRepository {
        pub fn outbox(&self) -> Vec<OutboxRow> {
            self.ledger.read().unwrap().outbox.clone()
        }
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

        async fn transfer(&self, new_transfer: NewTransfer) -> Result<TransferOutcome, RepoError> {
            let NewTransfer {
                user_id,
                key,
                from,
                to,
                amount,
            } = new_transfer;
            round_trip().await;
            let mut ledger = self.ledger.write().unwrap();
            let key = (user_id, key.as_str().to_string());
            let saved = ledger
                .keys
                .get(&key)
                .and_then(|(id, _)| ledger.transfers.iter().find(|transfer| transfer.id == *id));
            if let Some(transfer) = saved {
                return Ok(replay(transfer.clone(), from, to, amount.cents()));
            }
            let balance = ledger.sender_balance(from, to)?;
            if balance < amount.cents() {
                return Err(RepoError::InsufficientFunds);
            }
            let transfer = ledger.move_money(from, to, amount.cents());
            ledger.record_event(&transfer);
            ledger.keys.insert(key, (transfer.id, Utc::now()));
            Ok(TransferOutcome::Created(transfer))
        }

        async fn history(&self, query: HistoryQuery) -> Result<Vec<Transfer>, RepoError> {
            let ledger = self.ledger.read().unwrap();
            let id = query.account_id;
            let mut rows: Vec<Transfer> = ledger
                .transfers
                .iter()
                .filter(|transfer| transfer.from_account == id || transfer.to_account == id)
                .filter(|transfer| match query.direction {
                    None => true,
                    Some(Direction::Out) => transfer.from_account == id,
                    Some(Direction::In) => transfer.to_account == id,
                })
                .filter(|transfer| {
                    query
                        .min_cents
                        .is_none_or(|min| transfer.amount_cents >= min)
                })
                .filter(|transfer| match (&query.cursor, query.order) {
                    (None, _) => true,
                    (Some(cursor), Order::Newest) => {
                        (transfer.created_at, transfer.id) < (cursor.created_at, cursor.id)
                    }
                    (Some(cursor), Order::Oldest) => {
                        (transfer.created_at, transfer.id) > (cursor.created_at, cursor.id)
                    }
                })
                .cloned()
                .collect();
            if query.order == Order::Newest {
                rows.reverse();
            }
            rows.truncate(query.limit as usize + 1);
            Ok(rows)
        }

        async fn delete_expired_keys(&self, older_than: DateTime<Utc>) -> Result<u64, RepoError> {
            let mut ledger = self.ledger.write().unwrap();
            let before = ledger.keys.len();
            ledger
                .keys
                .retain(|_, (_, created_at)| *created_at >= older_than);
            Ok((before - ledger.keys.len()) as u64)
        }

        async fn due_webhooks(&self, limit: i64) -> Result<Vec<OutboxEvent>, RepoError> {
            let ledger = self.ledger.read().unwrap();
            let now = Utc::now();
            let due = ledger
                .outbox
                .iter()
                .filter(|row| !row.delivered && !row.failed && row.next_attempt_at <= now)
                .take(limit as usize)
                .map(|row| row.event.clone())
                .collect();
            Ok(due)
        }

        async fn record_delivery(
            &self,
            id: i64,
            outcome: DeliveryOutcome,
        ) -> Result<(), RepoError> {
            let mut ledger = self.ledger.write().unwrap();
            let Some(row) = ledger.outbox.iter_mut().find(|row| row.event.id == id) else {
                return Ok(());
            };
            row.event.attempts += 1;
            match outcome {
                DeliveryOutcome::Delivered => row.delivered = true,
                DeliveryOutcome::Retry { at, error } => {
                    row.next_attempt_at = at;
                    row.last_error = Some(error);
                }
                DeliveryOutcome::GaveUp { error } => {
                    row.failed = true;
                    row.last_error = Some(error);
                }
            }
            Ok(())
        }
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
