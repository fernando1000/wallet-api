use std::time::Duration;

use secrecy::ExposeSecret;
use sqlx::postgres::PgPoolOptions;
use tokio::signal::unix::{SignalKind, signal};
use tokio::{net::TcpListener, sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;
use wallet_api::{
    app::{
        jobs::{cleanup_keys, receipt_worker, webhook_dispatcher},
        live::Live,
    },
    config::Config,
    http::{JwtKeys, RateLimiter, Readiness, router},
    infra::{
        cache::{Cache, CachedAccountRepository},
        events::{EventRelay, event_relay},
        postgres::{PgAccountRepository, PgUserRepository},
        proofs::DiskProofs,
        webhooks::HttpWebhooks,
    },
    telemetry,
};

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let config = Config::from_env().unwrap_or_else(|err| {
        eprintln!("configuration error: {err}");
        std::process::exit(1);
    });
    telemetry::init(config.env);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&config.database_url)
        .await
        .expect("failed to connect to Postgres");
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        sqlx::migrate!()
            .run(&pool)
            .await
            .expect("failed to run migrations");
        tracing::info!("migrations applied");
        return;
    }
    let listener = TcpListener::bind(("0.0.0.0", config.port)).await.unwrap();
    let user_repo = PgUserRepository::new(pool.clone());
    let account_repo = PgAccountRepository::new(pool.clone());
    let keys = JwtKeys::new(config.jwt_secret.expose_secret().as_bytes()).unwrap_or_else(|err| {
        eprintln!("invalid JWT_SECRET: {err}");
        std::process::exit(1);
    });
    let webhooks = HttpWebhooks::new(config.webhook_url.clone()).unwrap_or_else(|err| {
        eprintln!("could not build the webhook client: {err}");
        std::process::exit(1);
    });
    let (receipts_tx, receipts_rx) = mpsc::channel(100);
    let mut background = JoinSet::new();
    background.spawn(receipt_worker(receipts_rx));
    let stop = CancellationToken::new();
    background.spawn(cleanup_keys(account_repo.clone(), stop.clone()));
    background.spawn(webhook_dispatcher(
        account_repo.clone(),
        webhooks,
        stop.clone(),
    ));
    let relay = EventRelay::connect(pool.clone(), &config.nats_url)
        .await
        .expect("failed to connect to NATS");
    background.spawn(event_relay(relay, stop.clone()));
    let cache = Cache::connect(&config.redis_url, Duration::from_secs(60))
        .await
        .expect("failed to connect to Redis");
    let readiness = Readiness::new(pool.clone(), Some(cache.clone()));
    let draining = readiness.clone();
    let cached_accounts = CachedAccountRepository::new(account_repo, cache);
    let limiter = RateLimiter::new(10, 1.0);
    let live = Live::new(64);
    let app = router(
        user_repo,
        cached_accounts,
        keys,
        receipts_tx,
        limiter,
        readiness,
        live.clone(),
        DiskProofs::new("uploads"),
    );
    tracing::info!(port = config.port, ?config, "starting server");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            draining.drain();
            tracing::info!("draining: /ready answers 503");
            tokio::time::sleep(Duration::from_secs(5)).await;
            live.shutdown().await;
        })
        .await
        .unwrap();
    tracing::info!("server stopped, waiting for background jobs");
    stop.cancel();
    match tokio::time::timeout(Duration::from_secs(30), background.join_all()).await {
        Ok(_) => tracing::info!("all background jobs finished"),
        Err(_) => tracing::warn!("background jobs did not finish in time"),
    }
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut terminate = signal(SignalKind::terminate()).expect("failed to listen for SIGTERM");
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutdown signal received");
}
