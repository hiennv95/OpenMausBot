//! What a turn left in its conversation, as the coordinator record keeps it (pinned Node server/turn-outcome.ts
//! `turnEvidence`, `outwardActions`).
use crate::workspace::claude_dispatch::outbound;
use omb_backend::runtime_record::envelope::clip_line;
use serde_json::{Value, json};

const ERROR_CHARS: usize = 200;
const ERRORS_KEPT: usize = 3;

fn outward(tools: &[&Value]) -> Vec<String> {
    let shell = regex::Regex::new(
        r"(?i)^(?:mcp__[A-Za-z0-9_-]+?__)?(?:bash|shell|exec|run_command|execute_command|run_shell_command|run_terminal_cmd|terminal|COMPOSIO_REMOTE_BASH_TOOL)$",
    )
    .expect("shell names");
    let git = regex::Regex::new(r"(?-u:\b)git\s+(commit|push)(?-u:\b)").expect("git");
    let money = regex::Regex::new(r"(?i)(?-u:\b)(pay|payment|charge|refund|transfer)(?-u:\b)")
        .expect("money");
    let mut labels: Vec<String> = Vec::new();
    let mut add = |label: String| {
        if !labels.contains(&label) {
            labels.push(label);
        }
    };
    for tool in tools {
        let tool = &tool["tool"];
        let name = tool["name"].as_str().unwrap_or("");
        if tool["ok"] == false {
            continue;
        }
        if outbound(name, "") {
            add(name.to_owned());
            continue;
        }
        if !shell.is_match(name) {
            continue;
        }
        let command = ["input", "summary"]
            .iter()
            .filter_map(|key| tool[key].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for found in git.captures_iter(&command) {
            add(format!("git {}", &found[1]));
        }
        for found in money.captures_iter(&command) {
            add(found[1].to_lowercase());
        }
    }
    labels
}

/// `rows` are the conversation's rows since the turn began.
pub(super) fn evidence(rows: &[Value]) -> Value {
    let tools: Vec<&Value> = rows
        .iter()
        .filter(|row| {
            row["role"] == "bot"
                && row["kind"] == "activity"
                && row["tool"].is_object()
                && row["roomRequest"]["phase"] != "result"
        })
        .collect();
    let counted = |row: &&&Value| row["tool"]["itemId"].is_string();
    let mut errors: Vec<String> = tools
        .iter()
        .filter(|row| row["tool"]["ok"] == false)
        .map(|row| {
            let tool = &row["tool"];
            let name = tool["name"].as_str().unwrap_or("");
            let first = tool["itemId"]
                .is_string()
                .then(|| tool["output"].as_str())
                .flatten()
                .and_then(|output| output.split('\n').find(|line| !line.trim().is_empty()));
            clip_line(
                &first.map_or_else(|| name.to_owned(), |line| format!("{name}: {line}")),
                ERROR_CHARS,
            )
        })
        .collect();
    errors.drain(..errors.len().saturating_sub(ERRORS_KEPT));
    let mut evidence = json!({
        "toolCalls": tools.iter().filter(counted).count(),
        "okToolCalls": tools.iter().filter(|row| row["tool"]["ok"] != false && counted(row)).count(),
        "errors": errors,
    });
    let labels = outward(&tools);
    if !labels.is_empty() {
        evidence["outward"] = json!(labels);
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, ok: bool, item: Option<&str>, output: &str) -> Value {
        let mut tool = json!({"name": name, "ok": ok, "output": output});
        if let Some(item) = item {
            tool["itemId"] = json!(item);
        }
        json!({"role": "bot", "kind": "activity", "tool": tool})
    }

    #[test]
    fn counts_the_tools_that_ran_and_names_the_first_line_of_what_failed() {
        let rows = [
            json!({"role": "user", "kind": "text", "text": "x"}),
            tool("Sent to cloud", true, None, ""),
            tool("coordinate_bots", true, Some("a"), "fine"),
            tool("coordinate_bots", false, Some("b"), "\n\n[\n  {"),
            tool("Bash", false, None, "ignored"),
        ];
        assert_eq!(
            evidence(&rows),
            json!({"toolCalls": 2, "okToolCalls": 1, "errors": ["coordinate_bots: [", "Bash"]})
        );
    }

    #[test]
    fn a_commit_a_push_or_a_payment_in_a_shell_is_outward() {
        let mut shell = tool("Bash", true, Some("c"), "");
        shell["tool"]["input"] = json!("git push && git commit -m pay");
        assert_eq!(
            evidence(&[shell])["outward"],
            json!(["git push", "git commit", "pay"])
        );
    }
}
