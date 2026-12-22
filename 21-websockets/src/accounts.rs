use axum::{
    Extension, Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use utoipa::{IntoParams, ToSchema};

use crate::auth::AuthUser;
use crate::domain::{Amount, Role};
use crate::idempotency::IdempotencyKey;
use crate::live::{Live, TransferEvent};
use crate::pagination::{Cursor, Direction, HistoryQuery, Order, Page, into_page};
use crate::repository::{AccountRepository, TransferOutcome};
use crate::{ApiError, AppJson, AppPath, AppQuery, ErrorBody, FieldError};

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct Account {
    pub id: i64,
    pub user_id: i64,
    pub balance_cents: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow, ToSchema)]
pub struct Transfer {
    pub id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    pub created_at: DateTime<Utc>,
}

pub struct NewTransfer {
    pub user_id: i64,
    pub(crate) key: IdempotencyKey,
    pub from: i64,
    pub to: i64,
    pub amount: Amount,
}

#[derive(Deserialize, ToSchema)]
pub struct DepositInput {
    #[schema(example = 5000)]
    amount_cents: i64,
}

#[derive(Deserialize, ToSchema)]
pub struct TransferInput {
    from_account: i64,
    to_account: i64,
    amount_cents: i64,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryParams {
    /// Page size, from 1 to 100 (default 20)
    limit: Option<i64>,
    /// The next_cursor of the previous page
    cursor: Option<String>,
    /// Only money coming in or going out
    direction: Option<Direction>,
    /// Only transfers of at least this many cents
    min_cents: Option<i64>,
    /// Newest first (default) or oldest first
    #[serde(default)]
    order: Order,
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

async fn readable_account<R: AccountRepository>(
    repo: &R,
    user: &AuthUser,
    id: i64,
) -> Result<Account, ApiError> {
    let account = match user.role {
        Role::Admin => repo.find_account(id).await?,
        Role::User => Some(owned_account(repo, user, id).await?),
    };
    account.ok_or(ApiError::AccountNotFound(id))
}

fn invalid_param(field: &'static str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError {
        field,
        message: message.into(),
    }])
}

#[utoipa::path(
    post,
    path = "/accounts",
    tag = "accounts",
    responses(
        (status = 201, description = "A new account with zero balance", body = Account),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
pub async fn create_account<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
) -> Result<(StatusCode, Json<Account>), ApiError> {
    let account = repo.create_account(user.id).await?;
    Ok((StatusCode::CREATED, Json(account)))
}

