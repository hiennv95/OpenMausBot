use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use omb_backend::harness_mcp::{Harness, Kind, Roster, RosterSource, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const BOT: &str = "asker";
const THREAD: &str = "asker-thread";

struct Stub {
    bots: Option<Vec<Value>>,
    api_thread: bool,
}

impl RosterSource for Stub {
    fn roster(&self) -> Option<Roster> {
        self.bots.clone().map(|bots| Roster {
            bots,
            coordination: Value::Null,
            elsewhere: false,
            on_computer: false,
        })
    }

    fn bot_api_thread(&self, bot_id: &str, thread_id: &str) -> bool {
        self.api_thread && bot_id == BOT && thread_id == THREAD
    }
}

struct Rig {
    harness: Arc<Harness>,
    token: String,
    hooks: String,
    generation: String,
}

fn rig(stub: Stub) -> Rig {
    let harness = Arc::new(Harness::new(|id| id == BOT).with_roster(stub));
    let generation = harness.capabilities.begin_turn(THREAD);
    let token = |kind| {
        format!(
            "Bearer {}",
            harness
                .capabilities
                .mint(BOT, THREAD, &generation, kind)
                .unwrap()
        )
    };
    Rig {
        token: token(Kind::Agents),
        hooks: token(Kind::Hooks),
        generation,
        harness,
    }
}

impl Rig {
    async fn get(&self, path: &str, authorization: &str) -> (StatusCode, Value) {
        let response = router(Arc::clone(&self.harness))
            .oneshot(
                Request::get(path)
                    .header("authorization", authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

fn bots() -> Vec<Value> {
    vec![
        json!({"id": BOT, "name": "Asker", "tasks": [{"threadId": THREAD}]}),
        json!({"id": "peer", "name": "Peer", "modelSelection": {"model": "m"}}),
        json!({"id": "gone", "name": "Gone", "hidden": true}),
    ]
}

#[tokio::test]
async fn the_token_names_the_bot_and_a_hidden_bot_is_not_listed() {
    let rig = rig(Stub {
        bots: Some(bots()),
        api_thread: false,
    });
    let (status, body) = rig.get("/api/internal/agents", &rig.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["bots"].as_array().unwrap().len(), 1);
    assert_eq!(body["bots"][0]["id"], "peer");
    assert_eq!(body["bots"][0]["model"], "m");
}

#[tokio::test]
async fn a_caller_that_names_another_bot_or_conversation_or_kind_is_refused() {
    let rig = rig(Stub {
        bots: Some(bots()),
        api_thread: false,
    });
    for (path, authorization, status) in [
        (
            "/api/internal/agents?self=peer",
            &rig.token,
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/internal/agents?botId=peer",
            &rig.token,
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/internal/agents?fromBotId=peer",
            &rig.token,
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/internal/agents?fromThreadId=other",
            &rig.token,
            StatusCode::FORBIDDEN,
        ),
        ("/api/internal/agents", &rig.hooks, StatusCode::FORBIDDEN),
        (
            "/api/internal/agents",
            &"Bearer forged".to_owned(),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        assert_eq!(rig.get(path, authorization).await.0, status, "{path}");
    }
    assert_eq!(
        rig.get("/api/internal/agents?self=asker", &rig.token)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_ended_turn_is_refused() {
    let rig = rig(Stub {
        bots: Some(bots()),
        api_thread: false,
    });
    rig.harness.capabilities.end_turn(THREAD, &rig.generation);
    assert_eq!(
        rig.get("/api/internal/agents", &rig.token).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_bot_api_conversation_gets_no_list_but_may_still_reach_its_results() {
    let rig = rig(Stub {
        bots: Some(bots()),
        api_thread: true,
    });
    let (status, body) = rig.get("/api/internal/agents", &rig.token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        "This call came in through the Bot API, so it can only answer from what this bot already knows."
    );
    assert_eq!(
        rig.get(
            "/api/internal/tool-result?id=r-00000000-0000-4000-8000-000000000000",
            &rig.token
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn an_unreadable_roster_and_an_unsupported_one_give_no_list() {
    let none = rig(Stub {
        bots: None,
        api_thread: false,
    });
    assert_eq!(
        none.get("/api/internal/agents", &none.token).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let mut shared = bots();
    shared[1]["visibility"] = json!("admins");
    let shared = rig(Stub {
        bots: Some(shared),
        api_thread: false,
    });
    let (status, body) = shared.get("/api/internal/agents", &shared.token).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["error"].as_str().unwrap().contains("bot visibility"));
}

#[tokio::test]
async fn without_a_roster_source_the_route_stays_not_ported() {
    let harness = Arc::new(Harness::new(|id| id == BOT));
    let generation = harness.capabilities.begin_turn(THREAD);
    let token = harness
        .capabilities
        .mint(BOT, THREAD, &generation, Kind::Agents)
        .unwrap();
    let response = router(harness)
        .oneshot(
            Request::get("/api/internal/agents")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn the_bot_api_fence_refuses_exactly_what_pinned_nodes_fence_module_refuses() {
    let golden: Value = serde_json::from_str(include_str!("fixtures/bot-api-fence.json")).unwrap();
    let rig = rig(Stub {
        bots: Some(bots()),
        api_thread: true,
    });
    for row in golden["table"].as_array().unwrap() {
        let (method, path) = (
            row["method"].as_str().unwrap(),
            row["path"].as_str().unwrap(),
        );
        let response = router(Arc::clone(&rig.harness))
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", &rig.token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let fenced = status == StatusCode::FORBIDDEN
            && (method == "HEAD"
                || serde_json::from_slice::<Value>(&bytes)
                    .is_ok_and(|body| body["error"] == golden["refusal"]));
        assert_eq!(fenced, row["refused"].as_bool().unwrap(), "{method} {path}");
    }
}
