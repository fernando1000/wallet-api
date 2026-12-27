mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode, header::CONTENT_TYPE},
};
use tower::ServiceExt;

use common::*;

fn put_pdf(uri: &str, bytes: Vec<u8>, token: &str) -> Request<Body> {
    let request = Request::builder()
        .method("PUT")
        .uri(uri)
        .body(Body::from(bytes))
        .unwrap();
    with_token(request, token)
}

#[tokio::test]
async fn statement_streams_every_transfer_as_csv() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    send(&app, &alice_token, alice, bob, 2500).await;
    send(&app, &alice_token, alice, bob, 700).await;
    let uri = format!("/accounts/{alice}/statement.csv");
    let response = app
        .clone()
        .oneshot(with_token(get(&uri), &alice_token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/csv");
    let csv = String::from_utf8(read_bytes(response).await).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        "id,from_account,to_account,amount_cents,created_at"
    );
    assert!(lines[1].contains(",2500,"));
    assert!(lines[2].contains(",700,"));
}

#[tokio::test]
async fn proof_is_stored_and_read_back() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = send(&app, &alice_token, alice, bob, 2500).await;
    let uri = format!("/transfers/{transfer}/proof");
    let pdf = b"%PDF-1.4 a tiny receipt".to_vec();
    let (status, _) = call(&app, put_pdf(&uri, pdf.clone(), &alice_token)).await;
    assert_eq!(status, StatusCode::CREATED);
    let response = app
        .clone()
        .oneshot(with_token(get(&uri), &bob_token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(read_bytes(response).await, pdf);
    let carol_token = sign_up(&app, "Carol").await;
    let (status, _) = call(&app, with_token(get(&uri), &carol_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn proof_rejects_big_files_and_other_formats() {
    let (app, _pool, _receipts, _container) = spawn_app().await;
    let alice_token = sign_up(&app, "Alice").await;
    let alice = open_account(&app, &alice_token, 10000).await;
    let bob_token = sign_up(&app, "Bob").await;
    let bob = open_account(&app, &bob_token, 0).await;
    let transfer = send(&app, &alice_token, alice, bob, 2500).await;
    let uri = format!("/transfers/{transfer}/proof");
    let mut big = b"%PDF-1.4".to_vec();
    big.resize(6 * 1024 * 1024, b'0');
    let (status, body) = call(&app, put_pdf(&uri, big, &alice_token)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["code"], "proof_too_large");
    let png = b"\x89PNG not a receipt".to_vec();
    let (status, _) = call(&app, put_pdf(&uri, png, &alice_token)).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let (status, _) = call(&app, with_token(get(&uri), &alice_token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
