//! Pure PTY lifecycle and prompt-injection state transitions for `agentelegraph launch agy`.

#[cfg(test)]
mod tests;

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
