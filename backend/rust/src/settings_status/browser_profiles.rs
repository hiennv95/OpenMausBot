use crate::js_data::{is_whitespace, trim};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use url::Url;

const MAX_PROFILES: usize = 20;
const MAX_ID: usize = 40;

struct Profile<'a> {
    id: &'a str,
    name: &'a str,
    requested_partition: &'a str,
    chrome: bool,
    attached: bool,
}

fn profile_id(raw: &Value) -> Option<&str> {
    let id = raw.as_str()?;
    (!id.is_empty()
        && id.len() <= MAX_ID
        && id != "guest"
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some(id)
}

fn valid_cdp_target(target: &str) -> bool {
    let target = trim(target);
    if target.len() <= 5 && target.bytes().all(|byte| byte.is_ascii_digit()) {
        return target.parse::<u16>().is_ok_and(|port| port != 0);
    }
    if target.chars().take(2049).count() > 2048 || target.chars().any(is_whitespace) {
        return false;
    }
    let Some((scheme, authority)) = target.split_once("://") else {
        return false;
    };
    !authority.is_empty()
        && matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "ws" | "wss"
        )
        && Url::parse(target).is_ok()
}

fn profile(raw: &Value) -> Option<Profile<'_>> {
    let id = profile_id(&raw["id"])?;
    let name = trim(raw["name"].as_str()?);
    if name.is_empty() || name.chars().take(41).count() > 40 {
        return None;
    }
    let requested_partition = profile_id(&raw["partitionId"]).unwrap_or(id);
    let chrome = raw["browser"] == "chrome";
    // A damaged explicit CDP address must never become an attachment to local Chrome.
    let attached = match raw.get("cdpUrl") {
        Some(value) if chrome && valid_cdp_target(value.as_str()?) => true,
        Some(_) => return None,
        None => false,
    };
    Some(Profile {
        id,
        name,
        requested_partition,
        chrome,
        attached,
    })
}

fn suffixed_id(base: &str, unavailable: &mut HashSet<String>) -> String {
    for suffix in 2.. {
        let ending = format!("-{suffix}");
        let stem = &base[..base.len().min(MAX_ID - ending.len())];
        let id = format!("{stem}{ending}");
        if unavailable.insert(id.clone()) {
            return id;
        }
    }
    unreachable!("bounded browser profile count");
}

fn winners(keys: &[String], prefers: impl Fn(usize, usize) -> bool) -> HashMap<&str, usize> {
    let mut winners = HashMap::new();
    for (index, key) in keys.iter().enumerate() {
        winners
            .entry(key.as_str())
            .and_modify(|owner| {
                if prefers(index, *owner) {
                    *owner = index;
                }
            })
            .or_insert(index);
    }
    winners
}

fn effective_partition<'a>(
    index: usize,
    profiles: &[Profile<'a>],
    partition_keys: &[String],
    owners: &HashMap<&str, usize>,
    canonical: &'a [String],
) -> &'a str {
    if owners[partition_keys[index].as_str()] == index {
        profiles[index].requested_partition
    } else {
        &canonical[index]
    }
}

pub(super) fn status(raw: &Value) -> Vec<Value> {
    let profiles: Vec<_> = raw
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(profile)
        .take(MAX_PROFILES + 1)
        .collect();
    if profiles.len() > MAX_PROFILES {
        return Vec::new();
    }
    let ids: Vec<_> = profiles
        .iter()
        .map(|row| row.id.to_ascii_lowercase())
        .collect();
    let partitions: Vec<_> = profiles
        .iter()
        .map(|row| row.requested_partition.to_ascii_lowercase())
        .collect();
    let id_owners = winners(&ids, |index, owner| {
        profiles[index].id == ids[index] && profiles[owner].id != ids[owner]
    });
    let mut unavailable: HashSet<_> = ids.iter().chain(&partitions).cloned().collect();
    unavailable.insert("guest".to_owned());
    let mut canonical: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| {
            if id != "guest" && id_owners[id.as_str()] == index {
                id.clone()
            } else {
                suffixed_id(id, &mut unavailable)
            }
        })
        .collect();
    let partition_owners = winners(&partitions, |index, owner| {
        canonical[index] == partitions[index] && canonical[owner] != partitions[owner]
    });
    let conflicts: Vec<_> = canonical
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            profiles
                .iter()
                .enumerate()
                .any(|(other, _)| {
                    other != index
                        && effective_partition(
                            other,
                            &profiles,
                            &partitions,
                            &partition_owners,
                            &canonical,
                        )
                        .eq_ignore_ascii_case(id)
                })
                .then_some(index)
        })
        .collect();
    for index in conflicts {
        canonical[index] = suffixed_id(&ids[index], &mut unavailable);
    }
    profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| {
            let id = &canonical[index];
            let partition =
                effective_partition(index, &profiles, &partitions, &partition_owners, &canonical);
            let mut row = json!({ "id": id, "name": profile.name });
            if partition != id {
                row["partitionId"] = json!(partition);
            }
            if profile.chrome {
                row["browser"] = json!("chrome");
            }
            if profile.attached {
                row["attachedChrome"] = json!(true);
            }
            row
        })
        .collect()
}
