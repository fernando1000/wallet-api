mod common;

use axum::{body::Body, http::Request, http::StatusCode};
use common::*;

fn statement(lines: usize) -> String {
    let mut text = String::from("date,reference,amount,description\n");
    for i in 0..lines {
        text.push_str(&format!("2026-12-01,TX-{i},1.00,\"Payment \"\"{i}\"\"\"\n"));
    }
    text.push_str("2026-12-02,TX-X,ten,Oops\n");
    text
}

fn import(id: i64, body: String) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/accounts/{id}/imports"))
        .header("content-type", "text/csv")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn importing_twice_adds_the_money_once() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let token = sign_up(&app, "Alice").await;
    let id = open_account(&app, &token, 0).await;
    let file = statement(50_000);
    assert!(file.len() > 2 * 1024 * 1024);

    let (status, report) = call(&app, with_token(import(id, file.clone()), &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["imported"], 50_000);
    assert_eq!(report["duplicates"], 0);
    assert_eq!(report["rejected"][0]["line"], 50_002);
    assert_eq!(report["rejected"][0]["reason"], "amount is not like 12.34");

    let (_, again) = call(&app, with_token(import(id, file), &token)).await;
    assert_eq!(again["imported"], 0);
    assert_eq!(again["duplicates"], 50_000);
    assert_eq!(balance(&app, &token, id).await, 5_000_000);
}
