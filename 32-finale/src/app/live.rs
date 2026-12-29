use serde::Serialize;
use tokio::sync::broadcast;
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TrackedFuture},
};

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

    pub fn subscribe(&self) -> broadcast::Receiver<TransferEvent> {
        self.events.subscribe()
    }

    pub fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }

    pub fn track<F: Future>(&self, task: F) -> TrackedFuture<F> {
        self.sockets.track_future(task)
    }

    pub async fn shutdown(&self) {
        self.closing.cancel();
        self.sockets.close();
        self.sockets.wait().await;
    }
}
