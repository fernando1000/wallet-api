use axum::{
    Json,
    body::Body,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, TryStreamExt};
use serde_json::{Value, json};

use super::auth::AuthUser;
use super::error::ApiError;
use super::extract::AppPath;
use crate::app::proofs::{ProofService, ProofStore};
use crate::app::repository::AccountRepository;

pub(super) async fn upload<R: AccountRepository, S: ProofStore>(
    user: AuthUser,
    State(proofs): State<ProofService<R, S>>,
    AppPath(id): AppPath<i64>,
    body: Body,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let chunks = body
        .into_data_stream()
        .map_err(std::io::Error::other)
        .boxed();
    let size = proofs.upload(user.id, user.role, id, chunks).await?;
    let saved = json!({ "transfer_id": id, "size_bytes": size });
    Ok((StatusCode::CREATED, Json(saved)))
}

pub(super) async fn download<R: AccountRepository, S: ProofStore>(
    user: AuthUser,
    State(proofs): State<ProofService<R, S>>,
    AppPath(id): AppPath<i64>,
) -> Result<Response, ApiError> {
    let chunks = proofs.download(user.id, user.role, id).await?;
    let body = Body::from_stream(chunks);
    Ok(([(CONTENT_TYPE, "application/pdf")], body).into_response())
}
