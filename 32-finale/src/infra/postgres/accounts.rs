use chrono::{DateTime, NaiveDate, Utc};
use futures_util::{
    StreamExt, TryStreamExt,
    stream::{self, BoxStream},
};
use sqlx::{PgPool, Postgres, QueryBuilder};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::app::repository::{
    AccountRepository, DeliveryOutcome, Imported, OutboxEvent, RepoError, StoredEvent,
    TransferOutcome, WebhookDelivery, replay,
};
use crate::domain::events::{Envelope, TRANSFER_COMPLETED};
use crate::domain::statement::Line;
use crate::domain::{Account, Amount, Direction, HistoryQuery, NewTransfer, Order, Transfer};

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

    async fn accounts_of(&self, user_id: i64) -> Result<Vec<Account>, RepoError> {
        let accounts = sqlx::query_as!(
            Account,
            "SELECT id, user_id, balance_cents FROM accounts WHERE user_id = $1 ORDER BY id",
            user_id
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(accounts)
    }

    async fn find_transfer(&self, id: i64) -> Result<Option<Transfer>, RepoError> {
        let transfer = sqlx::query_as!(
            Transfer,
            "SELECT id, from_account, to_account, amount_cents, created_at
            FROM transfers WHERE id = $1",
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(transfer)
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
            "SELECT id, user_id, balance_cents FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE",
            from,
            to
        )
        .fetch_all(&mut *tx)
        .await?;
        let sender = accounts
            .iter()
            .find(|account| account.id == from)
            .ok_or(RepoError::AccountNotFound(from))?;
        let receiver = accounts
            .iter()
            .find(|account| account.id == to)
            .ok_or(RepoError::AccountNotFound(to))?;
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
        let event = Envelope::v2(&transfer, sender.user_id, receiver.user_id);
        sqlx::query!(
            "INSERT INTO event_outbox (subject, payload) VALUES ($1, $2)",
            TRANSFER_COMPLETED,
            sqlx::types::Json(&event) as _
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

    fn statement(&self, account_id: i64) -> BoxStream<'static, Result<Transfer, RepoError>> {
        let (rows_tx, rows_rx) = mpsc::channel(64);
        let pool = self.pool.clone();
        tokio::spawn(async move {
            let mut rows = sqlx::query_as!(
                Transfer,
                "SELECT id, from_account, to_account, amount_cents, created_at FROM transfers
                WHERE from_account = $1 OR to_account = $1 ORDER BY id",
                account_id
            )
            .fetch(&pool)
            .try_chunks(512);
            while let Some(batch) = rows.next().await {
                // A failed batch keeps the rows read so far in field 0: we only need the error.
                let batch = batch.map_err(|err| RepoError::from(err.1));
                // Err means the client went away: stop reading.
                if rows_tx.send(batch).await.is_err() {
                    break;
                }
            }
        });
        ReceiverStream::new(rows_rx)
            .flat_map(|batch| match batch {
                Ok(rows) => stream::iter(rows.into_iter().map(Ok)).left_stream(),
                Err(err) => stream::once(async { Err(err) }).right_stream(),
            })
            .boxed()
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

    async fn webhook_deliveries(&self, limit: i64) -> Result<Vec<WebhookDelivery>, RepoError> {
        let deliveries = sqlx::query_as!(
            WebhookDelivery,
            "SELECT id, event_type, payload, attempts, next_attempt_at, delivered_at, failed_at,
                last_error, created_at
            FROM webhook_outbox ORDER BY id DESC LIMIT $1",
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(deliveries)
    }

    async fn recent_events(&self, limit: i64) -> Result<Vec<StoredEvent>, RepoError> {
        let events = sqlx::query_as!(
            StoredEvent,
            "SELECT id, subject, payload, created_at, published_at
            FROM event_outbox ORDER BY id DESC LIMIT $1",
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(events)
    }

    async fn import(&self, account_id: i64, lines: &[Line<'_>]) -> Result<Imported, RepoError> {
        let references: Vec<&str> = lines.iter().map(|line| line.reference).collect();
        let dates: Vec<NaiveDate> = lines.iter().map(|line| line.date).collect();
        let amounts: Vec<i64> = lines.iter().map(|line| line.amount_cents).collect();
        let descriptions: Vec<&str> = lines.iter().map(|line| line.description.as_ref()).collect();
        let mut tx = self.pool.begin().await?;
        let added = sqlx::query!(
            r#"WITH added AS (
                INSERT INTO bank_imports (account_id, reference, booked_on, amount_cents, description)
                SELECT $1, * FROM UNNEST($2::text[], $3::date[], $4::bigint[], $5::text[])
                ON CONFLICT (account_id, reference) DO NOTHING
                RETURNING amount_cents
            )
            SELECT count(*) AS "imported!", coalesce(sum(amount_cents), 0)::bigint AS "amount_cents!"
            FROM added"#,
            account_id,
            &references as &[&str],
            &dates,
            &amounts,
            &descriptions as &[&str],
        )
        .fetch_one(&mut *tx)
        .await?;
        let balance_cents = sqlx::query_scalar!(
            "UPDATE accounts SET balance_cents = balance_cents + $1 WHERE id = $2
            RETURNING balance_cents",
            added.amount_cents,
            account_id
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Imported {
            imported: added.imported,
            amount_cents: added.amount_cents,
            balance_cents,
        })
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
