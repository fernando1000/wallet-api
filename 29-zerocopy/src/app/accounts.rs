use futures_util::stream::BoxStream;
use tokio::sync::mpsc;

use super::live::{Live, TransferEvent};
use super::proofs::ProofError;
use super::repository::{AccountRepository, Imported, RepoError, TransferOutcome};
use crate::domain::Cursor;
use crate::domain::statement::Line;
use crate::domain::{
    Account, Amount, HistoryQuery, IdempotencyKey, NewTransfer, Page, Role, Transfer, into_page,
};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("account {0} not found")]
    AccountNotFound(i64),
    #[error("transfer {0} not found")]
    TransferNotFound(i64),
    #[error("transfer {0} has no proof of payment")]
    ProofNotFound(i64),
    #[error("this account belongs to another user")]
    Forbidden,
    #[error("idempotency key was already used for a different transfer")]
    KeyReused,
    #[error("{field} {message}")]
    Invalid {
        field: &'static str,
        message: String,
    },
    #[error(transparent)]
    Repo(#[from] RepoError),
    #[error(transparent)]
    Proof(#[from] ProofError),
}

pub enum Sent {
    New(Transfer),
    Replayed(Transfer),
}

#[derive(Clone)]
pub struct AccountService<R> {
    repo: R,
    receipts: mpsc::Sender<Transfer>,
    live: Live,
}

impl<R: AccountRepository> AccountService<R> {
    pub fn new(repo: R, receipts: mpsc::Sender<Transfer>, live: Live) -> Self {
        Self {
            repo,
            receipts,
            live,
        }
    }

    pub async fn open(&self, user_id: i64) -> Result<Account, AppError> {
        Ok(self.repo.create_account(user_id).await?)
    }

    pub async fn get(&self, user_id: i64, role: Role, id: i64) -> Result<Account, AppError> {
        self.readable(user_id, role, id).await
    }

    pub async fn deposit(&self, user_id: i64, id: i64, cents: i64) -> Result<Account, AppError> {
        let amount = to_amount(cents)?;
        self.owned(user_id, id).await?;
        let account = self.repo.deposit(id, amount).await?;
        account.ok_or(AppError::AccountNotFound(id))
    }

    pub async fn import(
        &self,
        user_id: i64,
        id: i64,
        lines: &[Line<'_>],
    ) -> Result<Imported, AppError> {
        self.owned(user_id, id).await?;
        Ok(self.repo.import(id, lines).await?)
    }

    pub async fn transfer(
        &self,
        user_id: i64,
        key: IdempotencyKey,
        from: i64,
        to: i64,
        cents: i64,
    ) -> Result<Sent, AppError> {
        let amount = to_amount(cents)?;
        if from == to {
            return Err(AppError::Invalid {
                field: "to_account",
                message: "must be different from from_account".into(),
            });
        }
        self.owned(user_id, from).await?;
        let new_transfer = NewTransfer {
            user_id,
            key,
            from,
            to,
            amount,
        };
        match self.repo.transfer(new_transfer).await? {
            TransferOutcome::Created(transfer) => {
                tracing::info!(
                    transfer_id = transfer.id,
                    amount_cents = transfer.amount_cents,
                    "transfer completed"
                );
                self.notify(user_id, &transfer).await;
                Ok(Sent::New(transfer))
            }
            TransferOutcome::Replayed(transfer) => {
                tracing::info!(transfer_id = transfer.id, "transfer replayed");
                Ok(Sent::Replayed(transfer))
            }
            TransferOutcome::KeyReused => Err(AppError::KeyReused),
        }
    }

    pub async fn history(
        &self,
        user_id: i64,
        role: Role,
        query: HistoryQuery,
    ) -> Result<Page<Transfer>, AppError> {
        self.readable(user_id, role, query.account_id).await?;
        let limit = query.limit as usize;
        let rows = self.repo.history(query).await?;
        Ok(into_page(rows, limit, |transfer| Cursor {
            created_at: transfer.created_at,
            id: transfer.id,
        }))
    }

    pub async fn statement(
        &self,
        user_id: i64,
        role: Role,
        id: i64,
    ) -> Result<BoxStream<'static, Result<Transfer, RepoError>>, AppError> {
        self.readable(user_id, role, id).await?;
        Ok(self.repo.statement(id))
    }

    async fn notify(&self, user_id: i64, transfer: &Transfer) {
        if self.receipts.send(transfer.clone()).await.is_err() {
            tracing::error!(transfer_id = transfer.id, "receipt worker is gone");
        }
        if let Ok(Some(to)) = self.repo.find_account(transfer.to_account).await {
            self.live.publish(TransferEvent {
                transfer_id: transfer.id,
                from_account: transfer.from_account,
                to_account: transfer.to_account,
                amount_cents: transfer.amount_cents,
                from_user: user_id,
                to_user: to.user_id,
            });
        }
    }

    async fn owned(&self, user_id: i64, id: i64) -> Result<Account, AppError> {
        let account = self.repo.find_account(id).await?;
        let account = account.ok_or(AppError::AccountNotFound(id))?;
        if account.user_id != user_id {
            return Err(AppError::Forbidden);
        }
        Ok(account)
    }

    async fn readable(&self, user_id: i64, role: Role, id: i64) -> Result<Account, AppError> {
        match role {
            Role::Admin => {
                let account = self.repo.find_account(id).await?;
                account.ok_or(AppError::AccountNotFound(id))
            }
            Role::User => self.owned(user_id, id).await,
        }
    }
}

fn to_amount(cents: i64) -> Result<Amount, AppError> {
    Amount::try_from(cents).map_err(|message| AppError::Invalid {
        field: "amount_cents",
        message,
    })
}

#[cfg(test)]
mod tests {
    use tokio::task::JoinSet;

    use super::*;
    use crate::infra::memory::InMemoryAccountRepository;

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_transfers_never_overdraw() {
        let repo = InMemoryAccountRepository::default();
        let alice = repo.create_account(1).await.unwrap().id;
        let bob = repo.create_account(2).await.unwrap().id;
        let deposit = Amount::try_from(10000).unwrap();
        repo.deposit(alice, deposit).await.unwrap();
        let (receipts, _queue) = mpsc::channel(100);
        let service = AccountService::new(repo.clone(), receipts, Live::new(64));
        let mut tasks = JoinSet::new();
        for i in 0..50 {
            let key = IdempotencyKey::try_from(format!("key-{i}").as_str()).unwrap();
            let service = service.clone();
            tasks.spawn(async move { service.transfer(1, key, alice, bob, 1000).await });
        }
        let results = tasks.join_all().await;
        let accepted = results.iter().filter(|result| result.is_ok()).count();
        let account = repo.find_account(alice).await.unwrap().unwrap();
        assert_eq!(account.balance_cents, 0);
        assert_eq!(accepted, 10);
    }
}
