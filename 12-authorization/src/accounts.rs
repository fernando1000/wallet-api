use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};

use crate::auth::AuthUser;
use crate::domain::{Amount, Role};
use crate::repository::AccountRepository;
use crate::{ApiError, AppJson, AppPath, FieldError};

#[derive(Clone, Debug, Serialize)]
pub struct Account {
    pub id: i64,
    pub user_id: i64,
    pub balance_cents: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Transfer {
    pub id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
}

pub struct NewTransfer {
    pub from: i64,
    pub to: i64,
    pub amount: Amount,
}

#[derive(Deserialize)]
pub struct DepositInput {
    amount_cents: i64,
}

#[derive(Deserialize)]
pub struct TransferInput {
    from_account: i64,
    to_account: i64,
    amount_cents: i64,
}

fn to_amount(cents: i64) -> Result<Amount, ApiError> {
    Amount::try_from(cents).map_err(|message| {
        ApiError::Validation(vec![FieldError {
            field: "amount_cents",
            message,
        }])
    })
}

async fn owned_account<R: AccountRepository>(
    repo: &R,
    user: &AuthUser,
    id: i64,
) -> Result<Account, ApiError> {
    let account = repo.find_account(id).await?;
    let account = account.ok_or(ApiError::AccountNotFound(id))?;
    if account.user_id != user.id {
        return Err(ApiError::Forbidden);
    }
    Ok(account)
}

pub async fn create_account<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
) -> Result<(StatusCode, Json<Account>), ApiError> {
    let account = repo.create_account(user.id).await?;
    Ok((StatusCode::CREATED, Json(account)))
}

pub async fn get_account<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
) -> Result<Json<Account>, ApiError> {
    let account = match user.role {
        Role::Admin => repo.find_account(id).await?,
        Role::User => Some(owned_account(&repo, &user, id).await?),
    };
    account.map(Json).ok_or(ApiError::AccountNotFound(id))
}

pub async fn deposit<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
    AppJson(input): AppJson<DepositInput>,
) -> Result<Json<Account>, ApiError> {
    let amount = to_amount(input.amount_cents)?;
    owned_account(&repo, &user, id).await?;
    let account = repo.deposit(id, amount).await?;
    account.map(Json).ok_or(ApiError::AccountNotFound(id))
}

pub async fn transfer<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
    AppJson(input): AppJson<TransferInput>,
) -> Result<(StatusCode, Json<Transfer>), ApiError> {
    let amount = to_amount(input.amount_cents)?;
    if input.from_account == input.to_account {
        return Err(ApiError::Validation(vec![FieldError {
            field: "to_account",
            message: "must be different from from_account".into(),
        }]));
    }
    owned_account(&repo, &user, input.from_account).await?;
    let new_transfer = NewTransfer {
        from: input.from_account,
        to: input.to_account,
        amount,
    };
    let transfer = repo.transfer(new_transfer).await?;
    tracing::info!(
        transfer_id = transfer.id,
        amount_cents = transfer.amount_cents,
        "transfer completed"
    );
    Ok((StatusCode::CREATED, Json(transfer)))
}

#[cfg(test)]
mod tests {
    use tokio::task::JoinSet;

    use super::*;
    use crate::repository::in_memory::InMemoryAccountRepository;

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_transfers_never_overdraw() {
        let repo = InMemoryAccountRepository::default();
        let alice = repo.create_account(1).await.unwrap().id;
        let bob = repo.create_account(2).await.unwrap().id;
        let deposit = Amount::try_from(10000).unwrap();
        repo.deposit(alice, deposit).await.unwrap();
        let mut tasks = JoinSet::new();
        for _ in 0..50 {
            let input = TransferInput {
                from_account: alice,
                to_account: bob,
                amount_cents: 1000,
            };
            let user = AuthUser {
                id: 1,
                role: Role::User,
            };
            tasks.spawn(transfer(user, State(repo.clone()), AppJson(input)));
        }
        let results = tasks.join_all().await;
        let accepted = results.iter().filter(|result| result.is_ok()).count();
        let account = repo.find_account(alice).await.unwrap().unwrap();
        assert_eq!(account.balance_cents, 0);
        assert_eq!(accepted, 10);
    }
}
