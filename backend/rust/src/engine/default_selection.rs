/// One engine as the new-bot default sees it: `SelectableInstance` in pinned Node's `default-model-selection.ts`.
pub struct Candidate {
    pub id: String,
    pub driver: String,
    pub custom_access: bool,
    pub enabled: bool,
    pub available: bool,
    pub unverified: bool,
    pub authenticated: Option<bool>,
    pub default_model: String,
}

impl Candidate {
    fn selectable(&self) -> bool {
        self.enabled && self.available && !self.unverified && !self.default_model.trim().is_empty()
    }

    fn signed_out(&self) -> bool {
        !self.custom_access && self.authenticated == Some(false)
    }

    fn tier(&self) -> u8 {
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

/// Node's no-saved-choice branch: a ready engine in `rankAis` order, else any selectable one. No test message has
/// settled any engine here, which Node treats as not failed.
pub fn select(candidates: &[Candidate]) -> Option<(&str, &str)> {
    let best = |ready: bool| {
        candidates
            .iter()
            .filter(|candidate| candidate.selectable() && (!ready || !candidate.signed_out()))
            .min_by_key(|candidate| candidate.tier())
    };
    best(true)
        .or_else(|| best(false))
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
    fn a_signed_out_engine_yields_to_a_ready_one_but_still_beats_nothing() {
        let engines = [
            engine("claude", "claudeAgent", Some(false)),
            engine("codex", "codex", Some(true)),
        ];
        assert_eq!(select(&engines), Some(("codex", "model")));
        assert_eq!(select(&engines[..1]), Some(("claude", "model")));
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
