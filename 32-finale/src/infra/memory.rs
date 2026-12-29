use futures_util::{
    StreamExt,
    stream::{self, BoxStream},
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::app::repository::{
    AccountRepository, DeliveryOutcome, Imported, OutboxEvent, RepoError, StoredEvent,
    TransferOutcome, UserRepository, WebhookDelivery, replay,
};
use crate::domain::statement::Line;
use crate::domain::{
    Account, Amount, Credentials, Direction, Email, HistoryQuery, NewTransfer, NewUser, Order,
    Role, Transfer, User,
};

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

    async fn register(&self, new_user: NewUser, password_hash: String) -> Result<User, RepoError> {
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
    imports: HashSet<(i64, String)>,
}

#[derive(Clone)]
pub struct OutboxRow {
    pub event: OutboxEvent,
    pub next_attempt_at: DateTime<Utc>,
    pub delivered: bool,
    pub failed: bool,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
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
            created_at: Utc::now(),
            finished_at: None,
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

    async fn accounts_of(&self, user_id: i64) -> Result<Vec<Account>, RepoError> {
        let ledger = self.ledger.read().unwrap();
        let accounts = ledger
            .accounts
            .iter()
            .filter(|account| account.user_id == user_id);
        Ok(accounts.cloned().collect())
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

    async fn find_transfer(&self, id: i64) -> Result<Option<Transfer>, RepoError> {
        let ledger = self.ledger.read().unwrap();
        let transfer = ledger.transfers.iter().find(|transfer| transfer.id == id);
        Ok(transfer.cloned())
    }

    fn statement(&self, account_id: i64) -> BoxStream<'static, Result<Transfer, RepoError>> {
        let ledger = self.ledger.read().unwrap();
        let rows: Vec<_> = ledger
            .transfers
            .iter()
            .filter(|transfer| {
                transfer.from_account == account_id || transfer.to_account == account_id
            })
            .cloned()
            .map(Ok)
            .collect();
        stream::iter(rows).boxed()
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

    async fn record_delivery(&self, id: i64, outcome: DeliveryOutcome) -> Result<(), RepoError> {
        let mut ledger = self.ledger.write().unwrap();
        let Some(row) = ledger.outbox.iter_mut().find(|row| row.event.id == id) else {
            return Ok(());
        };
        row.event.attempts += 1;
        match outcome {
            DeliveryOutcome::Delivered => {
                row.delivered = true;
                row.finished_at = Some(Utc::now());
            }
            DeliveryOutcome::Retry { at, error } => {
                row.next_attempt_at = at;
                row.last_error = Some(error);
            }
            DeliveryOutcome::GaveUp { error } => {
                row.failed = true;
                row.finished_at = Some(Utc::now());
                row.last_error = Some(error);
            }
        }
        Ok(())
    }

    async fn webhook_deliveries(&self, limit: i64) -> Result<Vec<WebhookDelivery>, RepoError> {
        let ledger = self.ledger.read().unwrap();
        let deliveries = ledger
            .outbox
            .iter()
            .rev()
            .take(usize::try_from(limit).unwrap_or(0))
            .map(|row| WebhookDelivery {
                id: row.event.id,
                event_type: row.event.event_type.clone(),
                payload: row.event.payload.clone(),
                attempts: row.event.attempts,
                next_attempt_at: row.next_attempt_at,
                delivered_at: row.finished_at.filter(|_| row.delivered),
                failed_at: row.finished_at.filter(|_| row.failed),
                last_error: row.last_error.clone(),
                created_at: row.created_at,
            })
            .collect();
        Ok(deliveries)
    }

    async fn recent_events(&self, _limit: i64) -> Result<Vec<StoredEvent>, RepoError> {
        // the in-memory repository keeps no event outbox: events need Postgres
        Ok(Vec::new())
    }

    async fn import(&self, account_id: i64, lines: &[Line<'_>]) -> Result<Imported, RepoError> {
        let mut ledger = self.ledger.write().unwrap();
        let mut imported = 0;
        let mut amount_cents = 0;
        for line in lines {
            if ledger
                .imports
                .insert((account_id, line.reference.to_string()))
            {
                imported += 1;
                amount_cents += line.amount_cents;
            }
        }
        let account = ledger
            .accounts
            .iter_mut()
            .find(|account| account.id == account_id)
            .ok_or(RepoError::AccountNotFound(account_id))?;
        account.balance_cents += amount_cents;
        Ok(Imported {
            imported,
            amount_cents,
            balance_cents: account.balance_cents,
        })
    }
}
