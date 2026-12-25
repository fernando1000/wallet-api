use sqlx::PgPool;

use crate::domain::events::TransferCompleted;

pub async fn record(pool: &PgPool, event: &TransferCompleted) -> Result<u64, sqlx::Error> {
    let (transfer_id, from, to, amount_cents, occurred_at) = match event {
        TransferCompleted::V1(t) => (
            t.transfer_id,
            t.from_account,
            t.to_account,
            t.amount_cents,
            t.occurred_at,
        ),
        TransferCompleted::V2(t) => (
            t.transfer_id,
            t.from.account_id,
            t.to.account_id,
            t.amount_cents,
            t.occurred_at,
        ),
    };
    let mut tx = pool.begin().await?;
    let mut inserted = 0;
    for (account_id, amount) in [(from, -amount_cents), (to, amount_cents)] {
        inserted += sqlx::query!(
            "INSERT INTO ledger_entries (transfer_id, account_id, amount_cents, occurred_at)
            VALUES ($1, $2, $3, $4) ON CONFLICT (transfer_id, account_id) DO NOTHING",
            transfer_id,
            account_id,
            amount,
            occurred_at
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(inserted)
}
