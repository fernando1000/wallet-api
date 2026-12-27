use axum::{Json, Router, http::StatusCode, routing::post};
use serde::Deserialize;
use tokio::net::TcpListener;

#[derive(Deserialize)]
struct Webhook {
    id: i64,
    #[serde(rename = "type")]
    event_type: String,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().init();
    let app = Router::new().route("/webhooks", post(receive));
    let listener = TcpListener::bind(("0.0.0.0", 9000)).await.unwrap();
    tracing::info!("webhook receiver listening on port 9000");
    axum::serve(listener, app).await.unwrap();
}

async fn receive(Json(webhook): Json<Webhook>) -> StatusCode {
    if std::env::var("SLOW").is_ok() {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    }
    tracing::info!(id = webhook.id, event_type = %webhook.event_type, "webhook received");
    StatusCode::OK
}
