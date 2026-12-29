mod common;

use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn admin_routes_need_the_admin_role() {
    let (app, _pool, _receipts, _db) = spawn_app().await;
    let bob = sign_up(&app, "Bob").await;
    for uri in ["/webhooks/deliveries", "/events", "/rate-limit"] {
        let (status, body) = call(&app, with_token(get(uri), &bob)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(body["code"], "admin_only");
        let (status, _) = call(&app, get(uri)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn admin_sees_the_outboxes_and_the_buckets() {
    let (app, pool, _receipts, _db) = spawn_app().await;
    let alice = sign_up(&app, "Alice").await;
    let from = open_account(&app, &alice, 10_000).await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    let to = open_account(&app, &admin, 0).await;
    let transfer = send(&app, &alice, from, to, 2_500).await;

    let (status, deliveries) = call(&app, with_token(get("/webhooks/deliveries"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deliveries[0]["event_type"], "transfer.created");
    assert_eq!(deliveries[0]["payload"]["id"], transfer);
    assert_eq!(deliveries[0]["attempts"], 0);
    assert!(deliveries[0]["delivered_at"].is_null());

    let (status, events) = call(&app, with_token(get("/events?limit=1"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["subject"], "transfers.completed");
    assert!(events[0]["published_at"].is_null());

    let (status, buckets) = call(&app, with_token(get("/rate-limit"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    let users: Vec<i64> = buckets
        .as_array()
        .unwrap()
        .iter()
        .map(|bucket| bucket["user_id"].as_i64().unwrap())
        .collect();
    assert!(users.len() >= 2, "{buckets}");
    assert!(buckets[0]["tokens_left"].as_u64().unwrap() <= 1_000);
}

#[tokio::test]
async fn me_shows_the_user_and_only_their_accounts() {
    let (app, _pool, _receipts, _db) = spawn_app().await;
    let alice = sign_up(&app, "Alice").await;
    let first = open_account(&app, &alice, 10_000).await;
    let second = open_account(&app, &alice, 0).await;
    let bob = sign_up(&app, "Bob").await;
    open_account(&app, &bob, 500).await;

    let (status, me) = call(&app, with_token(get("/me"), &alice)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["name"], "Alice");
    assert_eq!(me["role"], "user");
    let ids: Vec<i64> = me["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|account| account["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![first, second]);
    assert_eq!(me["accounts"][0]["balance_cents"], 10_000);

    let (status, _) = call(&app, get("/me")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
