//! Graceful permission refusals: when swarm's policy blocks a tool call, the agent must hear
//! *why* and keep working. Some harnesses (Copilot over ACP) abort the whole turn with
//! "Operation cancelled by user" when a permission is rejected; this module recognizes that
//! false cancellation and builds the follow-up prompt that resumes the turn.

use crate::agent::TransportStop;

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
        let reason = reason
            .strip_prefix(crate::agent::POLICY_PREFIX)
            .map(|r| r.trim_start_matches([':', ' ']))
            .unwrap_or(reason);
        format!("⊘ Blocked `{}` — {reason}", title.trim())
    }
}

fn is_cancel_text(t: &str) -> bool {
    let l = t.to_lowercase();
    l.contains("cancelled by user")
        || l.contains("canceled by user")
        || l.contains("operation cancelled")
        || l.contains("operation canceled")
        || l.contains("aborted by user")
        || l.contains("request was aborted")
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    PolicyDenied,
    UserCancelled,
    UnexpectedCancellation,
    TimedOut,
    Failed,
}

impl TurnOutcome {
    pub fn classify(
        denials: &Denials,
        user_interrupted: bool,
        stop: Option<&TransportStop>,
        problems: &[String],
        prompt_text: &str,
    ) -> Self {
        if user_interrupted {
            return Self::UserCancelled;
        }
        if matches!(stop, Some(TransportStop::TimedOut)) {
            return Self::TimedOut;
        }
        let cancelled = matches!(stop, Some(TransportStop::Cancelled(_)))
            || problems.iter().any(|problem| is_cancel_text(problem))
            || trailing_cancel_line(prompt_text);
        if cancelled && !denials.list.is_empty() {
            return Self::PolicyDenied;
        }
        match stop {
            Some(TransportStop::TimedOut) => Self::TimedOut,
            _ if cancelled => Self::UnexpectedCancellation,
            Some(TransportStop::Failed) => Self::Failed,
            _ if !problems.is_empty() => Self::Failed,
            Some(TransportStop::Completed(_)) | None => Self::Completed,
            Some(TransportStop::Cancelled(_)) => Self::UnexpectedCancellation,
        }
    }

    pub fn can_resume(self, denials: &Denials, used: u32) -> bool {
        self == Self::PolicyDenied && used < MAX_CONTINUATIONS && denials.has_unexplained()
    }
}

pub fn remove_cancellation_messages(problems: &mut Vec<String>) {
    problems.retain(|problem| !is_cancel_text(problem));
}

#[cfg(test)]
fn should_continue(
    denials: &Denials,
    user_interrupted: bool,
    stop: Option<&str>,
    problems: &[String],
    prompt_text: &str,
    used: u32,
) -> bool {
    let stop = stop.map(|reason| TransportStop::from_provider(reason.to_owned()));
    TurnOutcome::classify(denials, user_interrupted, stop.as_ref(), problems, prompt_text).can_resume(denials, used)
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
