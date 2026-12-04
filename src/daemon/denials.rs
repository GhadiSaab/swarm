//! Graceful permission refusals: when swarm's policy blocks a tool call, the agent must hear
//! *why* and keep working. Some harnesses (Copilot over ACP) abort the whole turn with
//! "Operation cancelled by user" when a permission is rejected; this module recognizes that
//! false cancellation and builds the follow-up prompt that resumes the turn.

/// How many times one turn is resumed after policy refusals before giving up.
pub const MAX_CONTINUATIONS: u32 = 3;

/// Refusals collected during one turn: `(title, reason)`.
#[derive(Debug, Default)]
pub struct Denials {
    pub list: Vec<(String, String)>,
    /// refusals already explained to the agent by a previous continuation
    explained: usize,
}

impl Denials {
    pub fn push(&mut self, title: String, reason: String) {
        if !self.list.iter().any(|(t, r)| *t == title && *r == reason) {
            self.list.push((title, reason));
        }
    }

    pub fn unexplained(&self) -> &[(String, String)] {
        &self.list[self.explained.min(self.list.len())..]
    }

    pub fn has_unexplained(&self) -> bool {
        !self.unexplained().is_empty()
    }

    /// The prompt that resumes a turn the harness aborted after a refusal.
    pub fn continue_prompt(&mut self) -> String {
        let mut p = String::from(
            "[swarm] Your last turn stopped because swarm's permission policy blocked a tool call — this was NOT \
             the user cancelling. Blocked:\n",
        );
        for (title, reason) in self.unexplained() {
            p.push_str(&format!("- `{}`: {reason}\n", title.trim()));
        }
        p.push_str(
            "Continue your task from where you stopped without retrying the blocked call: use an allowed \
             alternative, delegate it, or explain in your reply what still needs to be done.",
        );
        self.explained = self.list.len();
        p
    }

    /// One-line note shown in transcripts for a refusal.
    pub fn note(title: &str, reason: &str) -> String {
        let reason = reason.strip_prefix(crate::agent::POLICY_PREFIX).map(|r| r.trim_start_matches([':', ' '])).unwrap_or(reason);
        format!("⊘ Blocked `{}` — {reason}", title.trim())
    }
}

fn is_cancel_text(t: &str) -> bool {
    let l = t.to_lowercase();
    l.contains("cancelled by user") || l.contains("canceled by user") || l.contains("operation cancelled")
        || l.contains("operation canceled") || l.contains("aborted by user") || l.contains("request was aborted")
}

/// True when a turn ended as a cancellation the user never asked for (the harness turned a
/// policy rejection into "Operation cancelled by user", or reported stop reason `cancelled`).
pub fn is_false_cancel(stop_reason: Option<&str>, problems: &[String]) -> bool {
    let cancelled_stop = stop_reason.is_some_and(|r| r.eq_ignore_ascii_case("cancelled") || r.eq_ignore_ascii_case("canceled"));
    cancelled_stop || problems.iter().any(|p| is_cancel_text(p))
}

/// The last non-empty line of the agent's text this prompt, when it is a cancellation notice
/// (copilot ends a normal turn with the reply line "Info: Operation cancelled by user").
pub fn trailing_cancel_line(text: &str) -> bool {
    text.lines().rev().find(|l| !l.trim().is_empty()).is_some_and(is_cancel_text)
}

/// Drop a trailing cancellation notice from a reply (it was not the user's doing).
pub fn strip_trailing_cancel(text: &mut String) {
    if !trailing_cancel_line(text) {
        return;
    }
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.pop();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    *text = lines.join("\n");
}

/// Whether to resume this turn: the user did not interrupt, a refusal happened that the agent
/// hasn't been told about, and the harness reported a cancellation — as a stop reason, an
/// error, or the reply's last line (`prompt_text`: what the agent wrote this prompt).
pub fn should_continue(
    denials: &Denials,
    user_interrupted: bool,
    stop_reason: Option<&str>,
    problems: &[String],
    prompt_text: &str,
    used: u32,
) -> bool {
    !user_interrupted
        && used < MAX_CONTINUATIONS
        && denials.has_unexplained()
        && (is_false_cancel(stop_reason, problems) || trailing_cancel_line(prompt_text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_false_cancel_after_denial() {
        let mut d = Denials::default();
        assert!(!should_continue(&d, false, Some("cancelled"), &[], "", 0));
        d.push("rm -rf x".into(), "Blocked by swarm's permission policy (not by the user): nope".into());
        assert!(should_continue(&d, false, Some("cancelled"), &[], "", 0));
        assert!(should_continue(&d, false, Some("error"), &["Operation cancelled by user".into()], "", 0));
        assert!(!should_continue(&d, true, Some("cancelled"), &[], "", 0), "user interrupts are respected");
        assert!(!should_continue(&d, false, Some("end_turn"), &[], "Done, all good.", 0), "normal ends are left alone");
        assert!(!should_continue(&d, false, Some("cancelled"), &[], "", MAX_CONTINUATIONS));
        let p = d.continue_prompt();
        assert!(p.contains("NOT the user cancelling"));
        assert!(p.contains("rm -rf x"));
        assert!(!d.has_unexplained(), "explained refusals don't trigger another resume");
        assert!(!should_continue(&d, false, Some("cancelled"), &[], "", 1));
    }

    #[test]
    fn copilot_cancel_as_reply_text_is_recognized() {
        let mut d = Denials::default();
        d.push("xargs rustfmt".into(), "Blocked by swarm's permission policy (not by the user): nope".into());
        let text = "Pushing thread #3's branch and opening its PR.\n\nInfo: Operation cancelled by user\n";
        assert!(should_continue(&d, false, Some("end_turn"), &[], text, 0));
        let mut body = text.to_string();
        strip_trailing_cancel(&mut body);
        assert_eq!(body, "Pushing thread #3's branch and opening its PR.");
        let mut fine = "All done.".to_string();
        strip_trailing_cancel(&mut fine);
        assert_eq!(fine, "All done.");
    }

    #[test]
    fn note_strips_prefix() {
        let n = Denials::note("touch x", "Blocked by swarm's permission policy (not by the user): read-only thread.");
        assert_eq!(n, "⊘ Blocked `touch x` — read-only thread.");
    }
}
