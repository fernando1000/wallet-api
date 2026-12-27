use futures_util::StreamExt;
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use super::pb::{
    Entry, GetBalanceRequest, GetBalanceResponse, ListEntriesRequest, ledger_server::Ledger,
};

pub struct LedgerService {
    pub pool: PgPool,
}

#[tonic::async_trait]
impl Ledger for LedgerService {
    async fn get_balance(
        &self,
        request: Request<GetBalanceRequest>,
    ) -> Result<Response<GetBalanceResponse>, Status> {
        let account_id = request.into_inner().account_id;
        let row = sqlx::query!(
            r#"SELECT COALESCE(SUM(amount_cents), 0)::BIGINT AS "balance!", COUNT(*) AS "count!"
            FROM ledger_entries WHERE account_id = $1"#,
            account_id
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|_| Status::internal("database error"))?;
        if row.count == 0 {
            return Err(Status::not_found(format!(
                "no entries for account {account_id}"
            )));
        }
        Ok(Response::new(GetBalanceResponse {
            account_id,
            balance_cents: row.balance,
            entry_count: row.count as u32,
        }))
    }

    type ListEntriesStream = ReceiverStream<Result<Entry, Status>>;

    async fn list_entries(
        &self,
        request: Request<ListEntriesRequest>,
    ) -> Result<Response<Self::ListEntriesStream>, Status> {
        let account_id = request.into_inner().account_id;
        let pool = self.pool.clone();
        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            let mut rows = sqlx::query!(
                "SELECT transfer_id, amount_cents, occurred_at FROM ledger_entries
                WHERE account_id = $1 ORDER BY transfer_id",
                account_id
            )
            .fetch(&pool);
            while let Some(row) = rows.next().await {
                let entry = row
                    .map(|row| Entry {
                        transfer_id: row.transfer_id,
                        amount_cents: row.amount_cents,
                        occurred_at: row.occurred_at.to_rfc3339(),
                    })
                    .map_err(|_| Status::internal("database error"));
                if tx.send(entry).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
