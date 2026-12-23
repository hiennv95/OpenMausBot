use super::{
    ConversationWrites, DISMISSED_QUESTION, Dispatch, SendOrigin, TurnTarget, TurnText, answered,
    asks::by_person, error, publish_row,
};
use crate::{
    desktop::FixturePeer,
    workspace::{
        history::SendReceipt,
        turn_target::{dispatch_unavailable, no_engine_refusal, pause_refusal},
        turn_text::{FollowUp, Reply},
    },
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use omb_backend::registry::DesktopSendId;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io;

/// An answer to a card no running turn is waiting on.
pub(super) struct LateAnswer {
    pub request_id: String,
    pub message: Option<String>,
    pub dismiss: bool,
    pub words: bool,
    pub peer: FixturePeer,
}

/// A question outlives the turn that asked it; a permission request does not.
fn is_question(card: &Value) -> bool {
    card["requestType"] == "question"
        || !card["questionRequest"].is_null()
        || [
            "requestType",
            "tool",
            "routineRequest",
            "skillRequest",
            "skillBatch",
            "profileRequest",
            "modelRequest",
            "teamSetupRequest",
        ]
        .iter()
        .all(|key| card[*key].is_null())
}

fn settled(card: &Value) -> bool {
    card["dismissed"] == true
        || (!card["answered"].is_null() && card["answeredBy"]["kind"] != "bot")
}

fn conflict(message: &'static str) -> Response {
    error(StatusCode::CONFLICT, message)
}

impl Dispatch {
    pub(super) fn answer_late(
        self,
        conversations: ConversationWrites,
        target: TurnTarget,
        late: LateAnswer,
    ) -> Response {
        let history = conversations.history.clone();
        let find = || history.card_message(&target.thread, &late.request_id);
        let row = match find() {
            Ok(Some(row)) if is_question(&row["card"]) => row,
            Ok(_) => return answered("unavailable"),
            Err(_) => return dispatch_unavailable(),
        };
        let patch = |row: &Value| -> io::Result<()> {
            let held = conversations.writable.lease.blocking_lock();
            conversations
                .writable
                .messages
                .settle_permission_card(&held, &target.thread, row)?;
            let mut state = conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            publish_row(
                &conversations,
                &target,
                &mut state,
                "message.patch",
                row,
                row,
            );
            Ok(())
        };
        if late.dismiss || late.message.as_deref() == Some(DISMISSED_QUESTION) {
            if row["card"]["answered"] != "answer" || row["card"]["dismissed"] == true {
                return conflict("answer this question before dismissing it");
            }
            let mut row = row;
            row["card"]["dismissed"] = json!(true);
            return match patch(&row) {
                Ok(()) => Json(json!({ "ok": true, "dismissed": true })).into_response(),
                Err(_) => dispatch_unavailable(),
            };
        }
        if !late.words {
            return answered("unavailable");
        }
        let answer = late.message.as_deref().unwrap_or_default().trim();
        if answer.is_empty() {
            return error(StatusCode::BAD_REQUEST, "a question answer is required");
        }
        let digest = Sha256::digest(format!("{}:{}", target.thread, late.request_id));
        let digest: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let send_id = DesktopSendId::parse(format!("late-question-{digest}"))
            .expect("a digest makes a valid send ID");
        let text = TurnText {
            text: answer.to_owned(),
            context: None,
            line: None,
            reply: Some(Reply {
                id: row["id"].as_str().expect("stored message ID").to_owned(),
                lead: String::new(),
            }),
        };
        let queued = match history.receipt(&target.bot_id, &target.thread, send_id.as_str()) {
            Ok(SendReceipt::Accepted(sent)) if text.matches_receipt(&sent) => false,
            Ok(SendReceipt::Accepted(_)) => {
                return conflict("this question already has a different recorded answer");
            }
            Ok(SendReceipt::Queued(item))
                if item.text.text == text.text
                    && item.text.reply.as_ref().map(|reply| &reply.id)
                        == text.reply.as_ref().map(|reply| &reply.id) =>
            {
                true
            }
            Ok(SendReceipt::Queued(_)) => {
                return conflict("this question already has a different queued answer");
            }
            Ok(_) if settled(&row["card"]) => {
                return conflict("this question has already been answered");
            }
            Ok(_) => {
                let held = conversations.writable.lease.clone().blocking_lock_owned();
                let workspace = &conversations.app.workspace;
                if let Some(refusal) = pause_refusal(workspace, &held, &target.bot_id)
                    .or_else(|| no_engine_refusal(workspace, &held, &target))
                {
                    return refusal;
                }
                let sent = self.start(
                    conversations.clone(),
                    held,
                    target.clone(),
                    text,
                    SendOrigin {
                        send_id: Some(&send_id),
                        follow_up: Some(FollowUp::Queue),
                        peer: late.peer,
                    },
                );
                if sent.status() != StatusCode::ACCEPTED {
                    return sent;
                }
                matches!(
                    history.receipt(&target.bot_id, &target.thread, send_id.as_str()),
                    Ok(SendReceipt::Queued(_))
                )
            }
            Err(_) => return dispatch_unavailable(),
        };
        let written = find().and_then(|latest| {
            let Some(mut latest) = latest.filter(|latest| !settled(&latest["card"])) else {
                return Ok(());
            };
            let card = latest["card"].as_object_mut().expect("question card");
            card.remove("answeredBy");
            card.insert("answered".into(), json!("answer"));
            card.insert("answeredText".into(), json!(answer));
            card.insert("dismissed".into(), json!(false));
            patch(&latest)?;
            if row["card"]["answered"].is_null() && row["card"]["expired"] != true {
                patch(&by_person(&latest))?;
            }
            Ok(())
        });
        if let Err(cause) = written {
            eprintln!("Claude dispatch: could not mark the question answered: {cause}");
        }
        let mut body = json!({ "ok": true, "outcome": "answered", "late": true });
        if queued {
            body["queued"] = json!(true);
        }
        Json(body).into_response()
    }
}
