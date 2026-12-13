use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE},
    },
    response::Response,
};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};
use tokio::task::JoinSet;
use tower::ServiceExt;
use wallet_api::{
    JwtKeys,
    repository::{PgAccountRepository, PgUserRepository},
    router,
};

async fn spawn_app() -> (Router, ContainerAsync<Postgres>) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("wallet_api=error")
        .with_test_writer()
        .try_init();
    let container = Postgres::default().with_tag("18").start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PgPoolOptions::new()
        .min_connections(20)
        .max_connections(20)
        .acquire_timeout(Duration::from_secs(3))
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    let app = router(
        PgUserRepository::new(pool.clone()),
        PgAccountRepository::new(pool),
        JwtKeys::new(b"test secret").unwrap(),
    );
    (app, container)
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn post_json(uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn read_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn missing_user_returns_404() {
    let (app, _container) = spawn_app().await;
    let response = app.oneshot(get("/users/99")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["code"], "user_not_found");
}

#[tokio::test]
async fn create_and_get_user() {
    let (app, _container) = spawn_app().await;
    let alice = json!({ "name": "Alice", "email": "alice@example.com" });
    let response = app
        .clone()
        .oneshot(post_json("/users", alice))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = read_json(response).await;
    assert_eq!(body["id"], 1);
    let response = app.oneshot(get("/users/1")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(read_json(response).await["name"], "Alice");
}

#[tokio::test]
async fn duplicate_email_returns_409() {
    let (app, _container) = spawn_app().await;
    let alice = json!({ "name": "Alice", "email": "alice@example.com" });
    let response = app
        .clone()
        .oneshot(post_json("/users", alice))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let again = json!({ "name": "Alice", "email": "ALICE@EXAMPLE.COM" });
    let response = app.oneshot(post_json("/users", again)).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(read_json(response).await["code"], "email_taken");
}

#[tokio::test]
async fn invalid_email_returns_422() {
    let (app, _container) = spawn_app().await;
    let bob = json!({ "name": "Bob", "email": "not-an-email" });
    let response = app.oneshot(post_json("/users", bob)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = read_json(response).await;
    assert_eq!(body["code"], "validation_failed");
    assert_eq!(body["fields"][0]["field"], "email");
}

#[tokio::test]
async fn responses_have_a_request_id() {
    let (app, _container) = spawn_app().await;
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

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), read_json(response).await)
}

fn with_token(mut request: Request<Body>, token: &str) -> Request<Body> {
    let value = format!("Bearer {token}").parse().unwrap();
    request.headers_mut().insert(AUTHORIZATION, value);
    request
}

async fn sign_up(app: &Router, name: &str) -> String {
    let email = format!("{}@example.com", name.to_lowercase());
    let password = "correct horse battery";
    let user = json!({ "name": name, "email": email, "password": password });
    let (status, _) = call(app, post_json("/auth/register", user)).await;
    assert_eq!(status, StatusCode::CREATED);
    let login = json!({ "email": email, "password": password });
    let (_, body) = call(app, post_json("/auth/login", login)).await;
    body["access_token"].as_str().unwrap().to_string()
}

async fn open_account(app: &Router, token: &str, deposit: i64) -> i64 {
    let request = with_token(post_json("/accounts", json!({})), token);
    let (_, account) = call(app, request).await;
    let id = account["id"].as_i64().unwrap();
    if deposit > 0 {
        let uri = format!("/accounts/{id}/deposits");
        let request = with_token(post_json(&uri, json!({ "amount_cents": deposit })), token);
        let (status, _) = call(app, request).await;
        assert_eq!(status, StatusCode::OK);
    }
    id
}

async fn balance(app: &Router, token: &str, id: i64) -> i64 {
    let request = with_token(get(&format!("/accounts/{id}")), token);
    let (_, account) = call(app, request).await;
    account["balance_cents"].as_i64().unwrap()
}

#[tokio::test]
async fn transfer_moves_money() {
    let (app, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(balance(&app, &alice_token, alice).await, 7500);
    assert_eq!(balance(&app, &bob_token, bob).await, 2500);
}

#[tokio::test]
async fn refused_transfer_changes_nothing() {
    let (app, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 1000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &alice_token);
    let (status, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "insufficient_funds");
    assert_eq!(balance(&app, &alice_token, alice).await, 1000);
    assert_eq!(balance(&app, &bob_token, bob).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_transfers_against_postgres() {
    let (app, _container) = spawn_app().await;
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
    let (app, _container) = spawn_app().await;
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
    let (app, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let request = with_token(post_json("/transfers", transfer), &bob_token);
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(balance(&app, &alice_token, alice).await, 10000);
}
