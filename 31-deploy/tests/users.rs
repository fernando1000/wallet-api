mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt;

use common::*;

#[tokio::test]
async fn missing_user_returns_404() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    let (status, body) = call(&app, with_token(get("/users/99"), &admin)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "user_not_found");
}

#[tokio::test]
async fn create_and_get_user() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    sign_up(&app, "Alice").await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    let (status, user) = call(&app, with_token(get("/users/1"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(user["name"], "Alice");
}

#[tokio::test]
async fn duplicate_email_returns_409() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    sign_up(&app, "Alice").await;
    let again = json!({
        "name": "Alice",
        "email": "ALICE@EXAMPLE.COM",
        "password": "correct horse battery"
    });
    let (status, body) = call(&app, post_json("/auth/register", again)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "email_taken");
}

#[tokio::test]
async fn invalid_email_returns_422() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let bob = json!({
        "name": "Bob",
        "email": "not-an-email",
        "password": "correct horse battery"
    });
    let (status, body) = call(&app, post_json("/auth/register", bob)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "validation_failed");
    assert_eq!(body["fields"][0]["field"], "email");
}

#[tokio::test]
async fn responses_have_a_request_id() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let response = app.clone().oneshot(get("/users/99")).await.unwrap();
    assert!(response.headers().contains_key("x-request-id"));
    let request = Request::builder()
        .uri("/users/99")
        .header("x-request-id", "test-123")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.headers()["x-request-id"], "test-123");
}

#[tokio::test]
async fn users_need_a_token() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let (status, body) = call(&app, get("/users")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");
}

#[tokio::test]
async fn regular_user_cannot_list_users() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let token = sign_up(&app, "Alice").await;
    let request = with_token(get("/users"), &token);
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(read_json(response).await["code"], "admin_only");
}

#[tokio::test]
async fn admin_can_list_users() {
    let (app, pool, _receipts, _container) = spawn_app().await;
    sign_up(&app, "Alice").await;
    let admin = sign_up_admin(&app, &pool, "Carol").await;
    let (status, users) = call(&app, with_token(get("/users"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(users.as_array().unwrap().len(), 2);
}
