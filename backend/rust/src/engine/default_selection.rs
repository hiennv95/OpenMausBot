/// One engine as the new-bot default sees it: `SelectableInstance` in pinned Node's `default-model-selection.ts`.
pub struct Candidate {
    pub id: String,
    pub driver: String,
    pub custom_access: bool,
    pub free_fallback: bool,
    pub answered: Option<bool>,
    pub enabled: bool,
    pub available: bool,
    pub unverified: bool,
    pub authenticated: Option<bool>,
    pub default_model: String,
}

impl Candidate {
    fn selectable(&self) -> bool {
        self.enabled
            && self.available
            && !self.unverified
            && !crate::js_data::trim(&self.default_model).is_empty()
    }

    fn signed_out(&self) -> bool {
        !self.custom_access && self.authenticated == Some(false)
    }

    fn priority(&self) -> (u8, bool, u8) {
        let group = match (self.answered, self.free_fallback) {
            (Some(false), _) => 2,
            (_, true) => 1,
            _ => 0,
        };
        (group, self.answered != Some(true), self.tier())
    }

    fn tier(&self) -> u8 {
        if self.free_fallback {
            return 9;
        }
        if self.custom_access {
            return 8;
        }
        match self.driver.as_str() {
            "claudeAgent" => 0,
            "codex" => 2,
            "geminiAgent" | "antigravityAgent" => 4,
            "grokBuild" | "grok" => 6,
            "grokAgent" => 7,
            _ => 8,
        }
    }
}

/// Node's no-saved-choice branch as `refreshUnsetModelSelections` calls it: only ready engines are offered, so a signed-out
/// engine is never picked.
pub fn select(candidates: &[Candidate]) -> Option<(&str, &str)> {
    candidates
        .iter()
        .filter(|candidate| candidate.selectable() && !candidate.signed_out())
        .min_by_key(|candidate| candidate.priority())
        .map(|candidate| (candidate.id.as_str(), candidate.default_model.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(id: &str, driver: &str, authenticated: Option<bool>) -> Candidate {
        Candidate {
            id: id.into(),
            driver: driver.into(),
            custom_access: false,
            free_fallback: false,
            answered: None,
            enabled: true,
            available: true,
            unverified: false,
            authenticated,
            default_model: "model".into(),
        }
    }

    #[test]
    fn a_claude_account_ranks_before_a_chatgpt_plan_and_ties_keep_their_order() {
        let engines = [
            engine("codex", "codex", None),
            engine("work", "claudeAgent", None),
            engine("home", "claudeAgent", None),
        ];
        assert_eq!(select(&engines), Some(("work", "model")));
    }

    #[test]
    fn a_custom_endpoint_and_free_fallback_follow_native_plans() {
        let mut custom = engine("custom", "claudeAgent", Some(false));
        custom.custom_access = true;
        let mut free = engine("free", "opencodeGo", None);
        free.free_fallback = true;
        let engines = [
            free,
            custom,
            engine("grok", "grokAgent", Some(true)),
            engine("grok-build", "grokBuild", Some(true)),
            engine("gemini", "antigravityAgent", Some(true)),
            engine("codex", "codex", Some(true)),
        ];
        for (end, expected) in ["free", "custom", "grok", "grok-build", "gemini", "codex"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(select(&engines[..=end]), Some((expected, "model")));
        }
    }

    #[test]
    fn a_signed_out_engine_yields_to_a_ready_one_and_is_never_picked_alone() {
        let engines = [
            engine("claude", "claudeAgent", Some(false)),
            engine("codex", "codex", Some(true)),
        ];
        assert_eq!(select(&engines), Some(("codex", "model")));
        assert_eq!(select(&engines[..1]), None);
    }

    #[test]
    fn an_unavailable_unverified_disabled_or_modelless_engine_is_never_picked() {
        let mut engines = [
            engine("a", "claudeAgent", None),
            engine("b", "claudeAgent", None),
            engine("c", "claudeAgent", None),
            engine("d", "claudeAgent", None),
        ];
        engines[0].available = false;
        engines[1].unverified = true;
        engines[2].enabled = false;
        engines[3].default_model = " ".into();
        assert_eq!(select(&engines), None);
    }
}
