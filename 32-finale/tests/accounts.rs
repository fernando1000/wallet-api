mod common;

use axum::http::StatusCode;
use serde_json::json;
use std::collections::HashSet;
use tokio::task::JoinSet;
use tower::ServiceExt;
use uuid::Uuid;

use common::*;

#[tokio::test]
async fn transfer_moves_money() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(balance(&app, &alice_token, alice).await, 7500);
    assert_eq!(balance(&app, &bob_token, bob).await, 2500);
}

#[tokio::test]
async fn refused_transfer_changes_nothing() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 1000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "insufficient_funds");
    assert_eq!(balance(&app, &alice_token, alice).await, 1000);
    assert_eq!(balance(&app, &bob_token, bob).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_transfers_against_postgres() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let mut tasks = JoinSet::new();
    for _ in 0..50 {
        let app = app.clone();
        let token = alice_token.clone();
        let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 1000 });
        tasks.spawn(async move {
            let request = with_token(post_json("/transfers", transfer), &token);
            let request = with_key(request, &Uuid::new_v4().to_string());
            call(&app, request).await.0
        });
    }
    let statuses = tasks.join_all().await;
    let created = statuses
        .iter()
        .filter(|status| **status == StatusCode::CREATED)
        .count();
    let refused = statuses
        .iter()
        .filter(|status| **status == StatusCode::UNPROCESSABLE_ENTITY)
        .count();
    assert_eq!(created, 10);
    assert_eq!(refused, 40);
    assert_eq!(balance(&app, &alice_token, alice).await, 0);
    assert_eq!(balance(&app, &bob_token, bob).await, 10000);
}

#[tokio::test(flavor = "multi_thread")]
async fn crossed_transfers_do_not_deadlock() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 10000).await;
    let mut tasks = JoinSet::new();
    for i in 0..50 {
        let app = app.clone();
        let (from, to, token) = if i % 2 == 0 {
            (alice, bob, alice_token.clone())
        } else {
            (bob, alice, bob_token.clone())
        };
        let transfer = json!({ "from_account": from, "to_account": to, "amount_cents": 100 });
        tasks.spawn(async move {
            let request = with_token(post_json("/transfers", transfer), &token);
            let request = with_key(request, &Uuid::new_v4().to_string());
            call(&app, request).await.0
        });
    }
    let statuses = tasks.join_all().await;
    assert!(statuses.iter().all(|status| *status == StatusCode::CREATED));
    let total = balance(&app, &alice_token, alice).await + balance(&app, &bob_token, bob).await;
    assert_eq!(total, 20000);
}

#[tokio::test]
async fn cannot_spend_someone_elses_money() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &bob_token);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(balance(&app, &alice_token, alice).await, 10000);
}

#[tokio::test]
async fn admin_can_read_any_account() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    assert_eq!(balance(&app, &admin, alice).await, 10000);
}

#[tokio::test]
async fn admin_cannot_spend_someone_elses_money() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    let carol = open_account(&app, &admin, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": carol, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &admin);
    let request = with_key(request, &Uuid::new_v4().to_string());
    let (status, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    assert_eq!(balance(&app, &alice_token, alice).await, 10000);
}

#[tokio::test]
async fn history_filters_by_direction() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 0).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    sqlx::query!(
        "INSERT INTO transfers (from_account, to_account, amount_cents)
        VALUES ($1, $2, 2500), ($2, $1, 500)",
        alice,
        bob
    )
    .execute(&pool)
    .await
    .unwrap();
    let uri = format!("/accounts/{alice}/transfers?direction=in");
    let (status, page) = call(&app, with_token(get(&uri), &alice_token)).await;
    assert_eq!(status, StatusCode::OK);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["from_account"], bob);
}

#[tokio::test]
async fn history_rejects_a_bad_limit() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 0).await;
    let uri = format!("/accounts/{alice}/transfers?limit=0");
    let (status, body) = call(&app, with_token(get(&uri), &alice_token)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "validation_failed");
    assert_eq!(body["fields"][0]["field"], "limit");
}

