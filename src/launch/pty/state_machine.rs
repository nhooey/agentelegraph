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

/// Incremental, single-shot classifier for raw terminal `stdin` chunks that
/// distinguishes intentional user or pasted input from terminal-emulator
/// startup protocol responses (DA1/DA2, CPR, DECRQM, OSC 10/11 color replies,
/// XTVERSION DCS / APC strings, focus reports, and Kitty keyboard query replies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdinScanState {
    Normal,
    Escape,
    Csi { first_param: Option<u8> },
    Osc,
    OscEscape,
    StringSeq,
    StringEscape,
    Charset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UserInputWatcher {
    state: StdinScanState,
    triggered: bool,
}

impl Default for UserInputWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl UserInputWatcher {
    #[must_use]
    pub(super) const fn new() -> Self {
        Self {
            state: StdinScanState::Normal,
            triggered: false,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(super) const fn is_triggered(&self) -> bool {
        self.triggered
    }

    /// Feeds raw `stdin` bytes across arbitrary read boundaries and returns `true`
    /// once intentional user or bracketed-pasted input has been observed.
    pub(super) fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.triggered {
            return true;
        }
        for &byte in chunk {
            if self.step(byte) {
                self.triggered = true;
                return true;
            }
        }
        false
    }

    fn step(&mut self, byte: u8) -> bool {
        match self.state {
            StdinScanState::Normal => match byte {
                0x1b => {
                    self.state = StdinScanState::Escape;
                    false
                }
                0x20..=0xff | b'\r' | b'\n' | b'\t' | 0x03 | 0x04 | 0x08 | 0x15 | 0x17 => true,
                _ => false,
            },
            StdinScanState::Escape => {
                self.state = match byte {
                    b'[' => StdinScanState::Csi { first_param: None },
                    b']' => StdinScanState::Osc,
                    b'P' | b'_' | b'^' | b'X' => StdinScanState::StringSeq,
                    b'(' | b')' | b'*' | b'+' | b'O' => StdinScanState::Charset,
                    _ => StdinScanState::Normal,
                };
                false
            }
            StdinScanState::Csi { first_param } => match byte {
                0x20..=0x3f => {
                    self.state = StdinScanState::Csi {
                        first_param: first_param.or(Some(byte)),
                    };
                    false
                }
                0x40..=0x7e => {
                    self.state = StdinScanState::Normal;
                    byte == b'u' && first_param.is_some_and(|b| b.is_ascii_digit())
                }
                0x1b => {
                    self.state = StdinScanState::Escape;
                    false
                }
                _ => {
                    self.state = StdinScanState::Normal;
                    false
                }
            },
            StdinScanState::Osc => {
                match byte {
                    0x07 => self.state = StdinScanState::Normal,
                    0x1b => self.state = StdinScanState::OscEscape,
                    _ => {}
                }
                false
            }
            StdinScanState::OscEscape => {
                match byte {
                    b'\\' => self.state = StdinScanState::Normal,
                    0x1b => self.state = StdinScanState::OscEscape,
                    _ => self.state = StdinScanState::Osc,
                }
                false
            }
            StdinScanState::StringSeq => {
                if byte == 0x1b {
                    self.state = StdinScanState::StringEscape;
                }
                false
            }
            StdinScanState::StringEscape => {
                match byte {
                    b'\\' => self.state = StdinScanState::Normal,
                    0x1b => self.state = StdinScanState::StringEscape,
                    _ => self.state = StdinScanState::StringSeq,
                }
                false
            }
            StdinScanState::Charset => {
                self.state = StdinScanState::Normal;
                false
            }
        }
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

    pub(super) const fn is_waiting(&self) -> bool {
        matches!(
            self,
            Self::WaitingBoth { .. } | Self::WaitingMcp { .. } | Self::WaitingTui { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CancelPhase {
    Armed,
    Triggered { recorded_surface: bool },
}

impl CancelPhase {
    pub(super) const fn is_armed(self) -> bool {
        matches!(self, Self::Armed)
    }

    pub(super) const fn has_recorded_surface(self) -> bool {
        matches!(
            self,
            Self::Triggered {
                recorded_surface: true
            }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PtyEvent {
    TuiReady,
    McpReady,
    FallbackExpired,
    UserInput,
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
            let recorded_surface = conversation_id.is_some();
            effects.push(PtyEffect::TriggerCancel { conversation_id });
            CancelPhase::Triggered { recorded_surface }
        }
        CancelPhase::Triggered { recorded_surface } => CancelPhase::Triggered { recorded_surface },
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
        PtyEvent::UserInput => {
            let (next_prompt, effects) = cancel_prompt_phase(prompt);
            (next_prompt, cancel, effects)
        }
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
                triggered @ CancelPhase::Triggered { .. },
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, triggered, effects)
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
                triggered @ CancelPhase::Triggered { .. },
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, triggered, effects)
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
                triggered @ CancelPhase::Triggered { .. },
            ) => {
                let (next_prompt, effects) = cancel_prompt_phase(active);
                (next_prompt, triggered, effects)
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
                PtyEvent::UserInput => {
                    if self.pending_prompt.is_none() {
                        return;
                    }
                    self.pending_prompt = None;
                    self.prompt_ready_pending = false;
                    self.mcp_ready_pending = false;
                    self.fallback_active = false;
                    self.mcp_poll_active = false;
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
                PtyEvent::UserInput => self.prompt_phase.is_waiting(),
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
            proptest::strategy::Just(PtyEvent::UserInput),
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
                    matches!(sm.cancel_phase, CancelPhase::Triggered { .. })
                );
                proptest::prop_assert_eq!(
                    sm.cancel_phase.has_recorded_surface(),
                    sm.cancel_conversation_ids
                        .first()
                        .is_some_and(Option::is_some)
                );

                // Never inject after cancel has fired.
                if matches!(prev_cancel, CancelPhase::Triggered { .. }) {
                    proptest::prop_assert_eq!(sm.injected_prompts.len(), prev_injections);
                    proptest::prop_assert_eq!(sm.cancel_phase, prev_cancel);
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
        // Defensive arms: even if constructed directly with CancelPhase::Triggered,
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
        for recorded_surface in [false, true] {
            let triggered = CancelPhase::Triggered { recorded_surface };
            for (phase, expected_fx) in &cases {
                for ev in [
                    PtyEvent::TuiReady,
                    PtyEvent::McpReady,
                    PtyEvent::FallbackExpired,
                ] {
                    let (p, c, fx) = step_pty(phase.clone(), triggered, ev);
                    assert_eq!(p, PromptPhase::Done);
                    assert_eq!(c, triggered);
                    assert_eq!(&fx, expected_fx);
                }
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
        assert_eq!(
            c,
            CancelPhase::Triggered {
                recorded_surface: false
            }
        );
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
        assert_eq!(
            c,
            CancelPhase::Triggered {
                recorded_surface: false
            }
        );
        assert_eq!(fx, vec![PtyEffect::ForwardSignal(Signal::HUP)]);

        let (p, c, fx) = step_pty(
            p,
            c,
            PtyEvent::ExitBanner {
                conversation_id: "conv-late".to_owned(),
            },
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(
            c,
            CancelPhase::Triggered {
                recorded_surface: false
            }
        );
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
        assert_eq!(
            c,
            CancelPhase::Triggered {
                recorded_surface: true
            }
        );
        assert_eq!(
            fx,
            vec![PtyEffect::TriggerCancel {
                conversation_id: Some("conv-xyz-99".to_owned()),
            }]
        );
    }

    #[test]
    fn user_input_watcher_ignores_terminal_protocol_responses_across_chunks() {
        let mut watcher = UserInputWatcher::new();
        let responses = concat!(
            "\x1b[?62;1;2;6;22c",               // DA1
            "\x1b[>1;10;0c",                    // DA2
            "\x1b[24;1R",                       // CPR
            "\x1b[?2026;2$y",                   // DECRQM
            "\x1b[?0u",                         // Kitty keyboard query response
            "\x1b[I\x1b[O",                     // Focus in / focus out
            "\x1b]10;rgb:ffff/ffff/ffff\x07",   // OSC 10 BEL
            "\x1b]11;rgb:0000/0000/0000\x1b\\", // OSC 11 ST
            "\x1bP>|rex 1.0.1\x1b\\",           // XTVERSION DCS
            "\x1b_Gi=1;OK\x1b\\",               // APC
            "\x1b[200~\x1b[201~",               // Empty bracketed paste
            "\x00\x11\x13",                     // NUL / XON / XOFF
        );
        // Feed one byte at a time to exercise every split chunk boundary.
        for byte in responses.as_bytes() {
            assert!(!watcher.feed(&[*byte]));
        }
        assert!(!watcher.is_triggered());

        // Real pasted text after bracketed paste start triggers immediately.
        assert!(watcher.feed(b"\x1b[200~/agentelegraph register as \"peer\"\x1b[201~"));
        assert!(watcher.is_triggered());
    }

    #[test]
    fn user_input_watcher_detects_typing_control_keys_and_kitty_key_events() {
        for sample in [
            b"/".as_slice(),
            b"\r".as_slice(),
            b"\x03".as_slice(),
            b"\x1b[97u".as_slice(),
            b"\x1b[13;1u".as_slice(),
            "你好".as_bytes(),
        ] {
            let mut watcher = UserInputWatcher::new();
            assert!(
                watcher.feed(sample),
                "expected sample {sample:?} to trigger UserInputWatcher"
            );
        }
    }

    #[test]
    fn step_pty_user_input_cancels_pending_injection_without_firing_cancel() {
        let (p, c, fx) = step_pty(
            PromptPhase::WaitingMcp {
                prompt: "/agentelegraph register".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::UserInput,
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(c, CancelPhase::Armed);
        assert_eq!(
            fx,
            vec![PtyEffect::CancelFallbackTimer, PtyEffect::AbortMcpPoller]
        );

        let (p2, c2, fx2) = step_pty(
            PromptPhase::WaitingBoth {
                prompt: "/agentelegraph register".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::UserInput,
        );
        assert_eq!(p2, PromptPhase::Done);
        assert_eq!(c2, CancelPhase::Armed);
        assert_eq!(fx2, vec![PtyEffect::AbortMcpPoller]);

        let (p3, c3, fx3) = step_pty(
            PromptPhase::WaitingTui {
                prompt: "/agentelegraph register".to_owned(),
            },
            CancelPhase::Armed,
            PtyEvent::UserInput,
        );
        assert_eq!(p3, PromptPhase::Done);
        assert_eq!(c3, CancelPhase::Armed);
        assert!(fx3.is_empty());
    }
}
