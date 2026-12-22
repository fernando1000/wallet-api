use axum::{
    Extension,
    extract::{
        Query,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    response::{Html, Response},
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::ApiError;
use crate::auth::{AuthUser, JwtKeys};

#[derive(Clone, Debug, Serialize)]
pub struct TransferEvent {
    pub transfer_id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    #[serde(skip)]
    pub from_user: i64,
    #[serde(skip)]
    pub to_user: i64,
}

#[derive(Clone)]
pub struct Live {
    events: broadcast::Sender<TransferEvent>,
    closing: CancellationToken,
    sockets: TaskTracker,
}

impl Live {
    pub fn new(capacity: usize) -> Self {
        let (events, _) = broadcast::channel(capacity);
        Self {
            events,
            closing: CancellationToken::new(),
            sockets: TaskTracker::new(),
        }
    }

    pub fn publish(&self, event: TransferEvent) {
        // Err only means nobody is connected right now.
        let _ = self.events.send(event);
    }

    pub async fn shutdown(&self) {
        self.closing.cancel();
        self.sockets.close();
        self.sockets.wait().await;
    }
}

#[derive(Deserialize)]
pub struct WsParams {
    token: String,
}

pub async fn connect(
    Extension(keys): Extension<JwtKeys>,
    Extension(live): Extension<Live>,
    Query(params): Query<WsParams>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let user = AuthUser::from_token(&keys, &params.token)?;
    tracing::info!(user_id = user.id, "live client connected");
    let events = live.events.subscribe();
    let closing = live.closing.clone();
    Ok(ws.on_upgrade(move |socket| {
        live.sockets
            .track_future(push_transfers(socket, events, user.id, closing))
    }))
}

async fn push_transfers(
    mut socket: WebSocket,
    mut events: broadcast::Receiver<TransferEvent>,
    user_id: i64,
    closing: CancellationToken,
) {
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) if event.from_user == user_id || event.to_user == user_id => {
                    let text = serde_json::to_string(&event).unwrap();
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(user_id, missed, "live client fell behind");
                    let text = format!(r#"{{"missed":{missed}}}"#);
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            _ = closing.cancelled() => {
                let frame = CloseFrame {
                    code: close_code::AWAY,
                    reason: "server shutting down".into(),
                };
                let _ = socket.send(Message::Close(Some(frame))).await;
                break;
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    tracing::info!(user_id, "live client disconnected");
}

pub async fn page() -> Html<&'static str> {
    Html(include_str!("../static/live.html"))
}
