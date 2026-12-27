use axum::{
    Json,
    body::{Body, Bytes},
    extract::State,
    http::{
        StatusCode,
        header::{CONTENT_DISPOSITION, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::error::{ApiError, ErrorBody, FieldError};
use super::extract::{AppJson, AppPath, AppQuery};
use crate::app::accounts::{AccountService, Sent};
use crate::app::repository::{AccountRepository, Imported, RepoError};
use crate::domain::statement::{self, Rejected};
use crate::domain::{
    Account, Cursor, Direction, HistoryQuery, IdempotencyKey, Order, Page, Transfer,
};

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
    State(accounts): State<AccountService<R>>,
) -> Result<(StatusCode, Json<Account>), ApiError> {
    let account = accounts.open(user.id).await?;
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
    State(accounts): State<AccountService<R>>,
    AppPath(id): AppPath<i64>,
) -> Result<Json<Account>, ApiError> {
    let account = accounts.get(user.id, user.role, id).await?;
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
    State(accounts): State<AccountService<R>>,
    AppPath(id): AppPath<i64>,
    AppJson(input): AppJson<DepositInput>,
) -> Result<Json<Account>, ApiError> {
    let account = accounts.deposit(user.id, id, input.amount_cents).await?;
    Ok(Json(account))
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
    State(accounts): State<AccountService<R>>,
    AppJson(input): AppJson<TransferInput>,
) -> Result<Response, ApiError> {
    let sent = accounts
        .transfer(
            user.id,
            key,
            input.from_account,
            input.to_account,
            input.amount_cents,
        )
        .await?;
    let response = match sent {
        Sent::New(transfer) => (StatusCode::CREATED, Json(transfer)).into_response(),
        Sent::Replayed(transfer) => {
            let header = [("idempotent-replayed", "true")];
            (StatusCode::CREATED, header, Json(transfer)).into_response()
        }
    };
    Ok(response)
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
    State(accounts): State<AccountService<R>>,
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
    let query = HistoryQuery {
        account_id: id,
        limit,
        cursor,
        direction: params.direction,
        min_cents: params.min_cents,
        order: params.order,
    };
    let page = accounts.history(user.id, user.role, query).await?;
    Ok(Json(page))
}

pub async fn statement<R: AccountRepository>(
    user: AuthUser,
    State(accounts): State<AccountService<R>>,
    AppPath(id): AppPath<i64>,
) -> Result<Response, ApiError> {
    let rows = accounts.statement(user.id, user.role, id).await?;
    let header = stream::once(async { Ok(Transfer::CSV_HEADER.to_string()) });
    let lines = rows.ready_chunks(512).map(|batch| {
        let mut out = String::with_capacity(batch.len() * 64);
        for row in batch {
            row?.write_csv(&mut out);
        }
        Ok::<_, RepoError>(out)
    });
    let body = Body::from_stream(header.chain(lines));
    let disposition = format!("attachment; filename=\"account-{id}.csv\"");
    let headers = [
        (CONTENT_TYPE, "text/csv".to_string()),
        (CONTENT_DISPOSITION, disposition),
    ];
    Ok((headers, body).into_response())
}

#[derive(Serialize)]
pub struct ImportReport<'a> {
    #[serde(flatten)]
    imported: Imported,
    duplicates: usize,
    rejected: Vec<Rejected<'a>>,
}

pub async fn import<R: AccountRepository>(
    user: AuthUser,
    State(accounts): State<AccountService<R>>,
    AppPath(id): AppPath<i64>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let text = std::str::from_utf8(&body).map_err(|_| invalid_param("body", "is not UTF-8"))?;
    let statement = statement::parse(text);
    let imported = accounts.import(user.id, id, &statement.lines).await?;
    let report = ImportReport {
        duplicates: statement.lines.len() - imported.imported as usize,
        imported,
        rejected: statement.rejected,
    };
    Ok(Json(report).into_response())
}
