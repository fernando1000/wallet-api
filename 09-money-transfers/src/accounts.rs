use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};

use crate::domain::Amount;
use crate::repository::AccountRepository;
use crate::{ApiError, AppJson, AppPath, FieldError};

#[derive(Debug, Serialize)]
pub struct Account {
    pub id: i64,
    pub user_id: i64,
    pub balance_cents: i64,
}

#[derive(Debug, Serialize)]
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
pub struct AccountInput {
    user_id: i64,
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

pub async fn create_account<R: AccountRepository>(
    State(repo): State<R>,
    AppJson(input): AppJson<AccountInput>,
) -> Result<(StatusCode, Json<Account>), ApiError> {
    let account = repo.create_account(input.user_id).await?;
    Ok((StatusCode::CREATED, Json(account)))
}

pub async fn get_account<R: AccountRepository>(
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
) -> Result<Json<Account>, ApiError> {
    let account = repo.find_account(id).await?;
    account.map(Json).ok_or(ApiError::AccountNotFound(id))
}

pub async fn deposit<R: AccountRepository>(
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
    AppJson(input): AppJson<DepositInput>,
) -> Result<Json<Account>, ApiError> {
    let amount = to_amount(input.amount_cents)?;
    let account = repo.deposit(id, amount).await?;
    account.map(Json).ok_or(ApiError::AccountNotFound(id))
}

pub async fn transfer<R: AccountRepository>(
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
