use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{Value, json};
use tower::util::BoxCloneSyncService;
use tower::{BoxError, Service, ServiceBuilder, ServiceExt};

use crate::app::repository::OutboxEvent;
use crate::app::webhooks::WebhookSender;
use crate::resilience::{Attempts, CircuitBreakerLayer};

#[derive(Clone)]
pub struct Delivery {
    id: i64,
    body: Value,
}

#[derive(Clone)]
struct PostWebhook {
    client: reqwest::Client,
    url: String,
}

impl Service<Delivery> for PostWebhook {
    type Response = ();
    type Error = reqwest::Error;
    type Future = Pin<Box<dyn Future<Output = Result<(), reqwest::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, delivery: Delivery) -> Self::Future {
        let request = self
            .client
            .post(&self.url)
            .header("webhook-id", delivery.id.to_string())
            .json(&delivery.body);
        Box::pin(async move {
            request.send().await?.error_for_status()?;
            Ok(())
        })
    }
}

#[derive(Clone)]
pub struct HttpWebhooks {
    service: BoxCloneSyncService<Delivery, (), BoxError>,
}

impl HttpWebhooks {
    pub fn new(url: String) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder().build()?;
        let service = ServiceBuilder::new()
            .layer(CircuitBreakerLayer::new(5, Duration::from_secs(30)))
            .retry(Attempts::new(3, Duration::from_millis(200)))
            .concurrency_limit(4)
            .timeout(Duration::from_secs(2))
            .service(PostWebhook { client, url });
        Ok(Self {
            service: BoxCloneSyncService::new(service),
        })
    }
}

impl WebhookSender for HttpWebhooks {
    async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
        let delivery = Delivery {
            id: event.id,
            body: json!({ "id": event.id, "type": event.event_type, "data": event.payload }),
        };
        self.service
            .clone()
            .oneshot(delivery)
            .await
            .map_err(|err| err.to_string())
    }
}
