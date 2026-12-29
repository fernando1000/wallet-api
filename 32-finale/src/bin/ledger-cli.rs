use tonic::{Status, transport::Channel};
use wallet_api::ledger::pb::{GetBalanceRequest, ListEntriesRequest, ledger_client::LedgerClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(command), Some(account_id)) = (args.next(), args.next()) else {
        return Err("usage: ledger-cli <balance|entries> <account_id>".into());
    };
    let account_id: i64 = account_id.parse()?;
    let url = std::env::var("LEDGER_URL").unwrap_or_else(|_| "http://localhost:50051".to_string());
    let mut client = LedgerClient::connect(url).await?;
    let result = match command.as_str() {
        "balance" => balance(&mut client, account_id).await,
        "entries" => entries(&mut client, account_id).await,
        other => return Err(format!("unknown command: {other}").into()),
    };
    if let Err(status) = result {
        eprintln!("{:?}: {}", status.code(), status.message());
    }
    Ok(())
}

async fn balance(client: &mut LedgerClient<Channel>, account_id: i64) -> Result<(), Status> {
    let reply = client
        .get_balance(GetBalanceRequest { account_id })
        .await?
        .into_inner();
    println!(
        "account {}: {} from {} entries",
        reply.account_id,
        money(reply.balance_cents),
        reply.entry_count
    );
    Ok(())
}

async fn entries(client: &mut LedgerClient<Channel>, account_id: i64) -> Result<(), Status> {
    let mut stream = client
        .list_entries(ListEntriesRequest { account_id })
        .await?
        .into_inner();
    while let Some(entry) = stream.message().await? {
        println!(
            "transfer {}: {} at {}",
            entry.transfer_id,
            money(entry.amount_cents),
            entry.occurred_at
        );
    }
    Ok(())
}

fn money(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}
