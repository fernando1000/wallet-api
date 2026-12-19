use std::time::Duration;

use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::accounts::Transfer;
use crate::repository::AccountRepository;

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
