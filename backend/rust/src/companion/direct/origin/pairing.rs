use super::super::endpoints::PairingEndpoint;
use super::{Peer, State, authorize_locked};
use crate::devices::{PairingError, PairingRegistration, PublicDevice};
use axum::{
    Json,
    body::{Body, to_bytes},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use hyper::body::Incoming;
use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;
use tokio::{sync::watch, time::timeout};

const MAX_PAIR_BODY: usize = 64 * 1024;
const PAIR_BODY_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Serialize)]
struct PairResponse<'a> {
    device: &'a PublicDevice,
    token: &'a str,
    #[serde(flatten)]
    endpoint: PairingEndpoint<'a>,
}

pub(super) async fn pair(
    state: &Arc<State>,
    identity: &watch::Sender<Peer>,
    parts: Parts,
    incoming: Incoming,
) -> Response {
    let invalid = |message| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": message, "code": "pairing_bad_request"
            })),
        )
            .into_response()
    };
    let bytes = match timeout(
        PAIR_BODY_DEADLINE,
        to_bytes(Body::new(incoming), MAX_PAIR_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return invalid("body too large"),
        Err(_) => return invalid("request timed out"),
    };
    let text = String::from_utf8_lossy(&bytes);
    let body: Value = if text.trim().is_empty() {
        Value::Null
    } else {
        match crate::json_input::from_str(text.trim()) {
            Ok(body) => body,
            Err(_) => return invalid("invalid JSON body"),
        }
    };
    let credential = body
        .get("credential")
        .filter(|value| !value.is_null())
        .or_else(|| body.get("code"));
    let (Some(credential), Some(name)) = (plain(credential), plain(body.get("deviceName"))) else {
        return invalid("invalid pairing request");
    };
    let Ok(now) = super::super::now_ms() else {
        return failed();
    };
    let Ok(mut registry) = state.store.lock() else {
        return failed();
    };
    if let Err((status, error)) = authorize_locked(
        &mut registry,
        identity,
        &parts.method,
        &parts.uri,
        &parts.headers,
    ) {
        return (status, Json(json!({ "error": error }))).into_response();
    }
    let redeemed = match registry.devices.redeem_encrypted_pairing(
        &credential,
        &name,
        body.get("pairRequestId").and_then(Value::as_str),
        body.get("replacesToken").and_then(Value::as_str),
        now,
    ) {
        Ok(redeemed) => redeemed,
        Err(error) => return refusal(error),
    };
    identity.send_replace(registry.device_peer(redeemed.receipt.device.id.clone()));
    if let PairingRegistration::Created { replaced_device } = redeemed.registration {
        if let Some(id) = replaced_device {
            registry.detach_device(&id);
        }
        state.track_unconfirmed(&mut registry, &redeemed.receipt.device.id);
    }
    let receipt = redeemed.receipt;
    (
        StatusCode::CREATED,
        Json(PairResponse {
            device: &receipt.device,
            token: receipt.token(),
            endpoint: state.pairing_endpoint(receipt.device.routes),
        }),
    )
        .into_response()
}

fn plain(value: Option<&Value>) -> Option<Cow<'_, str>> {
    match value {
        None | Some(Value::Null) => Some(Cow::Borrowed("")),
        Some(Value::String(value)) => Some(Cow::Borrowed(value)),
        Some(value @ Value::Number(_)) => Some(Cow::Owned(value.to_string())),
        _ => None,
    }
}

fn failed() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "could not complete the pairing", "code": "pairing_failed"
        })),
    )
        .into_response()
}

fn refusal(error: PairingError) -> Response {
    let code = error.code();
    let message = match error {
        PairingError::NotOpen => {
            "no pairing is in progress — open Phone settings on your computer".into()
        }
        PairingError::TooMany => "too many incorrect codes — start pairing again".into(),
        PairingError::WrongCredential => "that pairing credential is not right".into(),
        PairingError::DeviceLimit => {
            "too many paired devices — remove an old phone on your computer first".into()
        }
        PairingError::Failed(error) => format!("could not save the pairing: {error}"),
    };
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": message, "code": code })),
    )
        .into_response()
}
