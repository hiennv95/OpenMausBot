use super::folder;
use serde_json::Value;
use std::fs::File;
use std::io;

pub(super) const NOT_ONE_OWNER: &str =
    "Other people can sign in here, so bots don't move to or from this place.";
const MAX_SESSIONS_BYTES: usize = 8 * 1024 * 1024;

fn list(config: &Value, key: &str, variable: &str) -> Vec<String> {
    let split = |text: &str| -> Vec<String> {
        text.split(|c: char| c == ',' || c.is_whitespace())
            .map(str::to_lowercase)
            .filter(|entry| !entry.is_empty())
            .collect()
    };
    let named = std::env::var(variable)
        .map(|value| split(&value))
        .unwrap_or_default();
    if !named.is_empty() {
        return named;
    }
    let stored = config[key].as_array().into_iter().flatten();
    split(
        &stored
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(","),
    )
}

fn sign_in(root: &File) -> io::Result<(Vec<String>, bool)> {
    let config: Value =
        omb_backend::json_input::from_slice(&super::provider_settings::read_config(root)?)
            .unwrap_or(Value::Null);
    let sign_in = &config["signIn"];
    let admins = list(sign_in, "admins", "OMB_SIGNIN_EMAILS");
    let alone = list(sign_in, "members", "OMB_SIGNIN_MEMBER_EMAILS").is_empty()
        && (admins.is_empty() || (admins.len() == 1 && !admins[0].starts_with('@')));
    Ok((admins, alone))
}

/// Node's own-home.ts `oneOwner` on a server nobody manages: no members on the sign-in list, and at most one admin, named
/// by address.
pub(super) fn one_owner(root: &File) -> io::Result<bool> {
    Ok(sign_in(root)?.1)
}

/// Node's `ownServerOwner` for a session that holds the admin scope: one owner, and the session's address, if it has one,
/// is the one admin's when the sign-in list names one.
pub(super) fn owns(root: &File, email: Option<&str>) -> io::Result<bool> {
    let (admins, alone) = sign_in(root)?;
    let email = email.map(|email| email.trim().to_lowercase());
    Ok(alone
        && email
            .filter(|email| !email.is_empty())
            .is_none_or(|email| admins.first().is_none_or(|admin| *admin == email)))
}

/// `takesMove`: one owner, and no guest link that has not ended.
pub(super) fn takes_move(root: &File, now: u64) -> io::Result<bool> {
    if !one_owner(root)? {
        return Ok(false);
    }
    match folder::read(root, "sessions.json", MAX_SESSIONS_BYTES) {
        Ok(bytes) => {
            let Ok(file) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
                return Ok(false);
            };
            let now = now as f64;
            Ok(!file["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|session| {
                    session["audience"] == "guest"
                        && session["expiresAt"].as_f64().is_none_or(|at| at > now)
                }))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}
