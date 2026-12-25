use std::time::Duration;

use async_nats::jetstream::{self, consumer::pull};
use futures_util::StreamExt;
use wallet_api::domain::events::TransferCompleted;

#[tokio::main]
async fn main() -> Result<(), async_nats::Error> {
    let url = std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
    let client = async_nats::connect(url).await?;
    let jetstream = jetstream::new(client);
    let stream = jetstream.get_stream("TRANSFERS").await?;
    let consumer = stream
        .get_or_create_consumer(
            "notifier",
            pull::Config {
                durable_name: Some("notifier".to_string()),
                ack_wait: Duration::from_secs(10),
                ..Default::default()
            },
        )
        .await?;
    println!("notifier: waiting for transfers");
    let mut messages = consumer.messages().await?;
    while let Some(message) = messages.next().await {
        let message = message?;
        match TransferCompleted::parse(&message.payload) {
            Ok(TransferCompleted::V1(t)) => println!(
                "account {} received {} from account {}",
                t.to_account,
                money(t.amount_cents),
                t.from_account
            ),
            Ok(TransferCompleted::V2(t)) => println!(
                "user {} received {} in account {}, from user {}",
                t.to.user_id,
                money(t.amount_cents),
                t.to.account_id,
                t.from.user_id
            ),
            Err(err) => {
                eprintln!("could not read event: {err}");
                continue;
            }
        }
        message.ack().await?;
    }
    Ok(())
}

fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}
