mod common;

use axum::http::StatusCode;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::error::TryRecvError;
use tokio_tungstenite::connect_async;
use tower::ServiceExt;
use uuid::Uuid;
use wallet_api::{
    app::{jobs, repository::AccountRepository},
    infra::postgres::PgAccountRepository,
};

use common::*;

#[tokio::test]
async fn transfer_queues_a_receipt() {
    let (app, _pool, mut receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    let queued = receipts.try_recv().unwrap();
    assert_eq!(queued.id, body["id"].as_i64().unwrap());
}

#[tokio::test]
async fn refused_transfer_queues_nothing() {
    let (app, _pool, mut receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 1000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(matches!(receipts.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn replay_sends_one_receipt() {
    let (app, _pool, mut receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer.clone()), &alice_token);
    let (status, _) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::CREATED);
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let retry = app.clone().oneshot(with_key(request, &key)).await.unwrap();
    assert_eq!(retry.status(), StatusCode::CREATED);
    assert_eq!(retry.headers()["idempotent-replayed"], "true");
    assert!(receipts.try_recv().is_ok());
    assert!(matches!(receipts.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn replay_writes_no_second_event() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    for _ in 0..2 {
        let request = with_token(post_json("/transfers", transfer.clone()), &alice_token);
        let (status, _) = call(&app, with_key(request, &key)).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let repo = PgAccountRepository::new(pool);
    assert_eq!(repo.due_webhooks(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn transfer_is_delivered_once() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    let repo = PgAccountRepository::new(pool.clone());
    let fake = FakeWebhooks::default();
    jobs::deliver_due(&repo, &fake).await;
    assert_eq!(fake.sent().len(), 1);
    jobs::deliver_due(&repo, &fake).await;
    assert_eq!(fake.sent().len(), 1);
}

#[tokio::test]
async fn live_socket_gets_only_your_transfers() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let carol_token = sign_up(&app, "Carol").await;
    let url = serve(app.clone()).await;
    let (mut bob_socket, _) = connect_async(format!("{url}?token={bob_token}"))
        .await
        .unwrap();
    let (mut carol_socket, _) = connect_async(format!("{url}?token={carol_token}"))
        .await
        .unwrap();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    let message = tokio::time::timeout(Duration::from_secs(5), bob_socket.next())
        .await
        .expect("Bob got nothing")
        .unwrap()
        .unwrap();
    let event: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(event["to_account"], bob);
    assert_eq!(event["amount_cents"], 2500);
    let nothing = tokio::time::timeout(Duration::from_millis(300), carol_socket.next()).await;
    assert!(nothing.is_err(), "Carol saw someone else's transfer");
}

#[tokio::test]
async fn live_socket_needs_a_valid_token() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let url = serve(app).await;
    let error = connect_async(format!("{url}?token=not-a-token"))
        .await
        .unwrap_err();
    match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED)
        }
        other => panic!("expected 401, got {other}"),
    }
}