#[tokio::test]
async fn history_of_someone_elses_account_is_forbidden() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 0).await;
    let bob_token = sign_up(&app, "Bob").await;
    let uri = format!("/accounts/{alice}/transfers");
    let (status, body) = call(&app, with_token(get(&uri), &bob_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn history_pages_never_skip_or_repeat() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 0).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    sqlx::query!(
        "INSERT INTO transfers (from_account, to_account, amount_cents)
        SELECT $1, $2, 100 FROM generate_series(1, 25)",
        alice,
        bob
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut ids = Vec::new();
    let mut uri = format!("/accounts/{alice}/transfers?limit=10");
    loop {
        let (status, page) = call(&app, with_token(get(&uri), &alice_token)).await;
        assert_eq!(status, StatusCode::OK);
        for item in page["items"].as_array().unwrap() {
            ids.push(item["id"].as_i64().unwrap());
        }
        let Some(cursor) = page["next_cursor"].as_str() else {
            break;
        };
        uri = format!("/accounts/{alice}/transfers?limit=10&cursor={cursor}");
    }
    let unique: HashSet<i64> = ids.iter().copied().collect();
    assert_eq!(ids.len(), 25);
    assert_eq!(unique.len(), 25);
}

#[tokio::test]
async fn transfer_needs_an_idempotency_key() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let (status, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["fields"][0]["field"], "Idempotency-Key");
    assert_eq!(balance(&app, &alice_token, alice).await, 10000);
}

#[tokio::test]
async fn same_key_charges_once() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer.clone()), &alice_token);
    let first = app.clone().oneshot(with_key(request, &key)).await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    assert!(!first.headers().contains_key("idempotent-replayed"));
    let first = read_json(first).await;
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let retry = app.clone().oneshot(with_key(request, &key)).await.unwrap();
    assert_eq!(retry.status(), StatusCode::CREATED);
    assert_eq!(retry.headers()["idempotent-replayed"], "true");
    assert_eq!(read_json(retry).await["id"], first["id"]);
    assert_eq!(balance(&app, &alice_token, alice).await, 7500);
    assert_eq!(balance(&app, &bob_token, bob).await, 2500);
}

#[tokio::test]
async fn same_key_with_another_amount_is_rejected() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let (status, _) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::CREATED);
    let other = json!({ "from_account": alice, "to_account": bob, "amount_cents": 9000 });
    let request = with_token(post_json("/transfers", other), &alice_token);
    let (status, body) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "idempotency_key_reused");
    assert_eq!(balance(&app, &alice_token, alice).await, 7500);
}

#[tokio::test]
async fn keys_belong_to_a_user() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 10000).await;
    let key = Uuid::new_v4().to_string();
    let to_bob = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", to_bob), &alice_token);
    let (status, _) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::CREATED);
    let to_alice = json!({ "from_account": bob, "to_account": alice, "amount_cents": 1000 });
    let request = with_token(post_json("/transfers", to_alice), &bob_token);
    let (status, _) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(balance(&app, &alice_token, alice).await, 8500);
    assert_eq!(balance(&app, &bob_token, bob).await, 11500);
}

#[tokio::test]
async fn refused_transfer_can_be_retried() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 1000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer.clone()), &alice_token);
    let (status, body) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "insufficient_funds");
    let uri = format!("/accounts/{alice}/deposits");
    let deposit = json!({ "amount_cents": 5000 });
    let request = with_token(post_json(&uri, deposit), &alice_token);
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let (status, _) = call(&app, with_key(request, &key)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(balance(&app, &alice_token, alice).await, 3500);
    assert_eq!(balance(&app, &bob_token, bob).await, 2500);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_retries_charge_once() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let key = Uuid::new_v4().to_string();
    let mut tasks = JoinSet::new();
    for _ in 0..10 {
        let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
        let request = with_token(post_json("/transfers", transfer), &alice_token);
        let request = with_key(request, &key);
        let app = app.clone();
        tasks.spawn(async move {
            let response = app.oneshot(request).await.unwrap();
            let replayed = response.headers().contains_key("idempotent-replayed");
            (response.status(), replayed)
        });
    }
    let responses = tasks.join_all().await;
    let created = responses
        .iter()
        .filter(|(status, _)| *status == StatusCode::CREATED)
        .count();
    let replayed = responses.iter().filter(|(_, replayed)| *replayed).count();
    assert_eq!(created, 10);
    assert_eq!(replayed, 9);
    assert_eq!(balance(&app, &alice_token, alice).await, 7500);
}
