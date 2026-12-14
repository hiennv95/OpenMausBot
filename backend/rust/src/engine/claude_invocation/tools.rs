use super::js;

const ASK_USER: &str = "mcp__ogb__ask_user";
const ASK_SERVER: &str = "mcp__ogb";

pub(super) const BUILT_INS_NO_BOT_CAN_USE: [&str; 4] =
    ["Workflow", "ScheduleWakeup", "ReportFindings", "ListAgents"];
pub(super) const BUILT_INS_ASK_USER_REPLACES: [&str; 1] = ["AskUserQuestion"];

/// One entry of a Claude Code `permissions.deny` list. A settings file that exists but cannot be read counts as `*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyEntry {
    Rule(String),
    NotAString,
}

/// Claude Code 2.1.337 splits a rule list at commas and white space outside parentheses.
fn rules_in(entry: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut depth = 0usize;
    let mut rule = String::new();
    for c in entry.chars() {
        if c == '(' {
            depth += 1;
        }
        if c == ')' {
            depth = depth.saturating_sub(1);
        }
        if depth == 0 && (js::is_js_whitespace(c) || c == ',') {
            if !rule.is_empty() {
                rules.push(std::mem::take(&mut rule));
            }
        } else {
            rule.push(c);
        }
    }
    if !rule.is_empty() {
        rules.push(rule);
    }
    rules
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

fn rule_may_deny_ask_user(rule: &str) -> bool {
    let unbanged = rule.strip_prefix('!').unwrap_or(rule);
    let tool = unbanged.split_once('(').map_or(unbanged, |(tool, _)| tool);
    if tool == ASK_SERVER || ASK_USER.starts_with(&format!("{tool}__")) {
        return true;
    }
    glob_matches(tool, ASK_USER) || glob_matches(tool, ASK_SERVER)
}

pub(super) fn may_deny_ask_user<'a>(entries: impl IntoIterator<Item = &'a DenyEntry>) -> bool {
    entries.into_iter().any(|entry| match entry {
        DenyEntry::NotAString => true,
        DenyEntry::Rule(entry) => rules_in(entry)
            .iter()
            .any(|rule| rule_may_deny_ask_user(rule)),
    })
}

/// Claude Code's reading of N in `auto:N`.
fn claude_integer(text: &str) -> f64 {
    let value = js::trim(text);
    let short = js::utf16_len(value) <= 32;
    if short && exponent_form(value) {
        let number = js::number(value);
        return if number.is_finite() && number.fract() == 0.0 {
            number
        } else {
            f64::NAN
        };
    }
    if short && let Some(digits) = grouped_digits(value) {
        return js::parse_int(&digits);
    }
    js::parse_int(value)
}

fn exponent_form(value: &str) -> bool {
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let Some(at) = unsigned.find(['e', 'E']) else {
        return false;
    };
    let (mantissa, exponent) = (&unsigned[..at], &unsigned[at + 1..]);
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        None => digits(mantissa),
        Some((whole, fraction)) => {
            (digits(whole) && (fraction.is_empty() || digits(fraction)))
                || (whole.is_empty() && digits(fraction))
        }
    };
    mantissa_ok && digits(exponent)
}

const GROUP_SEPARATORS: [char; 5] = ['_', ',', '\u{a0}', '\u{202f}', ' '];

/// The digits of `^[+-]?\d{1,3}([_,   ])\d{3}(?:\1\d{3})*$`, separators removed.
fn grouped_digits(value: &str) -> Option<String> {
    let (sign, unsigned) = match value.chars().next() {
        Some(c @ ('+' | '-')) => (Some(c), &value[1..]),
        _ => (None, value),
    };
    let lead = unsigned.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&lead) {
        return None;
    }
    let separator = unsigned[lead..]
        .chars()
        .next()
        .filter(|c| GROUP_SEPARATORS.contains(c))?;
    let groups: Vec<&str> = unsigned[lead..].split(separator).skip(1).collect();
    if groups.is_empty()
        || !groups
            .iter()
            .all(|group| group.len() == 3 && group.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let digits: String = unsigned
        .chars()
        .filter(|c| !GROUP_SEPARATORS.contains(c))
        .collect();
    Some(sign.map_or(digits.clone(), |sign| format!("{sign}{digits}")))
}

