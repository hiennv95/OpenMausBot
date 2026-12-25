//! Keeps the turn's secrets out of every text that leaves it. Pinned Node: `secret-halves.ts`, `cut-reply-text.ts`.
use super::preview::redact_text;

/// The key and the integration secrets of one turn. Security: everything shown, logged or kept goes through `safe`.
#[derive(Default)]
pub(super) struct Secrets(Vec<String>);

impl Secrets {
    /// A short placeholder ("1") would redact every match, so it is not treated as a secret.
    pub fn add(&mut self, value: &str) {
        if value.len() >= 8 {
            self.0.push(value.to_owned());
        }
    }

    fn whole(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in &self.0 {
            text = text.replace(secret.as_str(), "[redacted]");
        }
        text
    }

    pub fn safe(&self, text: &str) -> String {
        redact_text(&self.whole(text))
    }

    /// What may be shown now, and the tail that could still turn out to start a secret.
    pub fn halves(&self, text: &str, flush: bool) -> (String, String) {
        let mut rest = self.whole(text);
        let mut held = 0;
        if !flush {
            for secret in &self.0 {
                let longest = secret
                    .char_indices()
                    .map(|(end, _)| end)
                    .rfind(|end| *end > 0 && rest.ends_with(&secret[..*end]));
                held = held.max(longest.unwrap_or(0));
            }
        }
        let tail = rest.split_off(rest.len() - held);
        (redact_text(&rest), tail)
    }
}
