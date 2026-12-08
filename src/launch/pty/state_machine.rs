//! Pure PTY lifecycle and prompt-injection state transitions for `agentelegraph launch agy`.

use rustix::process::Signal;

use super::PtyPromptInjection;

const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";

/// Encodes a prompt for PTY injection.
///
/// Multi-line prompts are wrapped in ANSI bracketed paste (`ESC[200~ ... ESC[201~`)
/// so terminal UIs (such as `agy`'s Ink input box) insert embedded newlines as
/// literal line breaks rather than submitting after line 1.
#[must_use]
pub fn format_pty_prompt_payload(prompt: &str) -> Vec<u8> {
    if prompt.contains('\n') {
        let mut payload = Vec::with_capacity(
            BRACKETED_PASTE_START.len() + prompt.len() + BRACKETED_PASTE_END.len(),
        );
        payload.extend_from_slice(BRACKETED_PASTE_START.as_bytes());
        payload.extend_from_slice(prompt.as_bytes());
        payload.extend_from_slice(BRACKETED_PASTE_END.as_bytes());
        payload
    } else {
        prompt.as_bytes().to_vec()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PromptPhase {
    Disabled,
    WaitingBoth { prompt: String },
    WaitingMcp { prompt: String },
    WaitingTui { prompt: String },
    Done,
}

impl PromptPhase {
    pub(super) fn from_injection(prompt_injection: Option<&PtyPromptInjection>) -> Self {
        match prompt_injection {
            Some(cfg) => Self::WaitingBoth {
                prompt: cfg.prompt.clone(),
            },
            None => Self::Disabled,
        }
    }

    pub(super) const fn wants_tui_ready(&self) -> bool {
        matches!(self, Self::WaitingBoth { .. } | Self::WaitingTui { .. })
    }

    pub(super) const fn wants_mcp_ready(&self) -> bool {
        matches!(self, Self::WaitingBoth { .. } | Self::WaitingMcp { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CancelPhase {
    Armed,
    Fired,
}

impl CancelPhase {
    pub(super) const fn is_armed(self) -> bool {
        matches!(self, Self::Armed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PtyEvent {
    TuiReady,
    McpReady,
    FallbackExpired,
    ExitBanner { conversation_id: String },
    SigTerm,
    SigHup,
    SigWinch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PtyEffect {
    StartFallbackTimer,
    CancelFallbackTimer,
    AbortMcpPoller,
    InjectPrompt(String),
    TriggerCancel { conversation_id: Option<String> },
    ForwardSignal(Signal),
    ResizePty,
}

fn cancel_prompt_phase(prompt: PromptPhase) -> (PromptPhase, Vec<PtyEffect>) {
    match prompt {
        PromptPhase::Disabled => (PromptPhase::Disabled, Vec::new()),
        PromptPhase::Done => (PromptPhase::Done, Vec::new()),
        PromptPhase::WaitingBoth { prompt: _ } => {
            (PromptPhase::Done, vec![PtyEffect::AbortMcpPoller])
        }
        PromptPhase::WaitingMcp { prompt: _ } => (
            PromptPhase::Done,
            vec![PtyEffect::CancelFallbackTimer, PtyEffect::AbortMcpPoller],
        ),
        PromptPhase::WaitingTui { prompt: _ } => (PromptPhase::Done, Vec::new()),
    }
}

fn step_cancel(
    prompt: PromptPhase,
    cancel: CancelPhase,
    conversation_id: Option<String>,
    forwarded_signal: Option<Signal>,
) -> (PromptPhase, CancelPhase, Vec<PtyEffect>) {
    let (next_prompt, mut effects) = cancel_prompt_phase(prompt);
    let next_cancel = match cancel {
        CancelPhase::Armed => {
            effects.push(PtyEffect::TriggerCancel { conversation_id });
            CancelPhase::Fired
        }
        CancelPhase::Fired => CancelPhase::Fired,
    };
    if let Some(sig) = forwarded_signal {
        effects.push(PtyEffect::ForwardSignal(sig));
    }
    (next_prompt, next_cancel, effects)
}

pub(super) fn step_pty(
    prompt: PromptPhase,
    cancel: CancelPhase,
    ev: PtyEvent,
) -> (PromptPhase, CancelPhase, Vec<PtyEffect>) {
    match ev {
        PtyEvent::SigWinch => (prompt, cancel, vec![PtyEffect::ResizePty]),
        PtyEvent::ExitBanner { conversation_id } => {
            step_cancel(prompt, cancel, Some(conversation_id), None)
        }
        PtyEvent::SigTerm => step_cancel(prompt, cancel, None, Some(Signal::TERM)),
        PtyEvent::SigHup => step_cancel(prompt, cancel, None, Some(Signal::HUP)),
        PtyEvent::TuiReady => match (prompt, cancel) {
            (PromptPhase::WaitingBoth { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingMcp { prompt },
                CancelPhase::Armed,
                vec![PtyEffect::StartFallbackTimer],
            ),
            (PromptPhase::WaitingTui { prompt }, CancelPhase::Armed) => (
                PromptPhase::Done,
                CancelPhase::Armed,
                vec![PtyEffect::InjectPrompt(prompt)],
            ),
            (PromptPhase::WaitingMcp { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingMcp { prompt },
                CancelPhase::Armed,
                Vec::new(),
            ),
            (
                active @ (PromptPhase::WaitingBoth { .. }
                | PromptPhase::WaitingMcp { .. }
                | PromptPhase::WaitingTui { .. }),
                CancelPhase::Fired,
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, CancelPhase::Fired, effects)
            }
            (PromptPhase::Disabled, cancel) => (PromptPhase::Disabled, cancel, Vec::new()),
            (PromptPhase::Done, cancel) => (PromptPhase::Done, cancel, Vec::new()),
        },
        PtyEvent::McpReady => match (prompt, cancel) {
            (PromptPhase::WaitingBoth { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingTui { prompt },
                CancelPhase::Armed,
                vec![PtyEffect::AbortMcpPoller],
            ),
            (PromptPhase::WaitingMcp { prompt }, CancelPhase::Armed) => (
                PromptPhase::Done,
                CancelPhase::Armed,
                vec![
                    PtyEffect::CancelFallbackTimer,
                    PtyEffect::AbortMcpPoller,
                    PtyEffect::InjectPrompt(prompt),
                ],
            ),
            (PromptPhase::WaitingTui { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingTui { prompt },
                CancelPhase::Armed,
                Vec::new(),
            ),
            (
                active @ (PromptPhase::WaitingBoth { .. }
                | PromptPhase::WaitingMcp { .. }
                | PromptPhase::WaitingTui { .. }),
                CancelPhase::Fired,
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, CancelPhase::Fired, effects)
            }
            (PromptPhase::Disabled, cancel) => (PromptPhase::Disabled, cancel, Vec::new()),
            (PromptPhase::Done, cancel) => (PromptPhase::Done, cancel, Vec::new()),
        },
        PtyEvent::FallbackExpired => match (prompt, cancel) {
            (PromptPhase::WaitingMcp { prompt }, CancelPhase::Armed) => (
                PromptPhase::Done,
                CancelPhase::Armed,
                vec![
                    PtyEffect::CancelFallbackTimer,
                    PtyEffect::AbortMcpPoller,
                    PtyEffect::InjectPrompt(prompt),
                ],
            ),
            (
                active @ (PromptPhase::WaitingBoth { .. }
                | PromptPhase::WaitingMcp { .. }
                | PromptPhase::WaitingTui { .. }),
                CancelPhase::Fired,
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, CancelPhase::Fired, effects)
            }
            (PromptPhase::WaitingBoth { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingBoth { prompt },
                CancelPhase::Armed,
                Vec::new(),
            ),
            (PromptPhase::WaitingTui { prompt }, CancelPhase::Armed) => (
                PromptPhase::WaitingTui { prompt },
                CancelPhase::Armed,
                Vec::new(),
            ),
            (PromptPhase::Disabled, cancel) => (PromptPhase::Disabled, cancel, Vec::new()),
            (PromptPhase::Done, cancel) => (PromptPhase::Done, cancel, Vec::new()),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn format_pty_prompt_payload_wraps_multiline_prompts_in_bracketed_paste() {
        let single = "/agentelegraph register as \"peer\"";
        assert_eq!(format_pty_prompt_payload(single), single.as_bytes());

        let multiline = "/agentelegraph register as \"peer\"\n               (from --session-title; to change later, /rename and re-run /agentelegraph register)";
        assert_eq!(
            format_pty_prompt_payload(multiline),
            format!("\x1b[200~{multiline}\x1b[201~").into_bytes()
        );
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ObservableEffects {
        injected_prompts: Vec<String>,
        cancel_conversation_ids: Vec<Option<String>>,
        forwarded_signals: Vec<Signal>,
        resize_count: usize,
        poller_active: bool,
        fallback_active: bool,
    }

    /// Reference model replicating the prior nine-variable `tokio::select!` loop semantics.
    struct LegacyPtyModel {
        cancel_fired: bool,
        banner_pending: bool,
        pending_prompt: Option<String>,
        mcp_poll_active: bool,
        prompt_ready_pending: bool,
        mcp_ready_pending: bool,
        tui_ready: bool,
        mcp_ready: bool,
        fallback_active: bool,
        injected_prompts: Vec<String>,
        cancel_conversation_ids: Vec<Option<String>>,
        forwarded_signals: Vec<Signal>,
        resize_count: usize,
    }

    impl LegacyPtyModel {
        fn new(prompt: Option<&str>) -> Self {
            let has_prompt = prompt.is_some();
            Self {
                cancel_fired: false,
                banner_pending: true,
                pending_prompt: prompt.map(str::to_owned),
                mcp_poll_active: has_prompt,
                prompt_ready_pending: has_prompt,
                mcp_ready_pending: has_prompt,
                tui_ready: false,
                mcp_ready: false,
                fallback_active: false,
                injected_prompts: Vec::new(),
                cancel_conversation_ids: Vec::new(),
                forwarded_signals: Vec::new(),
                resize_count: 0,
            }
        }

        fn trigger_cancel_once(&mut self, conversation_id: Option<String>) {
            if !self.cancel_fired {
                self.cancel_fired = true;
                self.cancel_conversation_ids.push(conversation_id);
            }
        }

        fn step(&mut self, ev: PtyEvent) {
            match ev {
                PtyEvent::TuiReady => {
                    if !self.prompt_ready_pending {
                        return;
                    }
                    self.prompt_ready_pending = false;
                    self.tui_ready = true;
                    if self.mcp_ready {
                        self.fallback_active = false;
                        if !self.cancel_fired
                            && let Some(prompt) = self.pending_prompt.take()
                        {
                            self.mcp_poll_active = false;
                            self.injected_prompts.push(prompt);
                        }
                    } else if self.pending_prompt.is_some() {
                        self.fallback_active = true;
                    }
                }
                PtyEvent::McpReady => {
                    if !self.mcp_ready_pending {
                        return;
                    }
                    self.mcp_ready_pending = false;
                    self.mcp_ready = true;
                    self.mcp_poll_active = false;
                    if self.tui_ready {
                        self.fallback_active = false;
                        if !self.cancel_fired
                            && let Some(prompt) = self.pending_prompt.take()
                        {
                            self.injected_prompts.push(prompt);
                        }
                    }
                }
                PtyEvent::FallbackExpired => {
                    if !self.fallback_active {
                        return;
                    }
                    self.fallback_active = false;
                    self.mcp_ready_pending = false;
                    self.mcp_poll_active = false;
                    if !self.cancel_fired
                        && let Some(prompt) = self.pending_prompt.take()
                    {
                        self.injected_prompts.push(prompt);
                    }
                }
                PtyEvent::ExitBanner { conversation_id } => {
                    if !self.banner_pending {
                        return;
                    }
                    self.banner_pending = false;
                    self.pending_prompt = None;
                    self.fallback_active = false;
                    self.mcp_poll_active = false;
                    self.trigger_cancel_once(Some(conversation_id));
                }
                PtyEvent::SigWinch => {
                    self.resize_count += 1;
                }
                PtyEvent::SigTerm => {
                    self.pending_prompt = None;
                    self.fallback_active = false;
                    self.mcp_poll_active = false;
                    self.trigger_cancel_once(None);
                    self.forwarded_signals.push(Signal::TERM);
                }
                PtyEvent::SigHup => {
                    self.pending_prompt = None;
                    self.fallback_active = false;
                    self.mcp_poll_active = false;
                    self.trigger_cancel_once(None);
                    self.forwarded_signals.push(Signal::HUP);
                }
            }
        }

        fn observable(&self) -> ObservableEffects {
            ObservableEffects {
                injected_prompts: self.injected_prompts.clone(),
                cancel_conversation_ids: self.cancel_conversation_ids.clone(),
                forwarded_signals: self.forwarded_signals.clone(),
                resize_count: self.resize_count,
                poller_active: self.mcp_poll_active,
                fallback_active: self.fallback_active,
            }
        }
    }

    struct StateMachineHarness {
        prompt_phase: PromptPhase,
        cancel_phase: CancelPhase,
        poller_active: bool,
        fallback_active: bool,
        injected_prompts: Vec<String>,
        cancel_conversation_ids: Vec<Option<String>>,
        forwarded_signals: Vec<Signal>,
        resize_count: usize,
    }

    impl StateMachineHarness {
        fn new(prompt: Option<&str>) -> Self {
            let prompt_phase = match prompt {
                Some(p) => PromptPhase::WaitingBoth {
                    prompt: p.to_owned(),
                },
                None => PromptPhase::Disabled,
            };
            Self {
                prompt_phase,
                cancel_phase: CancelPhase::Armed,
                poller_active: prompt.is_some(),
                fallback_active: false,
                injected_prompts: Vec::new(),
                cancel_conversation_ids: Vec::new(),
                forwarded_signals: Vec::new(),
                resize_count: 0,
            }
        }

        fn apply_effects(&mut self, effects: Vec<PtyEffect>) {
            for effect in effects {
                match effect {
                    PtyEffect::StartFallbackTimer => {
                        assert!(
                            !self.fallback_active,
                            "StartFallbackTimer emitted while timer already active"
                        );
                        self.fallback_active = true;
                    }
                    PtyEffect::CancelFallbackTimer => {
                        self.fallback_active = false;
                    }
                    PtyEffect::AbortMcpPoller => {
                        self.poller_active = false;
                    }
                    PtyEffect::InjectPrompt(prompt) => {
                        self.injected_prompts.push(prompt);
                    }
                    PtyEffect::TriggerCancel { conversation_id } => {
                        self.cancel_conversation_ids.push(conversation_id);
                    }
                    PtyEffect::ForwardSignal(sig) => {
                        self.forwarded_signals.push(sig);
                    }
                    PtyEffect::ResizePty => {
                        self.resize_count += 1;
                    }
                }
            }
        }

        fn step_guarded(&mut self, ev: PtyEvent) {
            let enabled = match &ev {
                PtyEvent::TuiReady => self.prompt_phase.wants_tui_ready(),
                PtyEvent::McpReady => self.prompt_phase.wants_mcp_ready(),
                PtyEvent::FallbackExpired => self.fallback_active,
                PtyEvent::ExitBanner { .. } => self.cancel_phase.is_armed(),
                PtyEvent::SigTerm | PtyEvent::SigHup | PtyEvent::SigWinch => true,
            };
            if !enabled {
                return;
            }
            self.step_unguarded(ev);
        }

        fn step_unguarded(&mut self, ev: PtyEvent) {
            let prompt = std::mem::replace(&mut self.prompt_phase, PromptPhase::Done);
            let (next_prompt, next_cancel, effects) = step_pty(prompt, self.cancel_phase, ev);
            self.prompt_phase = next_prompt;
            self.cancel_phase = next_cancel;
            self.apply_effects(effects);
        }

        fn observable(&self) -> ObservableEffects {
            ObservableEffects {
                injected_prompts: self.injected_prompts.clone(),
                cancel_conversation_ids: self.cancel_conversation_ids.clone(),
                forwarded_signals: self.forwarded_signals.clone(),
                resize_count: self.resize_count,
                poller_active: self.poller_active,
                fallback_active: self.fallback_active,
            }
        }
    }

    fn arb_pty_event() -> impl proptest::strategy::Strategy<Value = PtyEvent> {
        proptest::prop_oneof![
            proptest::strategy::Just(PtyEvent::TuiReady),
            proptest::strategy::Just(PtyEvent::McpReady),
            proptest::strategy::Just(PtyEvent::FallbackExpired),
            proptest::strategy::Just(PtyEvent::ExitBanner {
                conversation_id: "conv-prop-1".to_owned(),
            }),
            proptest::strategy::Just(PtyEvent::SigTerm),
            proptest::strategy::Just(PtyEvent::SigHup),
            proptest::strategy::Just(PtyEvent::SigWinch),
        ]
    }

    proptest::proptest! {
        #[test]
        fn step_pty_matches_legacy_select_model_across_arbitrary_sequences(
            has_prompt in proptest::bool::ANY,
            events in proptest::collection::vec(arb_pty_event(), 0..64),
        ) {
            let prompt = has_prompt.then_some("/agentelegraph register as \"peer\"");
            let mut legacy = LegacyPtyModel::new(prompt);
            let mut sm = StateMachineHarness::new(prompt);

            for ev in events {
                legacy.step(ev.clone());
                sm.step_guarded(ev);
                proptest::prop_assert_eq!(sm.observable(), legacy.observable());
            }
        }

        #[test]
        fn step_pty_preserves_invariants_under_unguarded_arbitrary_sequences(
            has_prompt in proptest::bool::ANY,
            events in proptest::collection::vec(arb_pty_event(), 0..64),
        ) {
            let prompt = has_prompt.then_some("/agentelegraph register as \"peer\"");
            let mut sm = StateMachineHarness::new(prompt);

            for ev in events {
                let prev_prompt = sm.prompt_phase.clone();
                let prev_cancel = sm.cancel_phase;
                let prev_injections = sm.injected_prompts.len();
                let is_winch = ev == PtyEvent::SigWinch;

                sm.step_unguarded(ev);

                // Single-injection and disabled invariants.
                if has_prompt {
                    proptest::prop_assert!(sm.injected_prompts.len() <= 1);
                } else {
                    proptest::prop_assert!(sm.injected_prompts.is_empty());
                    proptest::prop_assert_eq!(&sm.prompt_phase, &PromptPhase::Disabled);
                }

                // Single-cancellation invariant.
                proptest::prop_assert!(sm.cancel_conversation_ids.len() <= 1);
                proptest::prop_assert_eq!(
                    sm.cancel_conversation_ids.len() == 1,
                    sm.cancel_phase == CancelPhase::Fired
                );

                // Never inject after cancel has fired.
                if prev_cancel == CancelPhase::Fired {
                    proptest::prop_assert_eq!(sm.injected_prompts.len(), prev_injections);
                    proptest::prop_assert_eq!(sm.cancel_phase, CancelPhase::Fired);
                }

                // Done is absorbing.
                if prev_prompt == PromptPhase::Done {
                    proptest::prop_assert_eq!(&sm.prompt_phase, &PromptPhase::Done);
                }

                // Timer and poller ownership match PromptPhase exactly.
                proptest::prop_assert_eq!(
                    sm.fallback_active,
                    matches!(sm.prompt_phase, PromptPhase::WaitingMcp { .. })
                );
                proptest::prop_assert_eq!(
                    sm.poller_active,
                    matches!(
                        sm.prompt_phase,
                        PromptPhase::WaitingBoth { .. } | PromptPhase::WaitingMcp { .. }
                    )
                );

                // SIGWINCH is pure resize with no state mutation.
                if is_winch {
                    proptest::prop_assert_eq!(&sm.prompt_phase, &prev_prompt);
                    proptest::prop_assert_eq!(sm.cancel_phase, prev_cancel);
                }
            }
        }
    }

    #[test]
    fn step_pty_differential_duplicate_and_out_of_order_events() {
        // Duplicate TuiReady in WaitingMcp must not restart fallback timer or inject.
        let (p, c, fx) = step_pty(
            PromptPhase::WaitingMcp {
                prompt: "p".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::TuiReady,
        );
        assert_eq!(
            p,
            PromptPhase::WaitingMcp {
                prompt: "p".to_owned()
            }
        );
        assert_eq!(c, CancelPhase::Armed);
        assert!(fx.is_empty());

        // Duplicate McpReady in WaitingTui must not double-abort or inject.
        let (p, c, fx) = step_pty(
            PromptPhase::WaitingTui {
                prompt: "p".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::McpReady,
        );
        assert_eq!(
            p,
            PromptPhase::WaitingTui {
                prompt: "p".to_owned()
            }
        );
        assert_eq!(c, CancelPhase::Armed);
        assert!(fx.is_empty());

        // Spurious FallbackExpired outside WaitingMcp is a no-op when Armed.
        for phase in [
            PromptPhase::Disabled,
            PromptPhase::WaitingBoth {
                prompt: "p".to_owned(),
            },
            PromptPhase::WaitingTui {
                prompt: "p".to_owned(),
            },
            PromptPhase::Done,
        ] {
            let (p, c, fx) = step_pty(phase.clone(), CancelPhase::Armed, PtyEvent::FallbackExpired);
            assert_eq!(p, phase);
            assert_eq!(c, CancelPhase::Armed);
            assert!(fx.is_empty());
        }
    }

    #[test]
    fn step_pty_differential_active_prompt_with_cancel_already_fired_never_injects() {
        // Defensive arms: even if constructed directly with CancelPhase::Fired,
        // prompt events never emit InjectPrompt and always clean up into Done.
        let cases = [
            (
                PromptPhase::WaitingBoth {
                    prompt: "p".to_owned(),
                },
                vec![PtyEffect::AbortMcpPoller],
            ),
            (
                PromptPhase::WaitingMcp {
                    prompt: "p".to_owned(),
                },
                vec![PtyEffect::CancelFallbackTimer, PtyEffect::AbortMcpPoller],
            ),
            (
                PromptPhase::WaitingTui {
                    prompt: "p".to_owned(),
                },
                vec![],
            ),
        ];
        for (phase, expected_fx) in cases {
            for ev in [
                PtyEvent::TuiReady,
                PtyEvent::McpReady,
                PtyEvent::FallbackExpired,
            ] {
                let (p, c, fx) = step_pty(phase.clone(), CancelPhase::Fired, ev);
                assert_eq!(p, PromptPhase::Done);
                assert_eq!(c, CancelPhase::Fired);
                assert_eq!(fx, expected_fx);
            }
        }
    }

    #[test]
    fn step_pty_differential_repeated_cancel_signals_forward_each_signal_but_cancel_once() {
        let (p, c, fx) = step_pty(
            PromptPhase::WaitingMcp {
                prompt: "p".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::SigTerm,
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(c, CancelPhase::Fired);
        assert_eq!(
            fx,
            vec![
                PtyEffect::CancelFallbackTimer,
                PtyEffect::AbortMcpPoller,
                PtyEffect::TriggerCancel {
                    conversation_id: None,
                },
                PtyEffect::ForwardSignal(Signal::TERM),
            ]
        );

        let (p, c, fx) = step_pty(p, c, PtyEvent::SigHup);
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(c, CancelPhase::Fired);
        assert_eq!(fx, vec![PtyEffect::ForwardSignal(Signal::HUP)]);

        let (p, c, fx) = step_pty(
            p,
            c,
            PtyEvent::ExitBanner {
                conversation_id: "conv-late".to_owned(),
            },
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(c, CancelPhase::Fired);
        assert!(fx.is_empty());
    }

    #[test]
    fn step_pty_exit_banner_propagates_conversation_id_into_trigger_cancel() {
        let (p, c, fx) = step_pty(
            PromptPhase::Done,
            CancelPhase::Armed,
            PtyEvent::ExitBanner {
                conversation_id: "conv-xyz-99".to_owned(),
            },
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(c, CancelPhase::Fired);
        assert_eq!(
            fx,
            vec![PtyEffect::TriggerCancel {
                conversation_id: Some("conv-xyz-99".to_owned()),
            }]
        );
    }
}
