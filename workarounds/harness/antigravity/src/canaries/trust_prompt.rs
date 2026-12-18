use std::time::Duration;

use tokio::time::sleep;

use crate::probes::strip_ansi;
use crate::runtime::TmuxServerGuard;

/// Settle delay after pressing Enter on the interactive project-trust prompt
/// so `agy` can finish transitioning into the active session.
pub(crate) const TRUST_PROMPT_CONFIRM_SETTLE_DELAY: Duration = Duration::from_millis(400);

const TRUST_PROMPT_PATTERNS: &[&str] = &["trust the contents of this project"];

/// Returns `true` when terminal output shows `agy`'s interactive project-trust
/// confirmation prompt.
pub(crate) fn detect_project_trust_prompt(screen_text: &str) -> bool {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    TRUST_PROMPT_PATTERNS
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Pure state machine tracking whether a probe session has already
/// auto-confirmed `agy`'s interactive project-trust prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ProjectTrustPromptState {
    #[default]
    Pending,
    Confirmed,
}

/// Edge action produced by [`ProjectTrustPromptState::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectTrustPromptAction {
    NoOp,
    ConfirmWithEnter,
}

impl ProjectTrustPromptState {
    /// Evaluates captured screen text and returns the next state together with
    /// whether the edge shell should send `Enter` to confirm project trust.
    pub(crate) fn step(self, screen_text: &str) -> (Self, ProjectTrustPromptAction) {
        match self {
            Self::Pending if detect_project_trust_prompt(screen_text) => {
                (Self::Confirmed, ProjectTrustPromptAction::ConfirmWithEnter)
            }
            Self::Pending => (Self::Pending, ProjectTrustPromptAction::NoOp),
            Self::Confirmed => (Self::Confirmed, ProjectTrustPromptAction::NoOp),
        }
    }
}

/// Minimal edge trait for reading terminal screen text and confirming the
/// interactive project-trust prompt with `Enter`.
pub(crate) trait TrustPromptPane {
    fn capture_pane(&self, target: &str) -> String;
    fn send_enter(&mut self, target: &str);
}

impl TrustPromptPane for &TmuxServerGuard {
    fn capture_pane(&self, target: &str) -> String {
        TmuxServerGuard::capture_pane(self, target)
    }

    fn send_enter(&mut self, target: &str) {
        TmuxServerGuard::send_enter(self, target);
    }
}

/// Evaluates an already-captured screen snapshot and sends `Enter` through
/// `pane` if the project-trust prompt needs one-shot confirmation.
/// Returns `(next_state, confirmed_now)`.
pub(crate) fn apply_project_trust_prompt_screen<P: TrustPromptPane>(
    state: ProjectTrustPromptState,
    pane: &mut P,
    target: &str,
    screen_text: &str,
) -> (ProjectTrustPromptState, bool) {
    let (next_state, action) = state.step(screen_text);
    match action {
        ProjectTrustPromptAction::ConfirmWithEnter => {
            pane.send_enter(target);
            (next_state, true)
        }
        ProjectTrustPromptAction::NoOp => (next_state, false),
    }
}

/// Captures `pane` only while `state` is [`ProjectTrustPromptState::Pending`]
/// and auto-confirms the project-trust prompt with `Enter` once visible.
/// Returns `(next_state, confirmed_now)`.
pub(crate) fn poll_project_trust_prompt_pane<P: TrustPromptPane>(
    state: ProjectTrustPromptState,
    pane: &mut P,
    target: &str,
) -> (ProjectTrustPromptState, bool) {
    match state {
        ProjectTrustPromptState::Confirmed => (ProjectTrustPromptState::Confirmed, false),
        ProjectTrustPromptState::Pending => {
            let screen = pane.capture_pane(target);
            apply_project_trust_prompt_screen(state, pane, target, &screen)
        }
    }
}

/// Async tmux shell wrapper for probes that already captured the current pane
/// text during their poll iteration.
pub(crate) async fn confirm_project_trust_prompt_from_screen(
    state: ProjectTrustPromptState,
    tmux: &TmuxServerGuard,
    target: &str,
    screen_text: &str,
) -> (ProjectTrustPromptState, bool) {
    let mut pane = tmux;
    let (next_state, confirmed_now) =
        apply_project_trust_prompt_screen(state, &mut pane, target, screen_text);
    if confirmed_now {
        sleep(TRUST_PROMPT_CONFIRM_SETTLE_DELAY).await;
    }
    (next_state, confirmed_now)
}

