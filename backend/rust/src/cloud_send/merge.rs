//! Node's `mergeThread` (server/cloud-chat-merge.ts) with `keepSummaries`: how rows a conversation lacks are placed among the
//! rows it has, turn by turn.

use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// A row this server holds: all the merge reads of it.
pub struct Held {
    pub id: String,
    pub at: f64,
    pub role: String,
    pub parent: Option<String>,
}

pub struct Merged {
    pub added: Vec<Value>,
    pub relinked: Vec<(String, Option<String>)>,
    pub leaf: Option<String>,
}

struct Slim<'a> {
    id: &'a str,
    at: f64,
    role: &'a str,
    parent: Option<&'a str>,
}

fn sent_row(row: &Value) -> Slim<'_> {
    Slim {
        id: row["id"].as_str().unwrap_or_default(),
        at: row["at"].as_f64().unwrap_or(f64::NAN),
        role: row["role"].as_str().unwrap_or_default(),
        parent: row["parentId"].as_str().filter(|parent| !parent.is_empty()),
    }
}

fn path<'a>(rows: &[Slim<'a>], leaf: Option<&str>) -> Vec<usize> {
    let by_id: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(at, row)| (row.id, at))
        .collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut next = leaf.and_then(|id| by_id.get(id).copied());
    while let Some(at) = next {
        if !seen.insert(rows[at].id) {
            break;
        }
        out.push(at);
        next = rows[at]
            .parent
            .and_then(|parent| by_id.get(parent).copied());
    }
    out.reverse();
    out
}

fn turns<'a, 'b>(rows: impl Iterator<Item = &'b Slim<'a>>) -> Vec<Vec<&'b Slim<'a>>>
where
    'a: 'b,
{
    let mut out: Vec<Vec<&Slim>> = Vec::new();
    for row in rows {
        match out.last_mut() {
            Some(turn) if row.role != "user" => turn.push(row),
            _ => out.push(vec![row]),
        }
    }
    out
}

/// `sent` rows with their `leaf`, merged into `held` rows with theirs.
pub fn merge_thread(
    sent: &[Value],
    sent_leaf: Option<&str>,
    held: &[Held],
    held_leaf: Option<&str>,
) -> Merged {
    let have: HashSet<&str> = held.iter().map(|row| row.id.as_str()).collect();
    let added: Vec<Value> = sent
        .iter()
        .filter(|row| !have.contains(row["id"].as_str().unwrap_or_default()))
        .cloned()
        .collect();
    let unchanged = |added| Merged {
        added,
        relinked: Vec::new(),
        leaf: held_leaf.map(str::to_owned),
    };
    if added.is_empty() {
        return unchanged(added);
    }
    let from: Vec<Slim> = sent.iter().map(sent_row).collect();
    let on_path = path(&from, sent_leaf);
    let Some(first) = on_path.iter().position(|at| !have.contains(from[*at].id)) else {
        return unchanged(added);
    };
    let fresh = &on_path[first..];
    let fork = match sent[fresh[0]].get("parentId") {
        None | Some(Value::Null) => None,
        Some(Value::String(parent)) => Some(parent.as_str()),
        Some(_) => return unchanged(added),
    };
    let here: Vec<Slim> = held
        .iter()
        .map(|row| Slim {
            id: &row.id,
            at: row.at,
            role: &row.role,
            parent: row.parent.as_deref().filter(|parent| !parent.is_empty()),
        })
        .collect();
    let visible = path(&here, held_leaf);
    let after = match fork {
        None => 0,
        Some(fork) => visible
            .iter()
            .position(|at| here[*at].id == fork)
            .map_or(0, |at| at + 1),
    };
    if fresh.iter().any(|at| have.contains(from[*at].id)) || (fork.is_some() && after == 0) {
        return unchanged(added);
    }
    let here_turns = turns(visible[after..].iter().map(|at| &here[*at]));
    let fresh_turns = turns(fresh.iter().map(|at| &from[*at]));
    let (mut i, mut j) = (0, 0);
    let mut order: Vec<&Slim> = Vec::new();
    while i < here_turns.len() || j < fresh_turns.len() {
        if j >= fresh_turns.len()
            || (i < here_turns.len() && here_turns[i][0].at <= fresh_turns[j][0].at)
        {
            order.extend(&here_turns[i]);
            i += 1;
        } else {
            order.extend(&fresh_turns[j]);
            j += 1;
        }
    }
    let parents: HashMap<&str, &Option<String>> = held
        .iter()
        .map(|row| (row.id.as_str(), &row.parent))
        .collect();
    let mut placed: HashMap<&str, Option<&str>> = HashMap::new();
    let mut relinked = Vec::new();
    let mut parent = fork;
    for row in order {
        if !have.contains(row.id) {
            placed.insert(row.id, parent);
        } else if parents
            .get(row.id)
            .is_some_and(|held| held.as_deref() != parent)
        {
            relinked.push((row.id.to_owned(), parent.map(str::to_owned)));
        }
        parent = Some(row.id);
    }
    let added = added
        .into_iter()
        .map(|mut row| {
            if let Some(parent) = row["id"].as_str().and_then(|id| placed.get(id)) {
                let row: &mut Map<String, Value> =
                    row.as_object_mut().expect("a sent row is an object");
                row.insert(
                    "parentId".into(),
                    parent.map_or(Value::Null, |parent| Value::String(parent.to_owned())),
                );
            }
            row
        })
        .collect();
    Merged {
        added,
        relinked,
        leaf: parent.map(str::to_owned),
    }
}
