use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::CONTENT_TYPE},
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

async fn open_account(app: &Router, name: &str, deposit: i64) -> i64 {
    let email = format!("{}@example.com", name.to_lowercase());
    let user = json!({ "name": name, "email": email });
    let (_, user) = call(app, post_json("/users", user)).await;
    let account = json!({ "user_id": user["id"] });
    let (_, account) = call(app, post_json("/accounts", account)).await;
    let id = account["id"].as_i64().unwrap();
    if deposit > 0 {
        let uri = format!("/accounts/{id}/deposits");
        let (status, _) = call(app, post_json(&uri, json!({ "amount_cents": deposit }))).await;
        assert_eq!(status, StatusCode::OK);
    }
    id
}

async fn balance(app: &Router, id: i64) -> i64 {
    let (_, account) = call(app, get(&format!("/accounts/{id}"))).await;
    account["balance_cents"].as_i64().unwrap()
}

#[tokio::test]
async fn transfer_moves_money() {
    let (app, _container) = spawn_app().await;
    let alice = open_account(&app, "Alice", 10000).await;
    let bob = open_account(&app, "Bob", 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 2500 });
    let (status, _) = call(&app, post_json("/transfers", transfer)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(balance(&app, alice).await, 7500);
    assert_eq!(balance(&app, bob).await, 2500);
}

#[tokio::test]
async fn refused_transfer_changes_nothing() {
    let (app, _container) = spawn_app().await;
    let alice = open_account(&app, "Alice", 1000).await;
    let bob = open_account(&app, "Bob", 0).await;
    let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 5000 });
    let (status, body) = call(&app, post_json("/transfers", transfer)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "insufficient_funds");
    assert_eq!(balance(&app, alice).await, 1000);
    assert_eq!(balance(&app, bob).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_transfers_against_postgres() {
    let (app, _container) = spawn_app().await;
    let alice = open_account(&app, "Alice", 10000).await;
    let bob = open_account(&app, "Bob", 0).await;
    let mut tasks = JoinSet::new();
    for _ in 0..50 {
        let app = app.clone();
        let transfer = json!({ "from_account": alice, "to_account": bob, "amount_cents": 1000 });
        tasks.spawn(async move { call(&app, post_json("/transfers", transfer)).await.0 });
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
    assert_eq!(balance(&app, alice).await, 0);
    assert_eq!(balance(&app, bob).await, 10000);
}

#[tokio::test(flavor = "multi_thread")]
async fn crossed_transfers_do_not_deadlock() {
    let (app, _container) = spawn_app().await;
    let alice = open_account(&app, "Alice", 10000).await;
    let bob = open_account(&app, "Bob", 10000).await;
    let mut tasks = JoinSet::new();
    for i in 0..50 {
        let app = app.clone();
        let (from, to) = if i % 2 == 0 {
            (alice, bob)
        } else {
            (bob, alice)
        };
        let transfer = json!({ "from_account": from, "to_account": to, "amount_cents": 100 });
        tasks.spawn(async move { call(&app, post_json("/transfers", transfer)).await.0 });
    }
    let statuses = tasks.join_all().await;
    assert!(statuses.iter().all(|status| *status == StatusCode::CREATED));
    assert_eq!(balance(&app, alice).await + balance(&app, bob).await, 20000);
}
