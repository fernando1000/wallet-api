use axum::{
    Extension,
    extract::{
        Query,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    response::{Html, Response},
};
use serde::Deserialize;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::sync::CancellationToken;

use super::auth::{AuthUser, JwtKeys};
use super::error::ApiError;
use crate::app::live::{Live, TransferEvent};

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
    let events = live.subscribe();
    let closing = live.closing();
    Ok(ws.on_upgrade(move |socket| live.track(push_transfers(socket, events, user.id, closing))))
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
    Html(include_str!("../../static/live.html"))
}
