use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Transfer;

pub const TRANSFER_COMPLETED: &str = "transfers.completed";

#[derive(Debug, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub version: u32,
    pub data: T,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferCompletedV1 {
    pub transfer_id: i64,
    pub from_account: i64,
    pub to_account: i64,
    pub amount_cents: i64,
    pub occurred_at: DateTime<Utc>,
}

impl From<&Transfer> for Envelope<TransferCompletedV1> {
    fn from(t: &Transfer) -> Self {
        Envelope {
            version: 1,
            data: TransferCompletedV1 {
                transfer_id: t.id,
                from_account: t.from_account,
                to_account: t.to_account,
                amount_cents: t.amount_cents,
                occurred_at: t.created_at,
            },
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Party {
    pub account_id: i64,
    pub user_id: i64,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferCompletedV2 {
    pub transfer_id: i64,
    pub from: Party,
    pub to: Party,
    pub amount_cents: i64,
    pub occurred_at: DateTime<Utc>,
}

impl Envelope<TransferCompletedV2> {
    pub fn v2(t: &Transfer, from_user: i64, to_user: i64) -> Self {
        Envelope {
            version: 2,
            data: TransferCompletedV2 {
                transfer_id: t.id,
                from: Party {
                    account_id: t.from_account,
                    user_id: from_user,
                },
                to: Party {
                    account_id: t.to_account,
                    user_id: to_user,
                },
                amount_cents: t.amount_cents,
                occurred_at: t.created_at,
            },
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum TransferCompleted {
    V1(TransferCompletedV1),
    V2(TransferCompletedV2),
}

#[derive(Debug, thiserror::Error)]
pub enum EventError {
    #[error("invalid event: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unknown event version {0}")]
    UnknownVersion(u32),
}

#[derive(Deserialize)]
struct Version {
    version: u32,
}

impl TransferCompleted {
    pub fn parse(bytes: &[u8]) -> Result<Self, EventError> {
        let Version { version } = serde_json::from_slice(bytes)?;
        match version {
            1 => Ok(Self::V1(serde_json::from_slice::<Envelope<_>>(bytes)?.data)),
            2 => Ok(Self::V2(serde_json::from_slice::<Envelope<_>>(bytes)?.data)),
            other => Err(EventError::UnknownVersion(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_version_1() {
        let json = br#"{"version":1,"data":{"transfer_id":7,"from_account":1,"to_account":2,"amount_cents":2500,"occurred_at":"2026-12-26T10:00:00Z"}}"#;
        let TransferCompleted::V1(event) = TransferCompleted::parse(json).unwrap() else {
            panic!("expected version 1");
        };
        assert_eq!(event.to_account, 2);
    }

    #[test]
    fn reads_version_2() {
        let json = br#"{"version":2,"data":{"transfer_id":7,"from":{"account_id":1,"user_id":10},"to":{"account_id":2,"user_id":20},"amount_cents":2500,"occurred_at":"2026-12-26T10:00:00Z"}}"#;
        let TransferCompleted::V2(event) = TransferCompleted::parse(json).unwrap() else {
            panic!("expected version 2");
        };
        assert_eq!(event.to.user_id, 20);
    }

    #[test]
    fn rejects_unknown_versions() {
        let json = br#"{"version":3,"data":{}}"#;
        assert!(matches!(
            TransferCompleted::parse(json),
            Err(EventError::UnknownVersion(3))
        ));
    }
}
