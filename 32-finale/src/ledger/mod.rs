pub mod pb {
    tonic::include_proto!("ledger.v1");
}

pub mod service;
pub mod store;
