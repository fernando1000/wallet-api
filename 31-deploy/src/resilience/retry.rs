use std::time::Duration;

use tokio::time::{Sleep, sleep};
use tower::retry::Policy;

#[derive(Clone)]
pub struct Attempts {
    left: u32,
    wait: Duration,
}

impl Attempts {
    pub fn new(attempts: u32, wait: Duration) -> Self {
        Self {
            left: attempts - 1,
            wait,
        }
    }
}

impl<Req: Clone, Res, E> Policy<Req, Res, E> for Attempts {
    type Future = Sleep;

    fn retry(&mut self, _req: &mut Req, result: &mut Result<Res, E>) -> Option<Self::Future> {
        if result.is_ok() || self.left == 0 {
            return None;
        }
        self.left -= 1;
        Some(sleep(self.wait))
    }

    fn clone_request(&mut self, req: &Req) -> Option<Req> {
        Some(req.clone())
    }
}
