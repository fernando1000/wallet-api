mod common;

use axum::http::StatusCode;
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;
use wallet_api::http::RateLimiter;

use common::*;

#[tokio::test]
async fn too_many_requests_get_429() {
    let (app, _pool, _receipts, _container) = spawn_app_with(RateLimiter::new(3, 1.0)).await;
    let token = sign_up(&app, "Alice").await;
    let account = open_account(&app, &token, 0).await;
    let uri = format!("/accounts/{account}");
    for _ in 0..2 {
        let (status, _) = call(&app, with_token(get(&uri), &token)).await;
        assert_eq!(status, StatusCode::OK);
    }
    let response = app.oneshot(with_token(get(&uri), &token)).await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "1");
}

#[tokio::test]
async fn each_user_has_their_own_limit() {
    let (app, _pool, _receipts, _container) = spawn_app_with(RateLimiter::new(3, 1.0)).await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 0).await;
    for _ in 0..3 {
        call(
            &app,
            with_token(get(&format!("/accounts/{alice}")), &alice_token),
        )
        .await;
    }
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let (status, _) = call(
        &app,
        with_token(get(&format!("/accounts/{bob}")), &bob_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn cached_balance_sees_deposits() {
    let (app, _receipts, _postgres, _redis) = spawn_cached_app().await;
    let token = sign_up(&app, "Alice").await;
    let account = open_account(&app, &token, 0).await;
    assert_eq!(balance(&app, &token, account).await, 0);
    let uri = format!("/accounts/{account}/deposits");
    let request = with_token(post_json(&uri, json!({ "amount_cents": 5000 })), &token);
    call(&app, request).await;
    assert_eq!(balance(&app, &token, account).await, 5000);
}

#[tokio::test]
async fn transfer_refreshes_cached_history() {
    let (app, _receipts, _postgres, _redis) = spawn_cached_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let history = format!("/accounts/{bob}/transfers");
    let (_, page) = call(&app, with_token(get(&history), &bob_token)).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 0);
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    call(&app, with_key(request, "cache-test")).await;
    let (_, page) = call(&app, with_token(get(&history), &bob_token)).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(balance(&app, &bob_token, bob).await, 2500);
}

#[tokio::test]
async fn api_works_when_redis_is_down() {
    let (app, _receipts, _postgres, redis) = spawn_cached_app().await;
    let token = sign_up(&app, "Alice").await;
    let account = open_account(&app, &token, 5000).await;
    redis.stop().await.unwrap();
    let started = std::time::Instant::now();
    assert_eq!(balance(&app, &token, account).await, 5000);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn health_is_ok() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let response = app.clone().oneshot(get("/health")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn ready_reports_redis_down() {
    let (app, _receipts, _postgres, redis) = spawn_cached_app().await;
    let (status, body) = call(&app, get("/ready")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["redis"], "up");
    redis.stop().await.unwrap();
    let (status, body) = call(&app, get("/ready")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["postgres"], "up");
    assert_eq!(body["redis"], "down");
}

#[tokio::test]
async fn metrics_count_cache_hits() {
    let (app, _receipts, _postgres, _redis) = spawn_cached_app().await;
    let token = sign_up(&app, "Alice").await;
    let account = open_account(&app, &token, 0).await;
    let before = counter(&read_text(&app, "/metrics").await, "cache_hits_total");
    balance(&app, &token, account).await;
    balance(&app, &token, account).await;
    let after = counter(&read_text(&app, "/metrics").await, "cache_hits_total");
    assert!(after > before);
}
