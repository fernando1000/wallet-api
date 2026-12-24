use std::time::Duration;

use super::repository::{DeliveryOutcome, OutboxEvent};
use chrono::{DateTime, Utc};

pub trait WebhookSender: Clone + Send + Sync + 'static {
    fn send(&self, event: &OutboxEvent) -> impl Future<Output = Result<(), String>> + Send;
}

pub const MAX_ATTEMPTS: i32 = 10;
const MAX_BACKOFF: Duration = Duration::from_secs(60 * 60);

pub fn backoff(attempt: i32) -> Duration {
    let seconds = 2u64.saturating_pow(attempt.max(0) as u32);
    Duration::from_secs(seconds).min(MAX_BACKOFF)
}

pub fn next_step(attempt: i32, result: Result<(), String>, now: DateTime<Utc>) -> DeliveryOutcome {
    match result {
        Ok(()) => DeliveryOutcome::Delivered,
        Err(error) if attempt >= MAX_ATTEMPTS => DeliveryOutcome::GaveUp { error },
        Err(error) => DeliveryOutcome::Retry {
            at: now + backoff(attempt),
            error,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::app::jobs::deliver_due;
    use crate::app::repository::AccountRepository;
    use crate::domain::{Amount, IdempotencyKey, NewTransfer};
    use crate::infra::memory::InMemoryAccountRepository;

    #[derive(Clone, Default)]
    struct FakeWebhooks {
        sent: Arc<Mutex<Vec<i64>>>,
        fail: bool,
    }

    impl WebhookSender for FakeWebhooks {
        async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
            self.sent.lock().unwrap().push(event.id);
            if self.fail {
                Err("receiver is down".to_string())
            } else {
                Ok(())
            }
        }
    }

    async fn repo_with_one_transfer() -> InMemoryAccountRepository {
        let repo = InMemoryAccountRepository::default();
        let alice = repo.create_account(1).await.unwrap().id;
        let bob = repo.create_account(2).await.unwrap().id;
        repo.deposit(alice, Amount::try_from(10000).unwrap())
            .await
            .unwrap();
        let new_transfer = NewTransfer {
            user_id: 1,
            key: IdempotencyKey::try_from("key-1").unwrap(),
            from: alice,
            to: bob,
            amount: Amount::try_from(2500).unwrap(),
        };
        repo.transfer(new_transfer).await.unwrap();
        repo
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(2));
        assert_eq!(backoff(3), Duration::from_secs(8));
        assert_eq!(backoff(40), Duration::from_secs(60 * 60));
    }

    #[tokio::test]
    async fn failed_delivery_is_retried() {
        let repo = repo_with_one_transfer().await;
        let fake = FakeWebhooks {
            fail: true,
            ..FakeWebhooks::default()
        };
        deliver_due(&repo, &fake).await;
        let row = &repo.outbox()[0];
        assert_eq!(row.event.attempts, 1);
        assert!(!row.delivered);
        assert_eq!(row.last_error.as_deref(), Some("receiver is down"));
        assert!(repo.due_webhooks(10).await.unwrap().is_empty());
    }
}
