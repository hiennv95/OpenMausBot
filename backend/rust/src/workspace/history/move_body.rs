use super::super::projection::js_trim;
use axum::body::{Body, to_bytes};
use serde_json::Value;

const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_ON: usize = 2_000;

pub(super) const SEND: &str = "send { v: 1, state, team: { id, name } }: state \"moving\" | \"returning\" | \"moved\" | \"arrived\" | \"back\", or between places of your own \"place-moving\" | \"place-returning\" | \"place-moved\" | \"place-arrived\" | \"repoint\" (with from: the id the line names)";

pub(super) struct Place {
    pub id: String,
    pub name: String,
}

pub(super) enum Ask {
    Moving {
        team: Place,
        place: bool,
    },
    Returning {
        team: Place,
        place: bool,
    },
    Moved {
        team: Place,
        place: bool,
    },
    Arrived {
        team: Place,
        on: Vec<String>,
        place: bool,
    },
    Back(Place),
    Repoint {
        team: Place,
        from: String,
    },
}

impl Ask {
    pub(super) fn place(&self) -> bool {
        match self {
            Self::Moving { place, .. }
            | Self::Returning { place, .. }
            | Self::Moved { place, .. }
            | Self::Arrived { place, .. } => *place,
            Self::Back(_) => false,
            Self::Repoint { .. } => true,
        }
    }

    pub(super) fn begins(&self) -> bool {
        matches!(
            self,
            Self::Moving { place: true, .. }
                | Self::Returning { place: true, .. }
                | Self::Repoint { .. }
        )
    }
}

pub(super) enum Refused {
    TooLarge,
    NotJson,
    Shape,
}

pub(super) fn server_team(id: &str) -> bool {
    id.strip_prefix("place-s").is_some_and(|key| {
        key.len() == 8 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub(super) fn personal_team(id: &str) -> bool {
    id == "my-cloud"
        || id
            .strip_prefix("computer-")
            .is_some_and(|rest| !rest.is_empty())
        || server_team(id)
}

fn word_id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn name(value: &Value) -> Option<String> {
    let trimmed = js_trim(value.as_str()?);
    (1..=80)
        .contains(&trimmed.encode_utf16().count())
        .then(|| trimmed.to_owned())
}

fn place(value: &Value, allowed: impl Fn(&str) -> bool) -> Option<Place> {
    let id = value
        .get("id")?
        .as_str()
        .filter(|id| word_id(id) && allowed(id))?;
    Some(Place {
        id: id.to_owned(),
        name: name(value.get("name")?)?,
    })
}

fn on(value: &Value) -> Option<Vec<String>> {
    let keys = value.as_array().filter(|keys| keys.len() <= MAX_ON)?;
    keys.iter()
        .map(|key| {
            let key = key.as_str()?;
            let (kind, id) = key.split_once(':')?;
            (matches!(kind, "routine" | "call" | "webhook" | "app-event") && word_id(id))
                .then(|| key.to_owned())
        })
        .collect()
}

/// A desktop's hold never lapses, so the flag is only checked.
fn lapse(body: &Value) -> Option<()> {
    matches!(body.get("lapse"), None | Some(Value::Bool(_))).then_some(())
}

fn shape(body: &Value) -> Option<Ask> {
    body.get("v")?.as_f64().filter(|v| *v == 1.0)?;
    let state = body.get("state")?.as_str()?;
    let team = body.get("team")?;
    let own = |id: &str| !server_team(id);
    let ask = match state {
        "moving" => Ask::Moving {
            team: place(team, own)?,
            place: lapse(body).map(|_| false)?,
        },
        "returning" => Ask::Returning {
            team: place(team, own)?,
            place: false,
        },
        "moved" => Ask::Moved {
            team: place(team, own)?,
            place: false,
        },
        "arrived" => Ask::Arrived {
            team: place(team, own)?,
            on: on(body.get("on")?)?,
            place: false,
        },
        "back" => Ask::Back(place(team, |_| true)?),
        "place-moving" => Ask::Moving {
            team: place(team, personal_team)?,
            place: lapse(body).map(|_| true)?,
        },
        "place-returning" => Ask::Returning {
            team: place(team, personal_team)?,
            place: true,
        },
        "place-moved" => Ask::Moved {
            team: place(team, personal_team)?,
            place: true,
        },
        "place-arrived" => Ask::Arrived {
            team: place(team, personal_team)?,
            on: on(body.get("on")?)?,
            place: true,
        },
        "repoint" => Ask::Repoint {
            team: place(team, personal_team)?,
            from: body
                .get("from")?
                .as_str()
                .filter(|from| word_id(from) && personal_team(from))?
                .to_owned(),
        },
        _ => return None,
    };
    Some(ask)
}

pub(super) async fn read(body: Body) -> Result<Ask, Refused> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| Refused::TooLarge)?;
    let value: Value = if bytes.is_empty() {
        Value::Object(Default::default())
    } else {
        omb_backend::json_input::from_slice(&bytes).map_err(|_| Refused::NotJson)?
    };
    shape(&value).ok_or(Refused::Shape)
}
