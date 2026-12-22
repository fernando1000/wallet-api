use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE},
    },
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
use testcontainers_modules::{
    postgres::Postgres,
    redis::Redis,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};
use tokio::{
    sync::mpsc::{self, error::TryRecvError},
    task::JoinSet,
};
use tokio_tungstenite::connect_async;
use tower::ServiceExt;
use uuid::Uuid;
use wallet_api::{
    JwtKeys, Live, Transfer,
    cache::{Cache, CachedAccountRepository},
    health::Readiness,
    jobs,
    rate_limit::RateLimiter,
    repository::{AccountRepository, OutboxEvent, PgAccountRepository, PgUserRepository},
    router,
    webhooks::WebhookSender,
};

async fn spawn_app() -> (
    Router,
    PgPool,
    mpsc::Receiver<Transfer>,
    ContainerAsync<Postgres>,
) {
    spawn_app_with(RateLimiter::new(1_000, 1_000.0)).await
}

async fn spawn_app_with(
    limiter: RateLimiter,
) -> (
    Router,
    PgPool,
    mpsc::Receiver<Transfer>,
    ContainerAsync<Postgres>,
) {
    let (pool, container) = start_postgres().await;
    let (sender, receipts) = mpsc::channel(100);
    let app = router(
        PgUserRepository::new(pool.clone()),
        PgAccountRepository::new(pool.clone()),
        JwtKeys::new(b"test secret").unwrap(),
        sender,
        limiter,
        Readiness::new(pool.clone(), None),
        Live::new(64),
    );
    (app, pool, receipts, container)
}

async fn start_postgres() -> (PgPool, ContainerAsync<Postgres>) {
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
        .acquire_timeout(Duration::from_secs(30))
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    (pool, container)
}

async fn spawn_cached_app() -> (
    Router,
    mpsc::Receiver<Transfer>,
    ContainerAsync<Postgres>,
    ContainerAsync<Redis>,
) {
    let (pool, postgres) = start_postgres().await;
    let redis = Redis::default().with_tag("8").start().await.unwrap();
    let port = redis.get_host_port_ipv4(6379).await.unwrap();
    let url = format!("redis://127.0.0.1:{port}");
    let cache = Cache::connect(&url, Duration::from_secs(60)).await.unwrap();
    let readiness = Readiness::new(pool.clone(), Some(cache.clone()));
    let accounts = CachedAccountRepository::new(PgAccountRepository::new(pool.clone()), cache);
    let (sender, receipts) = mpsc::channel(100);
    let app = router(
        PgUserRepository::new(pool),
        accounts,
        JwtKeys::new(b"test secret").unwrap(),
        sender,
        RateLimiter::new(1_000, 1_000.0),
        readiness,
        Live::new(64),
    );
    (app, receipts, postgres, redis)
}

#[derive(Clone, Default)]
struct FakeWebhooks {
    sent: Arc<Mutex<Vec<i64>>>,
}

impl FakeWebhooks {
    fn sent(&self) -> Vec<i64> {
        self.sent.lock().unwrap().clone()
    }
}

impl WebhookSender for FakeWebhooks {
    async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
        self.sent.lock().unwrap().push(event.id);
        Ok(())
    }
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

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), read_json(response).await)
}

fn with_token(mut request: Request<Body>, token: &str) -> Request<Body> {
    let value = format!("Bearer {token}").parse().unwrap();
    request.headers_mut().insert(AUTHORIZATION, value);
    request
}

fn with_key(mut request: Request<Body>, key: &str) -> Request<Body> {
    request
        .headers_mut()
        .insert("idempotency-key", key.parse().unwrap());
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

async fn sign_up_admin(app: &Router, pool: &PgPool, name: &str) -> String {
    sign_up(app, name).await;
    let email = format!("{}@example.com", name.to_lowercase());
    sqlx::query!("UPDATE users SET role = 'admin' WHERE email = $1", email)
        .execute(pool)
        .await
        .unwrap();
    let login = json!({ "email": email, "password": "correct horse battery" });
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

async fn read_text(app: &Router, uri: &str) -> String {
    let response = app.clone().oneshot(get(uri)).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn counter(metrics: &str, name: &str) -> u64 {
    metrics
        .lines()
        .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
        .unwrap()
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

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("ws://{address}/ws")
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