/// `claudeToolSearchValue`: what a turn sets `ENABLE_TOOL_SEARCH` to.
pub(super) fn tool_search_value(value: Option<&str>) -> String {
    let Some(value) = value.filter(|value| !value.is_empty() && *value != "auto") else {
        return "true".to_owned();
    };
    let Some(percent) = value.strip_prefix("auto:") else {
        return value.to_owned();
    };
    let percent = claude_integer(percent);
    if percent.is_nan() || (percent > 0.0 && percent < 100.0) {
        "true".to_owned()
    } else {
        value.to_owned()
    }
}

/// `claudeToolSearchOn`, Claude Code 2.1.321's reading of the turn's value.
pub(super) fn tool_search_on(value: &str) -> bool {
    if let Some(percent) = value.strip_prefix("auto:") {
        let percent = claude_integer(percent);
        return percent.is_nan() || percent < 100.0;
    }
    !matches!(
        js::trim(value).to_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

const DEFAULT_AUTOCOMPACT_TOKENS: f64 = 200_000.0;

fn one_million_pick(model: &str) -> bool {
    let model = model.to_lowercase();
    model == "claude-sonnet-5-5[1m]"
        || model
            .strip_suffix("claude-opus-5-5[1m]")
            .is_some_and(|head| head.is_empty() || head.ends_with(['/', '.']))
}

/// `autoCompactWindow`: the `--autocompact` value, or `None` when the person turned it off.
pub(super) fn autocompact_window(setting: Option<&str>, model: Option<&str>) -> Option<String> {
    let raw = js::trim(setting.unwrap_or("")).to_lowercase();
    if raw == "off" {
        return None;
    }
    if raw == "auto" {
        return Some("auto".to_owned());
    }
    let fallback = if model.is_some_and(|model| !model.is_empty() && one_million_pick(model)) {
        1_000_000.0
    } else {
        DEFAULT_AUTOCOMPACT_TOKENS
    };
    let parsed = if raw.is_empty() {
        fallback
    } else {
        js::number(&raw)
    };
    let window = if !parsed.is_finite() || parsed <= 0.0 {
        fallback
    } else {
        parsed.floor().clamp(100_000.0, 1_000_000.0)
    };
    Some(format!("{window:.0}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_search_follows_claude_code_readings() {
        assert_eq!(tool_search_value(None), "true");
        assert_eq!(tool_search_value(Some("auto")), "true");
        assert_eq!(tool_search_value(Some("false")), "false");
        assert_eq!(tool_search_value(Some("auto:5")), "true");
        assert_eq!(tool_search_value(Some("auto:0")), "auto:0");
        assert_eq!(tool_search_value(Some("auto:100")), "auto:100");
        assert_eq!(tool_search_value(Some("auto:1e2")), "auto:1e2");
        assert_eq!(tool_search_value(Some("auto:1_000")), "auto:1_000");
        assert_eq!(tool_search_value(Some("auto:x")), "true");
        assert_eq!(tool_search_value(Some("auto: 50px")), "true");
        assert!(!tool_search_on("auto:100"));
        assert!(tool_search_on("auto:99"));
        assert!(!tool_search_on(" OFF "));
    }

    #[test]
    fn deny_rules_that_may_reach_ask_user() {
        let rule = |text: &str| DenyEntry::Rule(text.to_owned());
        assert!(may_deny_ask_user(&[rule("mcp__ogb")]));
        assert!(may_deny_ask_user(&[rule("Bash, mcp__ogb__ask_user(x)")]));
        assert!(may_deny_ask_user(&[rule("mcp__*")]));
        assert!(may_deny_ask_user(&[rule("!mcp")]));
        assert!(may_deny_ask_user(&[DenyEntry::NotAString]));
        assert!(!may_deny_ask_user(&[
            rule("Bash(rm -rf mcp__ogb)"),
            rule("WebFetch")
        ]));
    }

    #[test]
    fn autocompact_windows() {
        assert_eq!(
            autocompact_window(None, Some("claude-sonnet-5")).as_deref(),
            Some("200000")
        );
        assert_eq!(
            autocompact_window(None, Some("bedrock.claude-opus-5-5[1m]")).as_deref(),
            Some("1000000")
        );
        assert_eq!(autocompact_window(Some(" OFF"), None), None);
        assert_eq!(
            autocompact_window(Some("5"), None).as_deref(),
            Some("100000")
        );
        assert_eq!(
            autocompact_window(Some("0x30d40"), None).as_deref(),
            Some("200000")
        );
        assert_eq!(
            autocompact_window(Some("-1"), None).as_deref(),
            Some("200000")
        );
        assert_eq!(
            autocompact_window(Some("Infinity"), None).as_deref(),
            Some("200000")
        );
    }
}
