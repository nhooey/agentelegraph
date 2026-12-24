#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
    injected_prompts: Vec<(String, PromptOrigin)>,
    cancel_conversation_ids: Vec<Option<String>>,
    forwarded_signals: Vec<Signal>,
    resize_count: usize,
    poller_active: bool,
    fallback_active: bool,
}

/// Reference model for the PTY lifecycle and prompt-origin state machine.
struct ReferencePtyModel {
    has_session_name: bool,
    signal_forwarded: bool,
    cancelled_session: bool,
    banner_pending: bool,
    pending_prompt: Option<(String, PromptOrigin)>,
    mcp_poll_active: bool,
    prompt_ready_pending: bool,
    mcp_ready_pending: bool,
    tui_ready: bool,
    mcp_ready: bool,
    fallback_active: bool,
    injected_prompts: Vec<(String, PromptOrigin)>,
    cancel_conversation_ids: Vec<Option<String>>,
    forwarded_signals: Vec<Signal>,
    resize_count: usize,
}

impl ReferencePtyModel {
    fn new(prompt: Option<(&str, PromptOrigin)>, has_session_name: bool) -> Self {
        let has_prompt = prompt.is_some();
        Self {
            has_session_name,
            signal_forwarded: false,
            cancelled_session: false,
            banner_pending: true,
            pending_prompt: prompt.map(|(p, o)| (p.to_owned(), o)),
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

    fn is_exiting(&self) -> bool {
        self.signal_forwarded || self.cancelled_session
    }

    fn trigger_cancel_once(&mut self, conversation_id: Option<String>) {
        let has_target = conversation_id.is_some() || self.has_session_name;
        if !self.cancelled_session && has_target {
            self.cancelled_session = true;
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
                    if !self.is_exiting()
                        && let Some(prompt) = self.pending_prompt.take()
                    {
                        self.mcp_poll_active = false;
                        self.injected_prompts.push(prompt);
                    }
                } else if self.pending_prompt.is_some() && !self.is_exiting() {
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
                    if !self.is_exiting()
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
                if !self.is_exiting()
                    && let Some(prompt) = self.pending_prompt.take()
                {
                    self.injected_prompts.push(prompt);
                }
            }
            PtyEvent::UserInput => {
                let cancels = self
                    .pending_prompt
                    .as_ref()
                    .is_some_and(|(_, origin)| *origin == PromptOrigin::AutoRegister);
                if !cancels {
                    return;
                }
                self.pending_prompt = None;
                self.prompt_ready_pending = false;
                self.mcp_ready_pending = false;
                self.fallback_active = false;
                self.mcp_poll_active = false;
            }
            PtyEvent::ExitBanner { conversation_id } => {
                if !self.banner_pending || self.cancelled_session {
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
                self.signal_forwarded = true;
                self.pending_prompt = None;
                self.fallback_active = false;
                self.mcp_poll_active = false;
                self.trigger_cancel_once(None);
                self.forwarded_signals.push(Signal::TERM);
            }
            PtyEvent::SigHup => {
                self.signal_forwarded = true;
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
    banner_open: bool,
    poller_active: bool,
    fallback_active: bool,
    injected_prompts: Vec<(String, PromptOrigin)>,
    cancel_conversation_ids: Vec<Option<String>>,
    forwarded_signals: Vec<Signal>,
    resize_count: usize,
}

impl StateMachineHarness {
    fn new(prompt: Option<(&str, PromptOrigin)>, has_session_name: bool) -> Self {
        let prompt_phase = match prompt {
            Some((p, origin)) => PromptPhase::WaitingBoth(PendingPrompt {
                prompt: p.to_owned(),
                origin,
            }),
            None => PromptPhase::Disabled,
        };
        Self {
            prompt_phase,
            cancel_phase: CancelPhase::new(has_session_name),
            banner_open: true,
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
                PtyEffect::InjectPrompt { prompt, origin } => {
                    self.injected_prompts.push((prompt, origin));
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
            PtyEvent::UserInput => self.prompt_phase.cancels_on_user_input(),
            PtyEvent::ExitBanner { .. } => {
                let open = self.banner_open && !self.cancel_phase.has_cancelled_session();
                if open {
                    self.banner_open = false;
                }
                open
            }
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

fn arb_prompt_origin() -> impl proptest::strategy::Strategy<Value = PromptOrigin> {
    proptest::prop_oneof![
        proptest::strategy::Just(PromptOrigin::AutoRegister),
        proptest::strategy::Just(PromptOrigin::ExplicitUser),
    ]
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
    fn step_pty_matches_reference_model_across_arbitrary_sequences(
        has_prompt in proptest::bool::ANY,
        origin in arb_prompt_origin(),
        has_session_name in proptest::bool::ANY,
        events in proptest::collection::vec(arb_pty_event(), 0..64),
    ) {
        let prompt = has_prompt.then_some(("/agentelegraph register as \"peer\"", origin));
        let mut reference = ReferencePtyModel::new(prompt, has_session_name);
        let mut sm = StateMachineHarness::new(prompt, has_session_name);

        for ev in events {
            reference.step(ev.clone());
            sm.step_guarded(ev);
            proptest::prop_assert_eq!(sm.observable(), reference.observable());
        }
    }

    #[test]
    fn step_pty_preserves_invariants_under_unguarded_arbitrary_sequences(
        has_prompt in proptest::bool::ANY,
        origin in arb_prompt_origin(),
        has_session_name in proptest::bool::ANY,
        events in proptest::collection::vec(arb_pty_event(), 0..64),
    ) {
        let prompt = has_prompt.then_some(("/agentelegraph register as \"peer\"", origin));
        let mut sm = StateMachineHarness::new(prompt, has_session_name);

        for ev in events {
            let prev_prompt = sm.prompt_phase.clone();
            let prev_cancel = sm.cancel_phase;
            let prev_injections = sm.injected_prompts.len();
            let is_winch = ev == PtyEvent::SigWinch;
            let is_user_input = ev == PtyEvent::UserInput;

            sm.step_unguarded(ev);

            // Single-injection and disabled invariants.
            if has_prompt {
                proptest::prop_assert!(sm.injected_prompts.len() <= 1);
            } else {
                proptest::prop_assert!(sm.injected_prompts.is_empty());
                proptest::prop_assert_eq!(&sm.prompt_phase, &PromptPhase::Disabled);
            }

            // Explicit user prompts are never cancelled by UserInput.
            if is_user_input && origin == PromptOrigin::ExplicitUser {
                proptest::prop_assert_eq!(&sm.prompt_phase, &prev_prompt);
            }

            // Single-cancellation invariant.
            proptest::prop_assert!(sm.cancel_conversation_ids.len() <= 1);
            proptest::prop_assert_eq!(
                sm.cancel_conversation_ids.len() == 1,
                sm.cancel_phase.has_cancelled_session()
            );
            proptest::prop_assert_eq!(
                sm.cancel_phase.has_recorded_surface(),
                sm.cancel_conversation_ids
                    .first()
                    .is_some_and(Option::is_some)
            );
            if !has_session_name {
                proptest::prop_assert!(
                    sm.cancel_conversation_ids.iter().all(Option::is_some),
                    "unnamed session must never trigger an unresolved cancel"
                );
            }

            // Never inject after exiting (signal forwarded or session cancelled).
            if prev_cancel.is_exiting() {
                proptest::prop_assert_eq!(sm.injected_prompts.len(), prev_injections);
            }
            if prev_cancel.has_cancelled_session() {
                proptest::prop_assert_eq!(
                    sm.cancel_phase.has_cancelled_session(),
                    prev_cancel.has_cancelled_session()
                );
                proptest::prop_assert_eq!(
                    sm.cancel_phase.has_recorded_surface(),
                    prev_cancel.has_recorded_surface()
                );
            }

            // Done is absorbing.
            if prev_prompt == PromptPhase::Done {
                proptest::prop_assert_eq!(&sm.prompt_phase, &PromptPhase::Done);
            }

            // Timer and poller ownership match PromptPhase exactly.
            proptest::prop_assert_eq!(
                sm.fallback_active,
                matches!(sm.prompt_phase, PromptPhase::WaitingMcp(_))
            );
            proptest::prop_assert_eq!(
                sm.poller_active,
                matches!(
                    sm.prompt_phase,
                    PromptPhase::WaitingBoth(_) | PromptPhase::WaitingMcp(_)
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

fn auto_prompt(text: &str) -> PendingPrompt {
    PendingPrompt {
        prompt: text.to_owned(),
        origin: PromptOrigin::AutoRegister,
    }
}

fn explicit_prompt(text: &str) -> PendingPrompt {
    PendingPrompt {
        prompt: text.to_owned(),
        origin: PromptOrigin::ExplicitUser,
    }
}

#[test]
fn step_pty_differential_duplicate_and_out_of_order_events() {
    let armed = CancelPhase::new(true);

    // Duplicate TuiReady in WaitingMcp must not restart fallback timer or inject.
    let (p, c, fx) = step_pty(
        PromptPhase::WaitingMcp(auto_prompt("p")),
        armed,
        PtyEvent::TuiReady,
    );
    assert_eq!(p, PromptPhase::WaitingMcp(auto_prompt("p")));
    assert_eq!(c, armed);
    assert!(fx.is_empty());

    // Duplicate McpReady in WaitingTui must not double-abort or inject.
    let (p, c, fx) = step_pty(
        PromptPhase::WaitingTui(auto_prompt("p")),
        armed,
        PtyEvent::McpReady,
    );
    assert_eq!(p, PromptPhase::WaitingTui(auto_prompt("p")));
    assert_eq!(c, armed);
    assert!(fx.is_empty());

    // Spurious FallbackExpired outside WaitingMcp is a no-op when not exiting.
    for phase in [
        PromptPhase::Disabled,
        PromptPhase::WaitingBoth(auto_prompt("p")),
        PromptPhase::WaitingTui(auto_prompt("p")),
        PromptPhase::Done,
    ] {
        let (p, c, fx) = step_pty(phase.clone(), armed, PtyEvent::FallbackExpired);
        assert_eq!(p, phase);
        assert_eq!(c, armed);
        assert!(fx.is_empty());
    }
}

#[test]
fn step_pty_differential_active_prompt_with_exiting_cancel_phase_never_injects() {
    let cases = [
        (
            PromptPhase::WaitingBoth(auto_prompt("p")),
            vec![PtyEffect::AbortMcpPoller],
        ),
        (
            PromptPhase::WaitingMcp(auto_prompt("p")),
            vec![PtyEffect::CancelFallbackTimer, PtyEffect::AbortMcpPoller],
        ),
        (PromptPhase::WaitingTui(auto_prompt("p")), vec![]),
    ];
    let exiting_states = [
        CancelPhase {
            has_session_name: false,
            signal_forwarded: true,
            cancelled_session: false,
            recorded_surface: false,
        },
        CancelPhase {
            has_session_name: true,
            signal_forwarded: true,
            cancelled_session: true,
            recorded_surface: false,
        },
        CancelPhase {
            has_session_name: false,
            signal_forwarded: false,
            cancelled_session: true,
            recorded_surface: true,
        },
    ];
    for exiting in exiting_states {
        for (phase, expected_fx) in &cases {
            for ev in [
                PtyEvent::TuiReady,
                PtyEvent::McpReady,
                PtyEvent::FallbackExpired,
            ] {
                let (p, c, fx) = step_pty(phase.clone(), exiting, ev);
                assert_eq!(p, PromptPhase::Done);
                assert_eq!(c, exiting);
                assert_eq!(&fx, expected_fx);
            }
        }
    }
}

#[test]
fn step_pty_differential_repeated_cancel_signals_forward_each_signal_but_cancel_once_when_named() {
    let (p, c, fx) = step_pty(
        PromptPhase::WaitingMcp(auto_prompt("p")),
        CancelPhase::new(true),
        PtyEvent::SigTerm,
    );
    assert_eq!(p, PromptPhase::Done);
    assert_eq!(
        c,
        CancelPhase {
            has_session_name: true,
            signal_forwarded: true,
            cancelled_session: true,
            recorded_surface: false,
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
    assert!(c.has_cancelled_session());
    assert_eq!(fx, vec![PtyEffect::ForwardSignal(Signal::HUP)]);

    let (p, c, fx) = step_pty(
        p,
        c,
        PtyEvent::ExitBanner {
            conversation_id: "conv-late".to_owned(),
        },
    );
    assert_eq!(p, PromptPhase::Done);
    assert!(c.has_cancelled_session());
    assert!(!c.has_recorded_surface());
    assert!(fx.is_empty());
}

#[test]
fn step_pty_unnamed_sigterm_and_sighup_followed_by_exit_banner_cancels_resumed_session() {
    for (first_sig_ev, expected_sig) in [
        (PtyEvent::SigTerm, Signal::TERM),
        (PtyEvent::SigHup, Signal::HUP),
    ] {
        // Resumed `--continue` session: no session_name known at launch.
        let (p, c, fx) = step_pty(
            PromptPhase::WaitingMcp(auto_prompt("p")),
            CancelPhase::new(false),
            first_sig_ev,
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(
            c,
            CancelPhase {
                has_session_name: false,
                signal_forwarded: true,
                cancelled_session: false,
                recorded_surface: false,
            }
        );
        // Signal is forwarded and prompt cleaned up, but no unresolved TriggerCancel is emitted.
        assert_eq!(
            fx,
            vec![
                PtyEffect::CancelFallbackTimer,
                PtyEffect::AbortMcpPoller,
                PtyEffect::ForwardSignal(expected_sig),
            ]
        );

        // Later, `agy` prints its exit banner with the resumed conversation_id.
        let (p, c, fx) = step_pty(
            p,
            c,
            PtyEvent::ExitBanner {
                conversation_id: "conv-resumed-sig".to_owned(),
            },
        );
        assert_eq!(p, PromptPhase::Done);
        assert_eq!(
            c,
            CancelPhase {
                has_session_name: false,
                signal_forwarded: true,
                cancelled_session: true,
                recorded_surface: true,
            }
        );
        assert_eq!(
            fx,
            vec![PtyEffect::TriggerCancel {
                conversation_id: Some("conv-resumed-sig".to_owned()),
            }]
        );
    }
}

#[test]
fn step_pty_exit_banner_propagates_conversation_id_into_trigger_cancel() {
    let (p, c, fx) = step_pty(
        PromptPhase::Done,
        CancelPhase::new(false),
        PtyEvent::ExitBanner {
            conversation_id: "conv-xyz-99".to_owned(),
        },
    );
    assert_eq!(p, PromptPhase::Done);
    assert_eq!(
        c,
        CancelPhase {
            has_session_name: false,
            signal_forwarded: false,
            cancelled_session: true,
            recorded_surface: true,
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
fn step_pty_user_input_cancels_auto_register_but_preserves_explicit_user_prompt() {
    let armed = CancelPhase::new(true);

    let (p, c, fx) = step_pty(
        PromptPhase::WaitingMcp(auto_prompt("/agentelegraph register")),
        armed,
        PtyEvent::UserInput,
    );
    assert_eq!(p, PromptPhase::Done);
    assert_eq!(c, armed);
    assert_eq!(
        fx,
        vec![PtyEffect::CancelFallbackTimer, PtyEffect::AbortMcpPoller]
    );

    let (p2, c2, fx2) = step_pty(
        PromptPhase::WaitingBoth(auto_prompt("/agentelegraph register")),
        armed,
        PtyEvent::UserInput,
    );
    assert_eq!(p2, PromptPhase::Done);
    assert_eq!(c2, armed);
    assert_eq!(fx2, vec![PtyEffect::AbortMcpPoller]);

    let (p3, c3, fx3) = step_pty(
        PromptPhase::WaitingTui(auto_prompt("/agentelegraph register")),
        armed,
        PtyEvent::UserInput,
    );
    assert_eq!(p3, PromptPhase::Done);
    assert_eq!(c3, armed);
    assert!(fx3.is_empty());

    // Explicit `-i` / `--prompt-interactive` prompts are never cancelled by UserInput.
    for phase in [
        PromptPhase::WaitingBoth(explicit_prompt("fix failing tests")),
        PromptPhase::WaitingMcp(explicit_prompt("fix failing tests")),
        PromptPhase::WaitingTui(explicit_prompt("fix failing tests")),
    ] {
        let (next_p, next_c, fx) = step_pty(phase.clone(), armed, PtyEvent::UserInput);
        assert_eq!(next_p, phase);
        assert_eq!(next_c, armed);
        assert!(fx.is_empty());
    }
}
