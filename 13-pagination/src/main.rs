use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use wallet_api::{
    JwtKeys,
    config::Config,
    repository::{PgAccountRepository, PgUserRepository},
    router, telemetry,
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
    sqlx::migrate!()
        .run(&pool)
        .await
        .expect("failed to run migrations");
    let listener = TcpListener::bind(("0.0.0.0", config.port)).await.unwrap();
    let user_repo = PgUserRepository::new(pool.clone());
    let account_repo = PgAccountRepository::new(pool);
    let keys = JwtKeys::new(config.jwt_secret.as_bytes()).unwrap_or_else(|err| {
        eprintln!("invalid JWT_SECRET: {err}");
        std::process::exit(1);
    });
    let app = router(user_repo, account_repo, keys);
    tracing::info!(port = config.port, env = ?config.env, "starting server");
    axum::serve(listener, app).await.unwrap();
}
