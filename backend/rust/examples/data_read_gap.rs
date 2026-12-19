use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use omb_backend::harness_mcp::{Harness, Kind, router};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let golden: Value = serde_json::from_slice(
        &std::fs::read(std::env::args().nth(1).expect("Node fixture JSON path")).unwrap(),
    )
    .unwrap();
    let harness = Arc::new(Harness::new(|id| id == "fixture-bot"));
    let generation = harness.capabilities.begin_turn("fixture-thread");
    let token = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Data)
        .unwrap();
    let wrong = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Phone)
        .unwrap();
    let app = router(harness.clone());
    let mut reports = Vec::new();
    for case in golden["outcomes"].as_array().unwrap() {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/internal/data/mcp")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(case["body"].to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap())
                .unwrap();
        reports
            .push(json!({"label":case["label"],"status":status,"expectedStatus":200,"body":body}));
    }
    for (token, expected) in [(wrong.as_str(), 403), ("fixture-forged-token", 401)] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/internal/data/mcp")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
    }
    harness.capabilities.end_turn("fixture-thread", &generation);
    let response = app
        .oneshot(
            Request::post("/api/internal/data/mcp")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    println!("{}", serde_json::to_string_pretty(&reports).unwrap());
    assert!(
        reports.iter().all(|report| report["status"] == 200),
        "functional Data reads and denied-mutation tool results must match pinned Node"
    );
}
