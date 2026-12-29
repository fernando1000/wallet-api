use chrono::{DateTime, Utc};
use futures_util::stream::BoxStream;

use crate::domain::statement::Line;
use crate::domain::{
    Account, Amount, Credentials, Email, HistoryQuery, NewTransfer, NewUser, Transfer, User,
};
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

pub enum TransferOutcome {
    Created(Transfer),
    Replayed(Transfer),
    KeyReused,
}

pub(crate) fn replay(saved: Transfer, from: i64, to: i64, cents: i64) -> TransferOutcome {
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

/// One row of the webhook outbox, as the admin screens show it.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct WebhookDelivery {
    pub id: i64,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
    pub next_attempt_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
    pub failed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// One row of the event outbox: what goes, or went, to NATS.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct StoredEvent {
    pub id: i64,
    pub subject: String,
    pub payload: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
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
    fn accounts_of(
        &self,
        user_id: i64,
    ) -> impl Future<Output = Result<Vec<Account>, RepoError>> + Send;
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
    fn find_transfer(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<Option<Transfer>, RepoError>> + Send;
    fn statement(&self, account_id: i64) -> BoxStream<'static, Result<Transfer, RepoError>>;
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
    fn import(
        &self,
        account_id: i64,
        lines: &[Line<'_>],
    ) -> impl Future<Output = Result<Imported, RepoError>> + Send;
    fn webhook_deliveries(
        &self,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<WebhookDelivery>, RepoError>> + Send;
    fn recent_events(
        &self,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<StoredEvent>, RepoError>> + Send;
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct Imported {
    pub imported: i64,
    pub amount_cents: i64,
    pub balance_cents: i64,
}
