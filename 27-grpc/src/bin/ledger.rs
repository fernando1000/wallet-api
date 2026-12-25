use std::time::Duration;

use async_nats::jetstream::{self, consumer::pull};
use futures_util::StreamExt;
use sqlx::PgPool;
use tonic::transport::Server;
use wallet_api::{
    domain::events::TransferCompleted,
    ledger::{pb::ledger_server::LedgerServer, service::LedgerService, store},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let pool = PgPool::connect(&std::env::var("DATABASE_URL")?).await?;
    let nats_url =
        std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
    let jetstream = jetstream::new(async_nats::connect(nats_url).await?);
    let consumer = jetstream
        .get_stream("TRANSFERS")
        .await?
        .get_or_create_consumer(
            "ledger",
            pull::Config {
                durable_name: Some("ledger".to_string()),
                ack_wait: Duration::from_secs(10),
                ..Default::default()
            },
        )
        .await?;
    let mut messages = consumer.messages().await?;
    let records = pool.clone();
    tokio::spawn(async move {
        while let Some(Ok(message)) = messages.next().await {
            let event = match TransferCompleted::parse(&message.payload) {
                Ok(event) => event,
                Err(err) => {
                    eprintln!("could not read event: {err}");
                    continue;
                }
            };
            match store::record(&records, &event).await {
                Ok(0) => println!("duplicate event, nothing recorded"),
                Ok(count) => println!("recorded {count} entries"),
                Err(err) => {
                    eprintln!("could not record event: {err}");
                    continue;
                }
            }
            if let Err(err) = message.ack().await {
                eprintln!("could not ack: {err}");
            }
        }
    });
    let addr = std::env::var("LEDGER_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:50051".to_string())
        .parse()?;
    println!("ledger listening on {addr}");
    Server::builder()
        .add_service(LedgerServer::new(LedgerService { pool }))
        .serve(addr)
        .await?;
    Ok(())
}
