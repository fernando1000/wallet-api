use std::time::Duration;

use async_nats::jetstream::{self, Context};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct EventRelay {
    pool: PgPool,
    jetstream: Context,
}

impl EventRelay {
    pub async fn connect(pool: PgPool, nats_url: &str) -> Result<Self, async_nats::Error> {
        let client = async_nats::connect(nats_url).await?;
        let jetstream = jetstream::new(client);
        jetstream
            .get_or_create_stream(jetstream::stream::Config {
                name: "TRANSFERS".to_string(),
                subjects: vec!["transfers.>".to_string()],
                ..Default::default()
            })
            .await?;
        Ok(Self { pool, jetstream })
    }

    pub async fn publish_pending(&self) -> Result<usize, async_nats::Error> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query!(
            "SELECT id, subject, payload FROM event_outbox
            WHERE published_at IS NULL ORDER BY id LIMIT 100 FOR UPDATE SKIP LOCKED"
        )
        .fetch_all(&mut *tx)
        .await?;
        for row in &rows {
            let mut headers = async_nats::HeaderMap::new();
            headers.insert("Nats-Msg-Id", row.id.to_string().as_str());
            let payload = serde_json::to_vec(&row.payload)?;
            self.jetstream
                .publish_with_headers(row.subject.clone(), headers, payload.into())
                .await?
                .await?;
            sqlx::query!(
                "UPDATE event_outbox SET published_at = now() WHERE id = $1",
                row.id
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(rows.len())
    }
}

pub async fn event_relay(relay: EventRelay, stop: CancellationToken) {
    let mut every_second = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = every_second.tick() => match relay.publish_pending().await {
                Ok(0) => {}
                Ok(count) => tracing::info!(count, "events published"),
                Err(err) => tracing::warn!(error = %err, "event relay failed, will retry"),
            },
        }
    }
    tracing::info!("event relay stopped");
}
