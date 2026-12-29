use bytes::Bytes;
use futures_util::stream::BoxStream;

use super::accounts::AppError;
use super::repository::AccountRepository;
use crate::domain::Role;

pub const MAX_PROOF_BYTES: u64 = 5 * 1024 * 1024;

pub type Chunks = BoxStream<'static, Result<Bytes, std::io::Error>>;

#[derive(Debug, thiserror::Error)]
pub enum ProofError {
    #[error("the file is larger than {MAX_PROOF_BYTES} bytes")]
    TooLarge,
    #[error("the file is not a PDF")]
    NotPdf,
    #[error("could not store the file")]
    Io(#[from] std::io::Error),
}

pub trait ProofStore: Clone + Send + Sync + 'static {
    fn save(
        &self,
        transfer_id: i64,
        chunks: Chunks,
    ) -> impl Future<Output = Result<u64, ProofError>> + Send;
    fn open(
        &self,
        transfer_id: i64,
    ) -> impl Future<Output = Result<Option<Chunks>, ProofError>> + Send;
}

#[derive(Clone)]
pub struct ProofService<R, S> {
    repo: R,
    store: S,
}

impl<R: AccountRepository, S: ProofStore> ProofService<R, S> {
    pub fn new(repo: R, store: S) -> Self {
        Self { repo, store }
    }

    pub async fn upload(
        &self,
        user_id: i64,
        role: Role,
        transfer_id: i64,
        chunks: Chunks,
    ) -> Result<u64, AppError> {
        self.involved(user_id, role, transfer_id).await?;
        Ok(self.store.save(transfer_id, chunks).await?)
    }

    pub async fn download(
        &self,
        user_id: i64,
        role: Role,
        transfer_id: i64,
    ) -> Result<Chunks, AppError> {
        self.involved(user_id, role, transfer_id).await?;
        let file = self.store.open(transfer_id).await?;
        file.ok_or(AppError::ProofNotFound(transfer_id))
    }

    async fn involved(&self, user_id: i64, role: Role, transfer_id: i64) -> Result<(), AppError> {
        let transfer = self.repo.find_transfer(transfer_id).await?;
        let transfer = transfer.ok_or(AppError::TransferNotFound(transfer_id))?;
        if role == Role::Admin {
            return Ok(());
        }
        for id in [transfer.from_account, transfer.to_account] {
            let account = self.repo.find_account(id).await?;
            if account.is_some_and(|account| account.user_id == user_id) {
                return Ok(());
            }
        }
        Err(AppError::Forbidden)
    }
}
