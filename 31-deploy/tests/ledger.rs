mod common;

use chrono::Utc;
use tonic::{
    Code,
    transport::{Server, server::TcpIncoming},
};
use wallet_api::{
    domain::events::{TransferCompleted, TransferCompletedV1},
    ledger::{
        pb::{
            GetBalanceRequest, ListEntriesRequest, ledger_client::LedgerClient,
            ledger_server::LedgerServer,
        },
        service::LedgerService,
        store,
    },
};

#[tokio::test]
async fn records_once_and_serves_entries() {
    let (pool, _db) = common::start_postgres().await;
    let event = TransferCompleted::V1(TransferCompletedV1 {
        transfer_id: 7,
        from_account: 1,
        to_account: 2,
        amount_cents: 2500,
        occurred_at: Utc::now(),
    });
    assert_eq!(store::record(&pool, &event).await.unwrap(), 2);
    assert_eq!(store::record(&pool, &event).await.unwrap(), 0);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(
        Server::builder()
            .add_service(LedgerServer::new(LedgerService { pool }))
            .serve_with_incoming(TcpIncoming::from(listener)),
    );
    let mut client = LedgerClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    let balance = client
        .get_balance(GetBalanceRequest { account_id: 2 })
        .await
        .unwrap()
        .into_inner();
    assert_eq!((balance.balance_cents, balance.entry_count), (2500, 1));

    let mut entries = client
        .list_entries(ListEntriesRequest { account_id: 1 })
        .await
        .unwrap()
        .into_inner();
    let entry = entries.message().await.unwrap().unwrap();
    assert_eq!((entry.transfer_id, entry.amount_cents), (7, -2500));
    assert!(entries.message().await.unwrap().is_none());

    let missing = client
        .get_balance(GetBalanceRequest { account_id: 99 })
        .await
        .unwrap_err();
    assert_eq!(missing.code(), Code::NotFound);
}