/// Async tmux shell wrapper for probes that do not otherwise capture pane text
/// on every poll iteration.
pub(crate) async fn poll_and_confirm_project_trust_prompt(
    state: ProjectTrustPromptState,
    tmux: &TmuxServerGuard,
    target: &str,
) -> (ProjectTrustPromptState, bool) {
    let mut pane = tmux;
    let (next_state, confirmed_now) = poll_project_trust_prompt_pane(state, &mut pane, target);
    if confirmed_now {
        sleep(TRUST_PROMPT_CONFIRM_SETTLE_DELAY).await;
    }
    (next_state, confirmed_now)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct FakePane {
        screen: String,
        capture_calls: Cell<usize>,
        enter_targets: Vec<String>,
    }

    impl FakePane {
        fn new(screen: &str) -> Self {
            Self {
                screen: screen.to_owned(),
                capture_calls: Cell::new(0),
                enter_targets: Vec::new(),
            }
        }
    }

    impl TrustPromptPane for FakePane {
        fn capture_pane(&self, _target: &str) -> String {
            self.capture_calls.set(self.capture_calls.get() + 1);
            self.screen.clone()
        }

        fn send_enter(&mut self, target: &str) {
            self.enter_targets.push(target.to_owned());
        }
    }

    #[test]
    fn detects_project_trust_prompt_across_ansi_and_case_variants() {
        assert!(detect_project_trust_prompt(
            "Do you trust the contents of this project?\n> Yes, proceed"
        ));
        assert!(detect_project_trust_prompt(
            "\x1b[1mDo you \x1b[33mtrust the contents of this project\x1b[0m?"
        ));
        assert!(detect_project_trust_prompt(
            "TRUST THE CONTENTS OF THIS PROJECT"
        ));
        assert!(!detect_project_trust_prompt("Ready for your prompt"));
        assert!(!detect_project_trust_prompt(""));
    }

    #[test]
    fn trust_prompt_state_confirms_once_and_ignores_subsequent_screens() {
        let (s1, a1) = ProjectTrustPromptState::Pending.step("Loading workspace...");
        assert_eq!(s1, ProjectTrustPromptState::Pending);
        assert_eq!(a1, ProjectTrustPromptAction::NoOp);

        let (s2, a2) = s1.step("Do you trust the contents of this project?");
        assert_eq!(s2, ProjectTrustPromptState::Confirmed);
        assert_eq!(a2, ProjectTrustPromptAction::ConfirmWithEnter);

        let (s3, a3) = s2.step("Do you trust the contents of this project?");
        assert_eq!(s3, ProjectTrustPromptState::Confirmed);
        assert_eq!(a3, ProjectTrustPromptAction::NoOp);
    }

    #[test]
    fn apply_screen_sends_enter_only_on_first_match() {
        let mut pane = FakePane::new("");
        let target = "canary-mcp-push-channel:0.0";

        let (state, confirmed) = apply_project_trust_prompt_screen(
            ProjectTrustPromptState::Pending,
            &mut pane,
            target,
            "Starting agy...",
        );
        assert_eq!(state, ProjectTrustPromptState::Pending);
        assert!(!confirmed);
        assert!(pane.enter_targets.is_empty());

        let (state, confirmed) = apply_project_trust_prompt_screen(
            state,
            &mut pane,
            target,
            "\x1b[36mDo you trust the contents of this project?\x1b[0m",
        );
        assert_eq!(state, ProjectTrustPromptState::Confirmed);
        assert!(confirmed);
        assert_eq!(pane.enter_targets, vec![target.to_owned()]);

        let (state, confirmed) = apply_project_trust_prompt_screen(
            state,
            &mut pane,
            target,
            "Do you trust the contents of this project?",
        );
        assert_eq!(state, ProjectTrustPromptState::Confirmed);
        assert!(!confirmed);
        assert_eq!(pane.enter_targets, vec![target.to_owned()]);
    }

    #[test]
    fn poll_pane_skips_captures_after_confirmation() {
        let mut pane = FakePane::new("Initializing session...");
        let target = "canary-mcp-push-channel:0.0";

        let (state, confirmed) =
            poll_project_trust_prompt_pane(ProjectTrustPromptState::Pending, &mut pane, target);
        assert_eq!(state, ProjectTrustPromptState::Pending);
        assert!(!confirmed);
        assert_eq!(pane.capture_calls.get(), 1);
        assert!(pane.enter_targets.is_empty());

        pane.screen = "Do you trust the contents of this project?".to_owned();
        let (state, confirmed) = poll_project_trust_prompt_pane(state, &mut pane, target);
        assert_eq!(state, ProjectTrustPromptState::Confirmed);
        assert!(confirmed);
        assert_eq!(pane.capture_calls.get(), 2);
        assert_eq!(pane.enter_targets, vec![target.to_owned()]);

        let (state, confirmed) = poll_project_trust_prompt_pane(state, &mut pane, target);
        assert_eq!(state, ProjectTrustPromptState::Confirmed);
        assert!(!confirmed);
        assert_eq!(pane.capture_calls.get(), 2);
        assert_eq!(pane.enter_targets, vec![target.to_owned()]);
    }
}
