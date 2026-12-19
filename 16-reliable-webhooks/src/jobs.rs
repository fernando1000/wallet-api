use std::time::Duration;

use chrono::Utc;
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::accounts::Transfer;
use crate::repository::{AccountRepository, DeliveryOutcome};
use crate::webhooks::{WebhookSender, backoff, next_step};

pub async fn send_receipt(transfer: &Transfer) {
    tracing::info!(transfer_id = transfer.id, "sending receipt");
    tokio::time::sleep(Duration::from_secs(2)).await;
    tracing::info!(
        transfer_id = transfer.id,
        amount_cents = transfer.amount_cents,
        "receipt sent"
    );
}

pub async fn receipt_worker(mut receipts: mpsc::Receiver<Transfer>) {
    while let Some(transfer) = receipts.recv().await {
        send_receipt(&transfer).await;
    }
    tracing::info!("receipt worker stopped");
}

pub async fn cleanup_keys<A: AccountRepository>(repo: A, stop: CancellationToken) {
    let mut every_hour = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = every_hour.tick() => {
                let older_than = Utc::now() - chrono::Duration::hours(24);
                match repo.delete_expired_keys(older_than).await {
                    Ok(count) => tracing::info!(count, "expired idempotency keys removed"),
                    Err(err) => tracing::error!(error = %err, "key cleanup failed"),
                }
            }
        }
    }
    tracing::info!("cleanup job stopped");
}

pub async fn webhook_dispatcher<A: AccountRepository, W: WebhookSender>(
    repo: A,
    webhooks: W,
    stop: CancellationToken,
) {
    let mut every_second = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = every_second.tick() => deliver_due(&repo, &webhooks).await,
        }
    }
    tracing::info!("webhook dispatcher stopped");
}

pub async fn deliver_due<A: AccountRepository, W: WebhookSender>(repo: &A, webhooks: &W) {
    let events = match repo.due_webhooks(10).await {
        Ok(events) => events,
        Err(err) => {
            tracing::error!(error = %err, "could not load due webhooks");
            return;
        }
    };
    let mut deliveries = JoinSet::new();
    for event in events {
        let webhooks = webhooks.clone();
        deliveries.spawn(async move {
            let result = webhooks.send(&event).await;
            (event, result)
        });
    }
    while let Some(joined) = deliveries.join_next().await {
        let (event, result) = match joined {
            Ok(done) => done,
            Err(err) => {
                tracing::error!(error = %err, "webhook task failed");
                continue;
            }
        };
        let attempt = event.attempts + 1;
        let outcome = next_step(attempt, result, Utc::now());
        match &outcome {
            DeliveryOutcome::Delivered => {
                tracing::info!(event_id = event.id, attempt, "webhook delivered")
            }
            DeliveryOutcome::Retry { error, .. } => tracing::warn!(
                event_id = event.id,
                attempt,
                retry_in = ?backoff(attempt),
                error,
                "webhook delivery failed"
            ),
            DeliveryOutcome::GaveUp { error } => {
                tracing::error!(event_id = event.id, error, "webhook gave up")
            }
        }
        if let Err(err) = repo.record_delivery(event.id, outcome).await {
            tracing::error!(event_id = event.id, error = %err, "could not record delivery");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::in_memory::InMemoryAccountRepository;

    #[tokio::test]
    async fn cleanup_stops_when_cancelled() {
        let repo = InMemoryAccountRepository::default();
        let stop = CancellationToken::new();
        let job = tokio::spawn(cleanup_keys(repo, stop.clone()));
        stop.cancel();
        let finished = tokio::time::timeout(Duration::from_secs(1), job).await;
        assert!(finished.is_ok());
    }
}