#[utoipa::path(
    get,
    path = "/accounts/{id}",
    tag = "accounts",
    params(("id" = i64, Path, description = "Account id")),
    responses(
        (status = 200, description = "The account", body = Account),
        (status = 403, description = "Someone else's account", body = ErrorBody),
        (status = 404, description = "Account not found", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
pub async fn get_account<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
) -> Result<Json<Account>, ApiError> {
    let account = readable_account(&repo, &user, id).await?;
    Ok(Json(account))
}

#[utoipa::path(
    post,
    path = "/accounts/{id}/deposits",
    tag = "accounts",
    params(("id" = i64, Path, description = "Account id")),
    request_body = DepositInput,
    responses(
        (status = 200, description = "The account with the new balance", body = Account),
        (status = 404, description = "Account not found", body = ErrorBody),
        (status = 422, description = "Amount is not positive", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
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

#[utoipa::path(
    post,
    path = "/transfers",
    tag = "accounts",
    params(("Idempotency-Key" = String, Header, description = "Any unique text; retrying with the same key never charges twice")),
    request_body = TransferInput,
    responses(
        (status = 201, description = "Transfer done (or replayed)", body = Transfer),
        (status = 403, description = "The source account is someone else's", body = ErrorBody),
        (status = 422, description = "Insufficient funds or invalid input", body = ErrorBody),
        (status = 429, description = "Too many requests", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
pub async fn transfer<R: AccountRepository>(
    user: AuthUser,
    key: IdempotencyKey,
    State(repo): State<R>,
    Extension(receipts): Extension<mpsc::Sender<Transfer>>,
    Extension(live): Extension<Live>,
    AppJson(input): AppJson<TransferInput>,
) -> Result<Response, ApiError> {
    let amount = to_amount(input.amount_cents)?;
    if input.from_account == input.to_account {
        return Err(ApiError::Validation(vec![FieldError {
            field: "to_account",
            message: "must be different from from_account".into(),
        }]));
    }
    owned_account(&repo, &user, input.from_account).await?;
    let new_transfer = NewTransfer {
        user_id: user.id,
        key,
        from: input.from_account,
        to: input.to_account,
        amount,
    };
    match repo.transfer(new_transfer).await? {
        TransferOutcome::Created(transfer) => {
            tracing::info!(
                transfer_id = transfer.id,
                amount_cents = transfer.amount_cents,
                "transfer completed"
            );
            if receipts.send(transfer.clone()).await.is_err() {
                tracing::error!(transfer_id = transfer.id, "receipt worker is gone");
            }
            if let Ok(Some(to)) = repo.find_account(transfer.to_account).await {
                live.publish(TransferEvent {
                    transfer_id: transfer.id,
                    from_account: transfer.from_account,
                    to_account: transfer.to_account,
                    amount_cents: transfer.amount_cents,
                    from_user: user.id,
                    to_user: to.user_id,
                });
            }
            Ok((StatusCode::CREATED, Json(transfer)).into_response())
        }
        TransferOutcome::Replayed(transfer) => {
            tracing::info!(transfer_id = transfer.id, "transfer replayed");
            let header = [("idempotent-replayed", "true")];
            Ok((StatusCode::CREATED, header, Json(transfer)).into_response())
        }
        TransferOutcome::KeyReused => Err(ApiError::IdempotencyKeyReused),
    }
}

#[utoipa::path(
    get,
    path = "/accounts/{id}/transfers",
    tag = "accounts",
    params(("id" = i64, Path, description = "Account id"), HistoryParams),
    responses(
        (status = 200, description = "One page of transfers", body = Page<Transfer>),
        (status = 404, description = "Account not found", body = ErrorBody),
        (status = 422, description = "Invalid limit or cursor", body = ErrorBody),
    ),
    security(("bearer" = [])),
)]
pub async fn history<R: AccountRepository>(
    user: AuthUser,
    State(repo): State<R>,
    AppPath(id): AppPath<i64>,
    AppQuery(params): AppQuery<HistoryParams>,
) -> Result<Json<Page<Transfer>>, ApiError> {
    let limit = params.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(invalid_param("limit", "must be between 1 and 100"));
    }
    let cursor = params
        .cursor
        .map(|text| Cursor::decode(&text).ok_or_else(|| invalid_param("cursor", "is not valid")))
        .transpose()?;
    readable_account(&repo, &user, id).await?;
    let query = HistoryQuery {
        account_id: id,
        limit,
        cursor,
        direction: params.direction,
        min_cents: params.min_cents,
        order: params.order,
    };
    let rows = repo.history(query).await?;
    let page = into_page(rows, limit as usize, |transfer| Cursor {
        created_at: transfer.created_at,
        id: transfer.id,
    });
    Ok(Json(page))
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
        let (receipts, _queue) = mpsc::channel(100);
        let mut tasks = JoinSet::new();
        for i in 0..50 {
            let key = IdempotencyKey::try_from(format!("key-{i}").as_str()).unwrap();
            let input = TransferInput {
                from_account: alice,
                to_account: bob,
                amount_cents: 1000,
            };
            let user = AuthUser {
                id: 1,
                role: Role::User,
            };
            let receipts = Extension(receipts.clone());
            let live = Extension(Live::new(64));
            let repo = State(repo.clone());
            tasks.spawn(transfer(user, key, repo, receipts, live, AppJson(input)));
        }
        let results = tasks.join_all().await;
        let accepted = results.iter().filter(|result| result.is_ok()).count();
        let account = repo.find_account(alice).await.unwrap().unwrap();
        assert_eq!(account.balance_cents, 0);
        assert_eq!(accepted, 10);
    }
}
