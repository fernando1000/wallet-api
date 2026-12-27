#![allow(dead_code)]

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
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use testcontainers_modules::{
    postgres::Postgres,
    redis::Redis,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};
use tokio::sync::mpsc::{self};
use tower::ServiceExt;
use wallet_api::{
    app::{live::Live, repository::OutboxEvent, webhooks::WebhookSender},
    domain::Transfer,
    http::{JwtKeys, RateLimiter, Readiness, router},
    infra::{
        cache::{Cache, CachedAccountRepository},
        postgres::{PgAccountRepository, PgUserRepository},
        proofs::DiskProofs,
    },
};

pub async fn spawn_app() -> (
    Router,
    PgPool,
    mpsc::Receiver<Transfer>,
    ContainerAsync<Postgres>,
) {
    spawn_app_with(RateLimiter::new(1_000, 1_000.0)).await
}

pub async fn spawn_app_with(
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
        temp_proofs(),
    );
    (app, pool, receipts, container)
}

pub fn temp_proofs() -> DiskProofs {
    let dir = std::env::temp_dir().join(format!("proofs-{}", uuid::Uuid::new_v4()));
    DiskProofs::new(dir)
}

pub async fn send(app: &Router, token: &str, from: i64, to: i64, cents: i64) -> i64 {
    let transfer = json!({ "from_account": from, "to_account": to, "amount_cents": cents });
    let request = with_token(post_json("/transfers", transfer), token);
    let request = with_key(request, &uuid::Uuid::new_v4().to_string());
    let (status, body) = call(app, request).await;
    assert_eq!(status, StatusCode::CREATED);
    body["id"].as_i64().unwrap()
}

pub async fn read_bytes(response: Response) -> Vec<u8> {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    bytes.to_vec()
}

pub async fn start_postgres() -> (PgPool, ContainerAsync<Postgres>) {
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

pub async fn spawn_cached_app() -> (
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
        temp_proofs(),
    );
    (app, receipts, postgres, redis)
}

#[derive(Clone, Default)]
pub struct FakeWebhooks {
    pub sent: Arc<Mutex<Vec<i64>>>,
}

impl FakeWebhooks {
    pub fn sent(&self) -> Vec<i64> {
        self.sent.lock().unwrap().clone()
    }
}

impl WebhookSender for FakeWebhooks {
    async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
        self.sent.lock().unwrap().push(event.id);
        Ok(())
    }
}

pub fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

pub fn post_json(uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

pub async fn read_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), read_json(response).await)
}

pub fn with_token(mut request: Request<Body>, token: &str) -> Request<Body> {
    let value = format!("Bearer {token}").parse().unwrap();
    request.headers_mut().insert(AUTHORIZATION, value);
    request
}

pub fn with_key(mut request: Request<Body>, key: &str) -> Request<Body> {
    request
        .headers_mut()
        .insert("idempotency-key", key.parse().unwrap());
    request
}

pub async fn sign_up(app: &Router, name: &str) -> String {
    let email = format!("{}@example.com", name.to_lowercase());
    let password = "correct horse battery";
    let user = json!({ "name": name, "email": email, "password": password });
    let (status, _) = call(app, post_json("/auth/register", user)).await;
    assert_eq!(status, StatusCode::CREATED);
    let login = json!({ "email": email, "password": password });
    let (_, body) = call(app, post_json("/auth/login", login)).await;
    body["access_token"].as_str().unwrap().to_string()
}

pub async fn sign_up_admin(app: &Router, pool: &PgPool, name: &str) -> String {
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

pub async fn open_account(app: &Router, token: &str, deposit: i64) -> i64 {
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

pub async fn balance(app: &Router, token: &str, id: i64) -> i64 {
    let request = with_token(get(&format!("/accounts/{id}")), token);
    let (_, account) = call(app, request).await;
    account["balance_cents"].as_i64().unwrap()
}

pub async fn read_text(app: &Router, uri: &str) -> String {
    let response = app.clone().oneshot(get(uri)).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

pub fn counter(metrics: &str, name: &str) -> u64 {
    metrics
        .lines()
        .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
        .unwrap()
}

pub async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("ws://{address}/ws")
}
