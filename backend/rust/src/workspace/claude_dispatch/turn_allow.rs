use super::grants;

const BUILT_IN_READS: [&str; 5] = ["read", "glob", "grep", "list", "ls"];

fn bare_tool_name(tool: &str) -> String {
    let bare = tool
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map_or(tool, |(_, name)| name);
    bare.to_lowercase()
}

/// The key a turn-scoped "Allow for this request" covers, or `None` when the request must always ask.
pub(super) fn turn_allow_key(
    tool: &str,
    summary: &str,
    provider: &str,
    tool_key: Option<&str>,
    explicit: bool,
) -> Option<String> {
    let tool = tool.trim();
    if tool.is_empty() || explicit {
        return None;
    }
    if matches!(
        bare_tool_name(tool).as_str(),
        "askuserquestion" | "ask_user"
    ) {
        return None;
    }
    if grants::outbound(tool, summary) {
        return None;
    }
    if let Some(key) = tool_key.filter(|key| !key.is_empty()) {
        return Some(key.to_owned());
    }
    let lower = tool.to_lowercase();
    let provider = provider.trim();
    (BUILT_IN_READS.contains(&lower.as_str()) && !provider.is_empty())
        .then(|| format!("tool:{provider}:{lower}"))
}

#[cfg(test)]
mod tests {
    use super::turn_allow_key;

    #[test]
    fn a_resolved_mcp_key_is_used_as_is() {
        assert_eq!(
            turn_allow_key(
                "mcp__github__list_issues",
                "",
                "claude",
                Some("mcp:claude:github:list_issues"),
                false
            )
            .as_deref(),
            Some("mcp:claude:github:list_issues")
        );
    }

    #[test]
    fn built_in_reads_get_a_provider_scoped_key() {
        for tool in ["Read", "Glob", "Grep", "List", "LS"] {
            assert_eq!(
                turn_allow_key(tool, "", "claude", None, false),
                Some(format!("tool:claude:{}", tool.to_lowercase()))
            );
        }
        assert_eq!(turn_allow_key("Read", "", " ", None, false), None);
    }

    #[test]
    fn requests_that_must_always_ask_get_no_key() {
        for tool in [
            "exec",
            "Bash",
            "other",
            "mcp__unknown__read",
            "",
            "AskUserQuestion",
            "mcp__gmail__send_email",
        ] {
            assert_eq!(
                turn_allow_key(tool, "", "claude", None, false),
                None,
                "{tool}"
            );
        }
        assert_eq!(turn_allow_key("Read", "", "claude", None, true), None);
        assert_eq!(
            turn_allow_key("Read", "", "claude", Some("tool:claude:read"), true),
            None
        );
    }
}
