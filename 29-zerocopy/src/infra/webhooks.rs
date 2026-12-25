use std::time::Duration;

use serde_json::json;

use crate::app::repository::OutboxEvent;
use crate::app::webhooks::WebhookSender;
use crate::timer::timeout;

#[derive(Clone)]
pub struct HttpWebhooks {
    client: reqwest::Client,
    url: String,
}

impl HttpWebhooks {
    pub fn new(url: String) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder().build()?;
        Ok(Self { client, url })
    }
}

impl WebhookSender for HttpWebhooks {
    async fn send(&self, event: &OutboxEvent) -> Result<(), String> {
        let body = json!({ "id": event.id, "type": event.event_type, "data": event.payload });
        let request = self
            .client
            .post(&self.url)
            .header("webhook-id", event.id.to_string())
            .json(&body)
            .send();
        timeout(Duration::from_secs(2), request)
            .await
            .map_err(|_| "timed out after 2s".to_string())?
            .and_then(|response| response.error_for_status())
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}
