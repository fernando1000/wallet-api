use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::stream::BoxStream;

use redis::{
    AsyncCommands,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::app::repository::{
    AccountRepository, DeliveryOutcome, Imported, OutboxEvent, RepoError, StoredEvent,
    TransferOutcome, WebhookDelivery,
};
use crate::domain::statement::Line;
use crate::domain::{Account, Amount, HistoryQuery, NewTransfer, Transfer};
use crate::metrics::METRICS;

#[derive(Clone)]
pub struct Cache {
    conn: ConnectionManager,
    ttl: Duration,
}

impl Cache {
    pub async fn connect(url: &str, ttl: Duration) -> redis::RedisResult<Self> {
        let client = redis::Client::open(url)?;
        let config = ConnectionManagerConfig::new()
            .set_number_of_retries(1)
            .set_connection_timeout(Some(Duration::from_millis(100)))
            .set_response_timeout(Some(Duration::from_millis(100)));
        let conn = client.get_connection_manager_with_config(config).await?;
        Ok(Cache { conn, ttl })
    }

    pub async fn set_json<T: Serialize>(&self, key: &str, value: &T) {
        let Ok(raw) = serde_json::to_string(value) else {
            return;
        };
        let mut conn = self.conn.clone();
        let result: redis::RedisResult<()> = conn.set_ex(key, raw, self.ttl.as_secs()).await;
        if let Err(err) = result {
            tracing::warn!(key, error = %err, "cache unavailable");
        }
    }

    #[tracing::instrument(skip(self))]
    pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let mut conn = self.conn.clone();
        let raw: Option<String> = match conn.get(key).await {
            Ok(raw) => raw,
            Err(err) => {
                tracing::warn!(key, error = %err, "cache unavailable");
                return None;
            }
        };
        let Some(raw) = raw else {
            METRICS.cache_miss();
            tracing::debug!(key, "cache miss");
            return None;
        };
        METRICS.cache_hit();
        tracing::debug!(key, "cache hit");
        serde_json::from_str(&raw).ok()
    }

    pub async fn ping(&self) -> bool {
        let mut conn = self.conn.clone();
        let pong: redis::RedisResult<String> = redis::cmd("PING").query_async(&mut conn).await;
        pong.is_ok()
    }

    async fn forget_account(&self, account_id: i64) {
        let mut conn = self.conn.clone();
        let result: redis::RedisResult<()> = redis::pipe()
            .del(format!("account:{account_id}"))
            .incr(format!("account:{account_id}:version"), 1)
            .query_async(&mut conn)
            .await;
        if let Err(err) = result {
            tracing::error!(account_id, error = %err, "cache invalidation failed");
        }
    }

    async fn version(&self, account_id: i64) -> Option<i64> {
        let mut conn = self.conn.clone();
        let key = format!("account:{account_id}:version");
        let version: Option<i64> = conn.get(key).await.ok()?;
        Some(version.unwrap_or(0))
    }
}

#[derive(Clone)]
pub struct CachedAccountRepository<R> {
    inner: R,
    cache: Cache,
}

impl<R> CachedAccountRepository<R> {
    pub fn new(inner: R, cache: Cache) -> Self {
        Self { inner, cache }
    }
}

fn history_key(query: &HistoryQuery, version: i64) -> String {
    let cursor = query.cursor.as_ref().map(|cursor| cursor.encode());
    format!(
        "history:{}:v{}:{}:{:?}:{:?}:{:?}:{:?}",
        query.account_id,
        version,
        query.limit,
        cursor,
        query.direction,
        query.min_cents,
        query.order
    )
}

impl<R: AccountRepository> AccountRepository for CachedAccountRepository<R> {
    async fn create_account(&self, user_id: i64) -> Result<Account, RepoError> {
        self.inner.create_account(user_id).await
    }

    #[tracing::instrument(skip(self))]
    async fn find_account(&self, id: i64) -> Result<Option<Account>, RepoError> {
        let key = format!("account:{id}");
        if let Some(account) = self.cache.get_json(&key).await {
            return Ok(Some(account));
        }
        let account = self.inner.find_account(id).await?;
        if let Some(account) = &account {
            self.cache.set_json(&key, account).await;
        }
        Ok(account)
    }

    async fn accounts_of(&self, user_id: i64) -> Result<Vec<Account>, RepoError> {
        self.inner.accounts_of(user_id).await
    }

    async fn deposit(&self, id: i64, amount: Amount) -> Result<Option<Account>, RepoError> {
        let account = self.inner.deposit(id, amount).await?;
        self.cache.forget_account(id).await;
        Ok(account)
    }

    async fn transfer(&self, new_transfer: NewTransfer) -> Result<TransferOutcome, RepoError> {
        let (from, to) = (new_transfer.from, new_transfer.to);
        let outcome = self.inner.transfer(new_transfer).await?;
        if let TransferOutcome::Created(_) = outcome {
            self.cache.forget_account(from).await;
            self.cache.forget_account(to).await;
        }
        Ok(outcome)
    }

    async fn history(&self, query: HistoryQuery) -> Result<Vec<Transfer>, RepoError> {
        let Some(version) = self.cache.version(query.account_id).await else {
            return self.inner.history(query).await;
        };
        let key = history_key(&query, version);
        if let Some(rows) = self.cache.get_json(&key).await {
            return Ok(rows);
        }
        let rows = self.inner.history(query).await?;
        self.cache.set_json(&key, &rows).await;
        Ok(rows)
    }

    async fn find_transfer(&self, id: i64) -> Result<Option<Transfer>, RepoError> {
        self.inner.find_transfer(id).await
    }

    fn statement(&self, account_id: i64) -> BoxStream<'static, Result<Transfer, RepoError>> {
        self.inner.statement(account_id)
    }

    async fn delete_expired_keys(&self, older_than: DateTime<Utc>) -> Result<u64, RepoError> {
        self.inner.delete_expired_keys(older_than).await
    }

    async fn due_webhooks(&self, limit: i64) -> Result<Vec<OutboxEvent>, RepoError> {
        self.inner.due_webhooks(limit).await
    }

    async fn record_delivery(&self, id: i64, outcome: DeliveryOutcome) -> Result<(), RepoError> {
        self.inner.record_delivery(id, outcome).await
    }

    async fn webhook_deliveries(&self, limit: i64) -> Result<Vec<WebhookDelivery>, RepoError> {
        self.inner.webhook_deliveries(limit).await
    }

    async fn recent_events(&self, limit: i64) -> Result<Vec<StoredEvent>, RepoError> {
        self.inner.recent_events(limit).await
    }

    async fn import(&self, account_id: i64, lines: &[Line<'_>]) -> Result<Imported, RepoError> {
        let imported = self.inner.import(account_id, lines).await?;
        self.cache.forget_account(account_id).await;
        Ok(imported)
    }
}
