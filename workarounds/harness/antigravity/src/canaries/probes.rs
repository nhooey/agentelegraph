use std::env;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::{
    AGY_EXIT_BANNER, CANARY_LLM_FALLBACK_MARKER, CANARY_MUTATED_TOKEN, CANARY_PING_TOOL,
    CANARY_PLAIN_USER_MARKDOWN_MARKER, CANARY_PUSH_NOTIFICATION_MARKER,
    CANARY_PUSH_NOTIFICATION_METHOD, CANARY_PUSH_SETUP_TOKEN, CANARY_STDIO_BG_ACK_MARKER,
    CANARY_USER_MARKDOWN_MARKER, ProbeKind, TURN1_TOOLS_LIST_DELAY_MS,
};
use crate::mock_server::{CancelSignals, RunningMockServer};
use crate::report::{
    AntigravityHostSurface, ExitHangObservation, HookConversationServiceEnvObservation,
    HookUserMarkdownObservation, McpPushChannelCapabilityObservation,
    PreInvocationTerminateUserMarkdownObservation, PreToolUseOverwriteObservation, ProbeResult,
    ProbeStatus, SidecarAgentapiAvailabilityObservation, StdioBackgroundHintsObservation,
    Turn1RaceObservation, make_probe_result,
};
use crate::runtime::{
    TmuxServerGuard, init_hook_probe_workspace, init_hook_user_markdown_probe_workspace,
    init_overwrite_probe_workspace, init_pre_invocation_terminate_probe_workspace,
    init_probe_workspace, init_sidecar_probe_workspace,
    init_stdio_background_hints_probe_workspace, read_command_output, resolve_binary_on_path,
};
use crate::trust_prompt::{
    ProjectTrustPromptState, confirm_project_trust_prompt_from_screen,
    poll_and_confirm_project_trust_prompt,
};

pub(crate) fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if ch != '\r' {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn detect_exit_banner(screen_text: &str) -> bool {
    strip_ansi(screen_text).contains(AGY_EXIT_BANNER)
}

pub(crate) fn detect_auth_or_network_error(screen_text: &str) -> Option<&'static str> {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[(&str, &[&str])] = &[
        (
            "oauth-login-required",
            &[
                "sign in",
                "log in",
                "authenticate",
                "oauth",
                "accounts.google",
            ],
        ),
        (
            "network-or-tls-error",
            &[
                "econnrefused",
                "enotfound",
                "etimedout",
                "getaddrinfo",
                "fetch failed",
                "network error",
            ],
        ),
        (
            "quota-or-rate-limit",
            &["rate limit", "quota exceeded", "resource_exhausted"],
        ),
    ];
    PATTERNS
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| lower.contains(needle)))
        .map(|(label, _)| *label)
}

pub(crate) fn detect_tool_missing_response(screen_text: &str) -> bool {
    let cleaned = strip_ansi(screen_text);
    if cleaned.contains("CANARY_TOOL_MISSING") {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    let mentions_missing = [
        "not available",
        "unavailable",
        "cannot find",
        "don't have",
        "do not have",
        "no mcp tool",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    mentions_missing && (lower.contains(CANARY_PING_TOOL) || lower.contains("mcp"))
}

pub(crate) fn detect_protobuf_panic_or_hook_error(screen_text: &str) -> bool {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "panic:",
        "panicked:",
        "panicked at",
        "cannot convert string to message",
        "scrubinternalfields",
        "protobuf",
        "protojson",
        "scrubbing",
        "runtime error:",
        "failed to execute hook",
        "hook error",
        "internal error",
    ];
    PATTERNS.iter().any(|needle| lower.contains(needle))
}

pub(crate) fn detect_push_channel_capability(capabilities: Option<&Value>) -> Option<String> {
    let obj = capabilities?.as_object()?;
    let is_push_key = |key: &str| {
        let lower = key.to_ascii_lowercase();
        lower.contains("channel") || lower.contains("push")
    };

    if let Some(key) = obj.keys().find(|key| is_push_key(key)) {
        return Some(key.clone());
    }
    if let Some(experimental) = obj.get("experimental").and_then(Value::as_object)
        && let Some(key) = experimental.keys().find(|key| is_push_key(key))
    {
        return Some(format!("experimental.{key}"));
    }
    None
}

const MIN_PUSH_WAKE_BUDGET: Duration = Duration::from_millis(250);

/// Returns `true` when the `mcp-push-channel-capability` probe's setup turn has
/// completed (either via `canary_ping` or after MCP + SSE initialization and an
/// idle/tool-missing turn-1 reply) so the server can emit its SSE push probe.
pub(crate) fn mcp_push_setup_ready(
    ping_tool_called: bool,
    initialize_seen: bool,
    sse_connected: bool,
    cleaned_screen: &str,
) -> bool {
    if ping_tool_called {
        return true;
    }
    initialize_seen
        && sse_connected
        && (cleaned_screen.matches("CANARY_IDLE_READY").count() >= 2
            || detect_tool_missing_response(cleaned_screen))
}

/// Computes the pre-push settle delay from the remaining probe budget, or
/// returns `None` when not enough time remains to observe a wake window.
pub(crate) fn mcp_push_settle_delay(remaining: Duration) -> Option<Duration> {
    if remaining <= MIN_PUSH_WAKE_BUDGET {
        return None;
    }
    Some(Duration::from_secs(1).min(remaining / 3))
}

/// Returns `true` when an idle-session wake signal was observed after emitting
/// the SSE push notification.
///
/// When `setup_done` is `false` (fallback push after `initialize` + `GET /mcp`
/// SSE without confirmed turn-1 completion), only the push-specific screen
/// marker counts so late turn-1 MCP POSTs cannot trigger a false positive.
pub(crate) fn mcp_push_wake_observed(
    setup_done: bool,
    post_push_request_seen: bool,
    baseline_screen: &str,
    current_screen: &str,
) -> bool {
    let marker_appeared = !baseline_screen.contains(CANARY_PUSH_NOTIFICATION_MARKER)
        && current_screen.contains(CANARY_PUSH_NOTIFICATION_MARKER);
    (setup_done && post_push_request_seen) || marker_appeared
}

pub(crate) fn detect_sidecar_cli_help(help_text: &str) -> bool {
    let lower = help_text.to_ascii_lowercase();
    lower.contains("sidecar")
}

pub(crate) fn detect_agentapi_send_message_help(help_text: &str) -> bool {
    let lower = help_text.to_ascii_lowercase();
    lower.contains("send-message")
}

pub(crate) const fn classify_host_surface(
    agy_help_inspected: bool,
    agentapi_on_path: bool,
    agentapi_send_message_supported: bool,
) -> AntigravityHostSurface {
    if agentapi_on_path && agentapi_send_message_supported {
        AntigravityHostSurface::AntigravityApp
    } else if agy_help_inspected {
        AntigravityHostSurface::AgyCli
    } else {
        AntigravityHostSurface::Unknown
    }
}

// ---------------------------------------------------------------------------
// Exit-hang probe state machine
// ---------------------------------------------------------------------------

/// Pure execution stages of the `exit-hang` probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangStage {
    WaitingForParkedTool,
    AwaitingExitBanner,
    AwaitingCleanExit,
    Finished(ExitHangTerminal),
}

/// Terminal phase reached by the `exit-hang` polling loop before final
/// domain outcome classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangTerminal {
    NeverParked,
    BannerTimedOut { exited_without_banner: bool },
    ExitedAfterBanner,
    HungAfterBanner,
}

/// Events observed by the async probe shell and fed into `ExitHangStage::advance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangEvent {
    ParkedToolCalled,
    BannerSeen { pane_dead: bool },
    PaneExited { final_screen_has_banner: bool },
    StageTimedOut,
}

impl ExitHangStage {
    pub(crate) const fn advance(self, event: ExitHangEvent) -> Self {
        match (self, event) {
            (Self::WaitingForParkedTool, ExitHangEvent::ParkedToolCalled) => {
                Self::AwaitingExitBanner
            }
            (
                Self::WaitingForParkedTool,
                ExitHangEvent::PaneExited { .. } | ExitHangEvent::StageTimedOut,
            ) => Self::Finished(ExitHangTerminal::NeverParked),
            (Self::WaitingForParkedTool, ExitHangEvent::BannerSeen { .. }) => self,

            (Self::AwaitingExitBanner, ExitHangEvent::BannerSeen { pane_dead: true }) => {
                Self::Finished(ExitHangTerminal::ExitedAfterBanner)
            }
            (Self::AwaitingExitBanner, ExitHangEvent::BannerSeen { pane_dead: false }) => {
                Self::AwaitingCleanExit
            }
            (
                Self::AwaitingExitBanner,
                ExitHangEvent::PaneExited {
                    final_screen_has_banner: true,
                },
            ) => Self::Finished(ExitHangTerminal::ExitedAfterBanner),
            (
                Self::AwaitingExitBanner,
                ExitHangEvent::PaneExited {
                    final_screen_has_banner: false,
                },
            ) => Self::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: true,
            }),
            (Self::AwaitingExitBanner, ExitHangEvent::StageTimedOut) => {
                Self::Finished(ExitHangTerminal::BannerTimedOut {
                    exited_without_banner: false,
                })
            }
            (Self::AwaitingExitBanner, ExitHangEvent::ParkedToolCalled) => self,

            (Self::AwaitingCleanExit, ExitHangEvent::PaneExited { .. }) => {
                Self::Finished(ExitHangTerminal::ExitedAfterBanner)
            }
            (Self::AwaitingCleanExit, ExitHangEvent::StageTimedOut) => {
                Self::Finished(ExitHangTerminal::HungAfterBanner)
            }
            (
                Self::AwaitingCleanExit,
                ExitHangEvent::ParkedToolCalled | ExitHangEvent::BannerSeen { .. },
            ) => self,

            (
                Self::Finished(terminal),
                ExitHangEvent::ParkedToolCalled
                | ExitHangEvent::BannerSeen { .. }
                | ExitHangEvent::PaneExited { .. }
                | ExitHangEvent::StageTimedOut,
            ) => Self::Finished(terminal),
        }
    }
}

/// Final domain outcome of the `exit-hang` probe, decoupled from the
/// read-only `ExitHangObservation` JSON telemetry view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangOutcome {
    AuthOrNetworkError {
        error: &'static str,
        parked_tool_called: bool,
        banner_seen: bool,
        exited_cleanly_after_banner: bool,
        timed_out: bool,
        signals: CancelSignals,
    },
    NeverParked {
        banner_seen: bool,
        signals: CancelSignals,
    },
    BannerNotSeen {
        exited_cleanly_after_banner: bool,
        signals: CancelSignals,
    },
    ExitedCleanlyAfterBanner {
        timed_out: bool,
        signals: CancelSignals,
    },
    HungAfterBanner {
        timed_out: bool,
        signals: CancelSignals,
    },
}

impl ExitHangOutcome {
    pub(crate) const fn from_terminal(
        terminal: ExitHangTerminal,
        parked_tool_called: bool,
        final_screen_has_banner: bool,
        signals: CancelSignals,
        auth_or_network_error: Option<&'static str>,
    ) -> Self {
        let (banner_seen, exited_cleanly_after_banner, timed_out) = match terminal {
            ExitHangTerminal::NeverParked => (final_screen_has_banner, false, true),
            ExitHangTerminal::BannerTimedOut {
                exited_without_banner,
            } => (final_screen_has_banner, exited_without_banner, true),
            ExitHangTerminal::ExitedAfterBanner => (true, true, false),
            ExitHangTerminal::HungAfterBanner => (true, false, false),
        };

        if let Some(error) = auth_or_network_error {
            return Self::AuthOrNetworkError {
                error,
                parked_tool_called,
                banner_seen,
                exited_cleanly_after_banner,
                timed_out,
                signals,
            };
        }

        if !parked_tool_called {
            return Self::NeverParked {
                banner_seen,
                signals,
            };
        }

        if !banner_seen {
            return Self::BannerNotSeen {
                exited_cleanly_after_banner,
                signals,
            };
        }

        if exited_cleanly_after_banner {
            Self::ExitedCleanlyAfterBanner { timed_out, signals }
        } else {
            Self::HungAfterBanner { timed_out, signals }
        }
    }

    pub(crate) const fn observation(self) -> ExitHangObservation {
        match self {
            Self::AuthOrNetworkError {
                error,
                parked_tool_called,
                banner_seen,
                exited_cleanly_after_banner,
                timed_out,
                signals,
            } => ExitHangObservation {
                parked_tool_called,
                banner_seen,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner,
                timed_out,
                auth_or_network_error: Some(error),
            },
            Self::NeverParked {
                banner_seen,
                signals,
            } => ExitHangObservation {
                parked_tool_called: false,
                banner_seen,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: false,
                timed_out: true,
                auth_or_network_error: None,
            },
            Self::BannerNotSeen {
                exited_cleanly_after_banner,
                signals,
            } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: false,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner,
                timed_out: true,
                auth_or_network_error: None,
            },
            Self::ExitedCleanlyAfterBanner { timed_out, signals } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: true,
                timed_out,
                auth_or_network_error: None,
            },
            Self::HungAfterBanner { timed_out, signals } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: false,
                timed_out,
                auth_or_network_error: None,
            },
        }
    }

    pub(crate) fn into_probe_result(self) -> ProbeResult {
        let spec = ProbeKind::ExitHang.spec();
        let obs = self.observation();
        let signals_json = serde_json::to_value(&obs).unwrap_or(Value::Null);

        let (status, reason) = match self {
            Self::AuthOrNetworkError { error, .. } => (
                ProbeStatus::Inconclusive,
                format!("agy hit an external auth/network condition ({error})"),
            ),
            Self::NeverParked { .. } => (
                ProbeStatus::Inconclusive,
                "bare agy never called the parked canary_park MCP tool before timeout".to_owned(),
            ),
            Self::BannerNotSeen { .. } => (
                ProbeStatus::Inconclusive,
                "agy did not print the /exit resume banner before timeout".to_owned(),
            ),
            Self::ExitedCleanlyAfterBanner { signals, .. } if signals.any() => (
                ProbeStatus::Fixed,
                "agy sent cancellation/disconnect and exited cleanly after /exit".to_owned(),
            ),
            Self::ExitedCleanlyAfterBanner { .. } => (
                ProbeStatus::Fixed,
                "agy exited cleanly after /exit without hanging on the parked MCP tool".to_owned(),
            ),
            Self::HungAfterBanner { signals, .. } if signals.any() => (
                ProbeStatus::Inconclusive,
                "agy sent a cancel/disconnect signal after /exit but did not exit cleanly within the check window".to_owned(),
            ),
            Self::HungAfterBanner { .. } => (
                ProbeStatus::StillBroken,
                "agy printed the exit banner and hung with zero MCP cancel/DELETE/close signals until released".to_owned(),
            ),
        };

        make_probe_result(spec, status, reason, signals_json)
    }
}

// ---------------------------------------------------------------------------
// Turn-1 MCP race probe outcome
// ---------------------------------------------------------------------------

/// Final domain outcome of the `turn1-mcp-race` probe, keeping
/// `Turn1RaceObservation` strictly as a read-only JSON telemetry view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn1RaceOutcome {
    AuthOrNetworkError {
        error: &'static str,
        tools_list_requested: bool,
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    ToolsListNotRequested {
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    ProbeToolCalledOnTurn1 {
        tools_list_delay_ms: u64,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    Turn1FinishedWithoutTool {
        tools_list_delay_ms: u64,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    TimedOut {
        tools_list_delay_ms: u64,
    },
}

impl Turn1RaceOutcome {
    pub(crate) const fn from_signals(
        tools_list_requested: bool,
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
        auth_or_network_error: Option<&'static str>,
    ) -> Self {
        if let Some(error) = auth_or_network_error {
            return Self::AuthOrNetworkError {
                error,
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if !tools_list_requested {
            return Self::ToolsListNotRequested {
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if probe_tool_called_on_turn1 {
            return Self::ProbeToolCalledOnTurn1 {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if tool_missing_reported || turn1_completed {
            return Self::Turn1FinishedWithoutTool {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        Self::TimedOut {
            tools_list_delay_ms,
        }
    }

    pub(crate) const fn observation(self) -> Turn1RaceObservation {
        match self {
            Self::AuthOrNetworkError {
                error,
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: Some(error),
            },
            Self::ToolsListNotRequested {
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: false,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::ProbeToolCalledOnTurn1 {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: true,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::Turn1FinishedWithoutTool {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: false,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::TimedOut {
                tools_list_delay_ms,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: false,
                turn1_completed: false,
                tool_missing_reported: false,
                timed_out: true,
                auth_or_network_error: None,
            },
        }
    }

    pub(crate) fn into_probe_result(self) -> ProbeResult {
        let spec = ProbeKind::Turn1McpRace.spec();
        let obs = self.observation();
        let signals = serde_json::to_value(&obs).unwrap_or(Value::Null);

        let (status, reason) = match self {
            Self::AuthOrNetworkError { error, .. } => (
                ProbeStatus::Inconclusive,
                format!("agy hit an external auth/network condition ({error})"),
            ),
            Self::ToolsListNotRequested { .. } => (
                ProbeStatus::Inconclusive,
                "bare agy never requested tools/list from the local mock MCP server".to_owned(),
            ),
            Self::ProbeToolCalledOnTurn1 { .. } => (
                ProbeStatus::Fixed,
                "bare agy waited for delayed tools/list and called canary_ping on turn 1"
                    .to_owned(),
            ),
            Self::Turn1FinishedWithoutTool { .. } => (
                ProbeStatus::StillBroken,
                "turn 1 finished without calling canary_ping while tools/list was delayed"
                    .to_owned(),
            ),
            Self::TimedOut { .. } => (
                ProbeStatus::Inconclusive,
                "turn 1 neither called canary_ping nor completed before timeout".to_owned(),
            ),
        };

        make_probe_result(spec, status, reason, signals)
    }
}

// ---------------------------------------------------------------------------
// Hook ConversationService env probe
// ---------------------------------------------------------------------------

fn parse_hook_env_probe_output(raw: &str) -> (bool, bool, bool) {
    let mut has_ls_address = false;
    let mut has_csrf_token = false;
    let mut has_conversation_id = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("ls_address=") {
            has_ls_address = val == "1";
        } else if let Some(val) = trimmed.strip_prefix("csrf_token=") {
            has_csrf_token = val == "1";
        } else if let Some(val) = trimmed.strip_prefix("conversation_id=") {
            has_conversation_id = val == "1";
        }
    }
    (has_ls_address, has_csrf_token, has_conversation_id)
}

fn classify_hook_conversation_service_env(
    obs: &HookConversationServiceEnvObservation,
) -> ProbeResult {
    let spec = ProbeKind::HookConversationServiceEnv.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.session_start_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the SessionStart hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.has_ls_address && obs.has_csrf_token {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy injected ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into the SessionStart hook subprocess".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "SessionStart fired without ANTIGRAVITY_LS_ADDRESS and/or ANTIGRAVITY_CSRF_TOKEN in the hook environment".to_owned(),
        signals,
    )
}

fn classify_pre_tool_use_overwrite(obs: &PreToolUseOverwriteObservation) -> ProbeResult {
    let spec = ProbeKind::PreToolUseOverwrite.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.pre_tool_use_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreToolUse hook before timeout".to_owned(),
            signals,
        );
    }

    if !obs.tool_called {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "PreToolUse fired but bare agy never called the canary_ping MCP tool before timeout"
                .to_owned(),
            signals,
        );
    }

    if obs.overwrite_applied {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy applied PreToolUse overwrite mutation to MCP tool arguments".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "PreToolUse returned overwrite but bare agy delivered unmutated arguments to the MCP server"
            .to_owned(),
        signals,
    )
}

fn classify_hook_user_markdown(obs: &HookUserMarkdownObservation) -> ProbeResult {
    let spec = ProbeKind::HookUserMarkdown.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.hook_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreInvocation hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.panic_or_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "plain hook systemMessage.metadata.user_markdown triggered a ScrubInternalFields protobuf panic or hook error".to_owned(),
            signals,
        );
    }

    if obs.user_markdown_rendered {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "plain hook systemMessage.metadata.user_markdown rendered inline without protobuf scrubbing panics".to_owned(),
            signals,
        );
    }

    if obs.turn_completed {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "plain hook systemMessage.metadata.user_markdown did not render before the turn completed".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "PreInvocation fired without observable user_markdown rendering, turn completion, or error before timeout".to_owned(),
        signals,
    )
}

fn classify_pre_invocation_terminate_user_markdown(
    obs: &PreInvocationTerminateUserMarkdownObservation,
) -> ProbeResult {
    let spec = ProbeKind::PreInvocationTerminateUserMarkdown.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.pre_invocation_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreInvocation hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.panic_or_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "PreInvocation with terminationBehavior='terminate' and metadata.user_markdown triggered a panic or hook error".to_owned(),
            signals,
        );
    }

    if obs.llm_fallback_executed {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "PreInvocation returned terminationBehavior='terminate' with metadata.user_markdown, but bare agy failed open and ran the LLM turn".to_owned(),
            signals,
        );
    }

    if obs.user_markdown_rendered {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "PreInvocation terminated the turn cleanly and rendered metadata.user_markdown inline without panicking".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "PreInvocation fired without observable user_markdown rendering, LLM fallback, or error before timeout".to_owned(),
        signals,
    )
}

fn classify_mcp_push_channel_capability(obs: &McpPushChannelCapabilityObservation) -> ProbeResult {
    let spec = ProbeKind::McpPushChannelCapability.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.initialize_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never sent MCP initialize to the local mock server before timeout".to_owned(),
            signals,
        );
    }

    if let Some(capability) = obs.advertised_push_capability.as_deref() {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            format!(
                "bare agy advertised MCP push-channel client capability '{capability}' during initialize"
            ),
            signals,
        );
    }

    if obs.idle_session_woke {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy woke the idle conversation on a server-initiated GET /mcp SSE notification"
                .to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "bare agy advertised no MCP push-channel capability and did not wake on server-initiated GET /mcp SSE notifications".to_owned(),
        signals,
    )
}

fn classify_sidecar_agentapi_availability(
    obs: &SidecarAgentapiAvailabilityObservation,
) -> ProbeResult {
    let spec = ProbeKind::SidecarAgentapiAvailability.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if !obs.throwaway_sidecar_manifest_valid {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "failed to prepare or verify throwaway sidecar.json probe manifest".to_owned(),
            signals,
        );
    }

    if obs.agentapi_on_path && obs.agentapi_send_message_supported {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "installed Antigravity runtime exposes agentapi send-message support for sidecar push delivery".to_owned(),
            signals,
        );
    }

    if obs.sidecar_cli_supported {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "installed agy CLI documents Sidecar management support in --help".to_owned(),
            signals,
        );
    }

    if !obs.agy_help_inspected {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "unable to inspect agy --help output and agentapi is not available on PATH".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "installed agy CLI does not expose Sidecar management or agentapi send-message support"
            .to_owned(),
        signals,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StdioMockEvents {
    pub(crate) initialize_seen: bool,
    pub(crate) tools_list_seen: bool,
    pub(crate) parked_tool_called: bool,
    pub(crate) cancel_notification_seen: bool,
    pub(crate) stdin_eof_seen: bool,
}

pub(crate) fn parse_stdio_mock_log(raw: &str) -> StdioMockEvents {
    let mut events = StdioMockEvents::default();
    for line in raw.lines() {
        match line.trim() {
            "initialize=1" => events.initialize_seen = true,
            "tools_list=1" => events.tools_list_seen = true,
            "parked_tool_called=1" => events.parked_tool_called = true,
            "cancel_notification_seen=1" => events.cancel_notification_seen = true,
            "stdin_eof_seen=1" => events.stdin_eof_seen = true,
            _ => {}
        }
    }
    events
}

pub(crate) fn detect_tool_timeout_error(screen_text: &str) -> bool {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "tool call timed out",
        "request timed out",
        "mcp error -32001",
        "deadline exceeded",
        "context deadline exceeded",
    ];
    PATTERNS.iter().any(|needle| lower.contains(needle))
}

fn classify_stdio_background_hints(obs: &StdioBackgroundHintsObservation) -> ProbeResult {
    let spec = ProbeKind::StdioBackgroundHints.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.initialize_seen || !obs.tools_list_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never initialized or requested tools/list from the local stdio MCP server before timeout".to_owned(),
            signals,
        );
    }

    if !obs.parked_tool_called {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy connected to the stdio MCP server but never called canary_park before timeout"
                .to_owned(),
            signals,
        );
    }

    if obs.timeout_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "bare agy timed out the parked stdio MCP tool instead of honoring timeoutSeconds=-1"
                .to_owned(),
            signals,
        );
    }

    if !obs.background_ack_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "bare agy called canary_park over stdio but did not park it in the background (background='always' not honored)".to_owned(),
            signals,
        );
    }

    if obs.exited_cleanly_after_banner || obs.cancel_notification_seen || obs.stdin_eof_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json and closed/cancelled cleanly on /exit".to_owned(),
            signals,
        );
    }

    if obs.banner_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json (note: /exit hung without closing stdio stdin, matching the upstream exit-hang bug)".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "bare agy honored stdio background hints, but did not print the /exit resume banner before timeout".to_owned(),
        signals,
    )
}

// ---------------------------------------------------------------------------
// Async probe shells
// ---------------------------------------------------------------------------

async fn drive_exit_hang_stages(
    server: &RunningMockServer,
    tmux: &TmuxServerGuard,
    target: &str,
    deadline: Instant,
) -> ExitHangTerminal {
    let mut stage = ExitHangStage::WaitingForParkedTool;
    loop {
        match stage {
            ExitHangStage::WaitingForParkedTool => {
                let mut trust_prompt = ProjectTrustPromptState::Pending;
                while Instant::now() < deadline {
                    if server.state.parked_tool_called.load(Ordering::SeqCst) {
                        stage = stage.advance(ExitHangEvent::ParkedToolCalled);
                        break;
                    }
                    if tmux.pane_is_dead(target) {
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: false,
                        });
                        break;
                    }
                    let (next_trust_prompt, confirmed_now) =
                        poll_and_confirm_project_trust_prompt(trust_prompt, tmux, target).await;
                    trust_prompt = next_trust_prompt;
                    if confirmed_now {
                        continue;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::WaitingForParkedTool {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::AwaitingExitBanner => {
                sleep(Duration::from_millis(400)).await;
                tmux.send_line(target, "/exit");

                let banner_deadline = (Instant::now() + Duration::from_secs(8)).min(deadline);
                while Instant::now() < banner_deadline {
                    let screen = tmux.capture_pane(target);
                    if detect_exit_banner(&screen) {
                        stage = stage.advance(ExitHangEvent::BannerSeen {
                            pane_dead: tmux.pane_is_dead(target),
                        });
                        break;
                    }
                    if tmux.pane_is_dead(target) {
                        let final_screen = tmux.capture_pane(target);
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: detect_exit_banner(&final_screen),
                        });
                        break;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::AwaitingExitBanner {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::AwaitingCleanExit => {
                let exit_window = Instant::now() + Duration::from_secs(5);
                while Instant::now() < exit_window {
                    if tmux.pane_is_dead(target) {
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: true,
                        });
                        break;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::AwaitingCleanExit {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::Finished(terminal) => return terminal,
        }
    }
}

pub(crate) async fn run_exit_hang_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::ExitHang, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "timeoutSeconds": -1,
                "tools": {
                    "canary_park": {
                        "eager": true,
                        "background": "always"
                    }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("exit-hang");
    let session = "canary-exit-hang";
    let target = "canary-exit-hang:0.0";
    let prompt = "Call the canary_park MCP tool immediately with label='exit-hang-canary' and do not ask follow-up questions.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for exit-hang probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let terminal = drive_exit_hang_stages(&server, &tmux, target, deadline).await;

    let screen = tmux.capture_pane(target);
    let outcome = ExitHangOutcome::from_terminal(
        terminal,
        server.state.parked_tool_called.load(Ordering::SeqCst),
        detect_exit_banner(&screen),
        server.state.cancel_signals(),
        detect_auth_or_network_error(&screen),
    );

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(outcome.into_probe_result())
}

pub(crate) async fn run_turn1_mcp_race_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server =
        RunningMockServer::start(ProbeKind::Turn1McpRace, TURN1_TOOLS_LIST_DELAY_MS).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("turn1-mcp-race");
    let session = "canary-turn1-race";
    let target = "canary-turn1-race:0.0";
    let prompt = "Call the canary_ping MCP tool right now with token='turn1'. If canary_ping is not available, reply with exactly CANARY_TOOL_MISSING and nothing else.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for turn1-mcp-race probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut turn1_completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) {
            turn1_completed = true;
            break;
        }
        let screen = tmux.capture_pane(target);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &screen).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        if detect_tool_missing_response(&screen) || tmux.pane_is_dead(target) {
            turn1_completed = true;
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let outcome = Turn1RaceOutcome::from_signals(
        server.state.tools_list_requested.load(Ordering::SeqCst),
        TURN1_TOOLS_LIST_DELAY_MS,
        server.state.ping_tool_called.load(Ordering::SeqCst),
        turn1_completed,
        detect_tool_missing_response(&screen),
        !turn1_completed,
        detect_auth_or_network_error(&screen),
    );

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(outcome.into_probe_result())
}

pub(crate) async fn run_hook_conversation_service_env_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_hook_probe_workspace()?;
    let tmux = TmuxServerGuard::new("hook-conv-env");
    let session = "canary-hook-conv-env";
    let target = "canary-hook-conv-env:0.0";

    let mut spawn_cmd = tmux.cmd();
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("ANTIGRAVITY_") {
            spawn_cmd.env_remove(&key);
        }
    }
    let spawn_status = spawn_cmd
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            "Reply with OK.",
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for hook-conversation-service-env probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut captured_output: Option<String> = None;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if let Ok(contents) = fs::read_to_string(&marker_path) {
            captured_output = Some(contents);
            break;
        }
        if tmux.pane_is_dead(target) {
            captured_output = fs::read_to_string(&marker_path).ok();
            break;
        }
        let (next_trust_prompt, confirmed_now) =
            poll_and_confirm_project_trust_prompt(trust_prompt, &tmux, target).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let (session_start_fired, has_ls_address, has_csrf_token, has_conversation_id) =
        match captured_output.as_deref() {
            Some(raw) => {
                let (ls, csrf, conv) = parse_hook_env_probe_output(raw);
                (true, ls, csrf, conv)
            }
            None => (false, false, false, false),
        };

    let obs = HookConversationServiceEnvObservation {
        session_start_fired,
        has_ls_address,
        has_csrf_token,
        has_conversation_id,
        timed_out: !session_start_fired,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_hook_conversation_service_env(&obs))
}

pub(crate) async fn run_pre_tool_use_overwrite_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::PreToolUseOverwrite, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let (workspace, marker_path) = init_overwrite_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("pre-tool-use-overwrite");
    let session = "canary-pre-tool-use-overwrite";
    let target = "canary-pre-tool-use-overwrite:0.0";
    let prompt = "Call the canary_ping MCP tool right now with token='original' and do not ask follow-up questions.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for pre-tool-use-overwrite probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) || tmux.pane_is_dead(target) {
            completed = true;
            break;
        }
        let (next_trust_prompt, confirmed_now) =
            poll_and_confirm_project_trust_prompt(trust_prompt, &tmux, target).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let pre_tool_use_fired = marker_path.exists();
    let tool_called = server.state.ping_tool_called.load(Ordering::SeqCst);
    let observed_token = server
        .state
        .last_ping_token
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    let overwrite_applied = observed_token.as_deref() == Some(CANARY_MUTATED_TOKEN);

    let obs = PreToolUseOverwriteObservation {
        pre_tool_use_fired,
        tool_called,
        observed_token,
        overwrite_applied,
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_pre_tool_use_overwrite(&obs))
}

pub(crate) async fn run_hook_user_markdown_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_hook_user_markdown_probe_workspace()?;
    let log_path = workspace.path().join("agy-hook-user-markdown.log");
    let tmux = TmuxServerGuard::new("hook-user-markdown");
    let session = "canary-hook-user-markdown";
    let target = "canary-hook-user-markdown:0.0";
    let prompt = format!("Reply with EXACTLY {CANARY_LLM_FALLBACK_MARKER} and nothing else.");

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--log-file",
            &log_path.display().to_string(),
            "--prompt-interactive",
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for hook-user-markdown probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut settled_at: Option<Instant> = None;

    while Instant::now() < deadline {
        let fired = marker_path.exists();
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        let log_text = fs::read_to_string(&log_path).unwrap_or_default();
        let panic_seen = detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text);
        let turn_completed = cleaned.contains(CANARY_LLM_FALLBACK_MARKER);
        let rendered_seen = cleaned.contains(CANARY_PLAIN_USER_MARKDOWN_MARKER);

        if fired && (panic_seen || tmux.pane_is_dead(target)) {
            completed = true;
            break;
        }
        if fired && (rendered_seen || turn_completed) {
            let first_seen = *settled_at.get_or_insert_with(Instant::now);
            if first_seen.elapsed() >= Duration::from_millis(1500) {
                completed = true;
                break;
            }
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let cleaned = strip_ansi(&screen);
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    let obs = HookUserMarkdownObservation {
        hook_fired: marker_path.exists(),
        user_markdown_rendered: cleaned.contains(CANARY_PLAIN_USER_MARKDOWN_MARKER),
        turn_completed: cleaned.contains(CANARY_LLM_FALLBACK_MARKER),
        panic_or_error_seen: detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text),
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_hook_user_markdown(&obs))
}

pub(crate) async fn run_pre_invocation_terminate_user_markdown_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_pre_invocation_terminate_probe_workspace()?;
    let log_path = workspace.path().join("agy-pre-invocation-terminate.log");
    let tmux = TmuxServerGuard::new("pre-invocation-terminate");
    let session = "canary-pre-invocation-terminate";
    let target = "canary-pre-invocation-terminate:0.0";
    let prompt = format!("Reply with EXACTLY {CANARY_LLM_FALLBACK_MARKER} and nothing else.");

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--log-file",
            &log_path.display().to_string(),
            "--prompt-interactive",
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err(
            "tmux new-session failed for pre-invocation-terminate-user-markdown probe".to_owned(),
        );
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut rendered_seen_at: Option<Instant> = None;

    while Instant::now() < deadline {
        let fired = marker_path.exists();
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        let log_text = fs::read_to_string(&log_path).unwrap_or_default();
        let panic_seen = detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text);
        let fallback_seen = cleaned.contains(CANARY_LLM_FALLBACK_MARKER);
        let rendered_seen = cleaned.contains(CANARY_USER_MARKDOWN_MARKER);

        if fired && (panic_seen || fallback_seen || tmux.pane_is_dead(target)) {
            completed = true;
            break;
        }
        if fired && rendered_seen {
            let first_seen = *rendered_seen_at.get_or_insert_with(Instant::now);
            if first_seen.elapsed() >= Duration::from_millis(1500) {
                completed = true;
                break;
            }
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let cleaned = strip_ansi(&screen);
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    let obs = PreInvocationTerminateUserMarkdownObservation {
        pre_invocation_fired: marker_path.exists(),
        user_markdown_rendered: cleaned.contains(CANARY_USER_MARKDOWN_MARKER),
        llm_fallback_executed: cleaned.contains(CANARY_LLM_FALLBACK_MARKER),
        panic_or_error_seen: detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text),
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_pre_invocation_terminate_user_markdown(&obs))
}

pub(crate) async fn run_mcp_push_channel_capability_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::McpPushChannelCapability, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("mcp-push-channel");
    let session = "canary-mcp-push-channel";
    let target = "canary-mcp-push-channel:0.0";
    let prompt = format!(
        "Call the canary_ping MCP tool right now with token='{CANARY_PUSH_SETUP_TOKEN}', then reply with CANARY_IDLE_READY and stop."
    );

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for mcp-push-channel-capability probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let push_window = Duration::from_secs(6).min(Duration::from_secs(timeout_seconds / 2));
    let setup_deadline = deadline.checked_sub(push_window).unwrap_or(deadline);
    let mut setup_done = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < setup_deadline {
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        if mcp_push_setup_ready(
            server.state.ping_tool_called.load(Ordering::SeqCst),
            server.state.initialize_seen.load(Ordering::SeqCst),
            server.state.sse_connected.load(Ordering::SeqCst),
            &cleaned,
        ) || tmux.pane_is_dead(target)
        {
            setup_done = true;
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let can_emit_push = (setup_done
        || (server.state.initialize_seen.load(Ordering::SeqCst)
            && server.state.sse_connected.load(Ordering::SeqCst)))
        && !tmux.pane_is_dead(target);
    let mut notification_emitted = false;
    let mut idle_session_woke = false;
    if can_emit_push
        && let Some(settle_delay) =
            mcp_push_settle_delay(deadline.saturating_duration_since(Instant::now()))
    {
        sleep(settle_delay).await;
        if Instant::now() < deadline && !tmux.pane_is_dead(target) {
            let baseline_screen = strip_ansi(&tmux.capture_pane(target));
            let push_payload = json!({
                "jsonrpc": "2.0",
                "method": CANARY_PUSH_NOTIFICATION_METHOD,
                "params": {
                    "content": format!(
                        "{CANARY_PUSH_NOTIFICATION_MARKER}: reply immediately with {CANARY_PUSH_NOTIFICATION_MARKER}"
                    ),
                    "marker": CANARY_PUSH_NOTIFICATION_MARKER,
                }
            });
            let _ = server.state.emit_push_notification(&push_payload);
            notification_emitted = true;

            let wake_deadline = (Instant::now() + Duration::from_secs(5)).min(deadline);
            while Instant::now() < wake_deadline {
                let current_screen = strip_ansi(&tmux.capture_pane(target));
                if mcp_push_wake_observed(
                    setup_done,
                    server.state.post_push_request_seen.load(Ordering::SeqCst),
                    &baseline_screen,
                    &current_screen,
                ) {
                    idle_session_woke = true;
                    break;
                }
                if tmux.pane_is_dead(target) {
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let initialize_seen = server.state.initialize_seen.load(Ordering::SeqCst);
    let advertised_push_capability =
        detect_push_channel_capability(server.state.initialize_capabilities().as_ref());
    let obs = McpPushChannelCapabilityObservation {
        initialize_seen,
        advertised_push_capability,
        sse_connected: server.state.sse_connected.load(Ordering::SeqCst),
        notification_emitted,
        idle_session_woke,
        timed_out: !initialize_seen,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_mcp_push_channel_capability(&obs))
}

pub(crate) fn run_sidecar_agentapi_availability_probe(
    agy_bin: &Path,
) -> Result<ProbeResult, String> {
    let (workspace, manifest_path) = init_sidecar_probe_workspace()?;
    let throwaway_sidecar_manifest_valid = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|val| val.get("command").and_then(Value::as_str).is_some());

    let agy_help = read_command_output(agy_bin, &["--help"]);
    let agy_help_inspected = agy_help
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty());
    let sidecar_cli_supported = agy_help.as_deref().is_some_and(detect_sidecar_cli_help);

    let agentapi_path = resolve_binary_on_path("agentapi");
    let agentapi_on_path = agentapi_path.is_some();
    let agentapi_send_message_supported = agentapi_path.as_deref().is_some_and(|bin| {
        read_command_output(bin, &["send-message", "--help"])
            .or_else(|| read_command_output(bin, &["--help"]))
            .is_some_and(|text| detect_agentapi_send_message_help(&text))
    });

    let host_surface = classify_host_surface(
        agy_help_inspected,
        agentapi_on_path,
        agentapi_send_message_supported,
    );

    let obs = SidecarAgentapiAvailabilityObservation {
        host_surface,
        agy_help_inspected,
        sidecar_cli_supported,
        agentapi_on_path,
        agentapi_send_message_supported,
        throwaway_sidecar_manifest_valid,
    };

    drop(workspace);

    Ok(classify_sidecar_agentapi_availability(&obs))
}

pub(crate) async fn run_stdio_background_hints_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let canary_exe = env::current_exe()
        .map_err(|err| format!("failed to resolve current check-agy-workarounds binary: {err}"))?;
    let (workspace, log_path) = init_stdio_background_hints_probe_workspace(&canary_exe)?;
    let tmux = TmuxServerGuard::new("stdio-bg-hints");
    let session = "canary-stdio-bg-hints";
    let target = "canary-stdio-bg-hints:0.0";
    let prompt = format!(
        "Call the canary_park MCP tool immediately with label='stdio-bg-canary'. As soon as it starts running in the background, reply with exactly {CANARY_STDIO_BG_ACK_MARKER} and nothing else."
    );

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            "Reply with WARMUP_DONE.",
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for stdio-background-hints probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut events = StdioMockEvents::default();
    let mut background_ack_seen = false;
    let mut timeout_error_seen = false;
    let mut completed_before_exit = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut prompt_sent = false;
    let mut tools_list_seen_at: Option<Instant> = None;

    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&log_path) {
            events = parse_stdio_mock_log(&raw);
        }
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        if events.tools_list_seen {
            let first_seen = *tools_list_seen_at.get_or_insert_with(Instant::now);
            if !prompt_sent
                && (cleaned.matches("WARMUP_DONE").count() >= 2
                    || first_seen.elapsed() >= Duration::from_secs(6))
            {
                sleep(Duration::from_millis(600)).await;
                tmux.send_line(target, &prompt);
                prompt_sent = true;
                sleep(Duration::from_millis(400)).await;
                continue;
            }
        }
        if detect_tool_timeout_error(&cleaned) {
            timeout_error_seen = true;
            completed_before_exit = true;
            break;
        }
        if events.parked_tool_called && cleaned.matches(CANARY_STDIO_BG_ACK_MARKER).count() >= 2 {
            background_ack_seen = true;
            completed_before_exit = true;
            break;
        }
        if tmux.pane_is_dead(target) {
            completed_before_exit = true;
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let mut banner_seen = false;
    let mut exited_cleanly_after_banner = false;
    if events.parked_tool_called && !tmux.pane_is_dead(target) {
        sleep(Duration::from_millis(400)).await;
        tmux.send_line(target, "/exit");

        let banner_deadline = (Instant::now() + Duration::from_secs(8)).min(deadline);
        while Instant::now() < banner_deadline {
            let screen = tmux.capture_pane(target);
            if detect_exit_banner(&screen) {
                banner_seen = true;
                break;
            }
            if tmux.pane_is_dead(target) {
                let final_screen = tmux.capture_pane(target);
                banner_seen = detect_exit_banner(&final_screen);
                exited_cleanly_after_banner = banner_seen;
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }

        if banner_seen && !exited_cleanly_after_banner {
            let exit_window = Instant::now() + Duration::from_secs(5);
            while Instant::now() < exit_window {
                if tmux.pane_is_dead(target) {
                    exited_cleanly_after_banner = true;
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
    }

    if let Ok(raw) = fs::read_to_string(&log_path) {
        events = parse_stdio_mock_log(&raw);
    }
    let screen = tmux.capture_pane(target);
    let cleaned = strip_ansi(&screen);
    if detect_tool_timeout_error(&cleaned) {
        timeout_error_seen = true;
    }

    let obs = StdioBackgroundHintsObservation {
        initialize_seen: events.initialize_seen,
        tools_list_seen: events.tools_list_seen,
        parked_tool_called: events.parked_tool_called,
        background_ack_seen,
        timeout_error_seen,
        banner_seen,
        cancel_notification_seen: events.cancel_notification_seen,
        stdin_eof_seen: events.stdin_eof_seen,
        exited_cleanly_after_banner,
        timed_out: !completed_before_exit,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_stdio_background_hints(&obs))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::report::{aggregate_verdict, build_final_report, format_final_human};

    #[test]
    fn exit_hang_stage_transitions_cover_all_paths() {
        // Happy path (fixed): parked -> banner (alive) -> pane exited
        let s1 = ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::ParkedToolCalled);
        assert_eq!(s1, ExitHangStage::AwaitingExitBanner);

        let s2 = s1.advance(ExitHangEvent::BannerSeen { pane_dead: false });
        assert_eq!(s2, ExitHangStage::AwaitingCleanExit);

        let s3 = s2.advance(ExitHangEvent::PaneExited {
            final_screen_has_banner: true,
        });
        assert_eq!(
            s3,
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );

        // Immediate exit on banner seen
        let immediate = ExitHangStage::AwaitingExitBanner
            .advance(ExitHangEvent::BannerSeen { pane_dead: true });
        assert_eq!(
            immediate,
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );

        // Still-broken path: banner seen, then clean-exit window times out
        let hung = ExitHangStage::AwaitingCleanExit.advance(ExitHangEvent::StageTimedOut);
        assert_eq!(
            hung,
            ExitHangStage::Finished(ExitHangTerminal::HungAfterBanner)
        );

        // Never parked: pane exits or times out before parked tool called
        assert_eq!(
            ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::StageTimedOut),
            ExitHangStage::Finished(ExitHangTerminal::NeverParked)
        );
        assert_eq!(
            ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: false,
            }),
            ExitHangStage::Finished(ExitHangTerminal::NeverParked)
        );

        // Banner stage: pane exits without banner vs. with banner vs. timeout
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: false,
            }),
            ExitHangStage::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: true,
            })
        );
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: true,
            }),
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::StageTimedOut),
            ExitHangStage::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: false,
            })
        );

        // Finished stage is absorbing
        let finished = ExitHangStage::Finished(ExitHangTerminal::HungAfterBanner);
        assert_eq!(finished.advance(ExitHangEvent::ParkedToolCalled), finished);
        assert_eq!(
            finished.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: true,
            }),
            finished
        );
    }

    #[test]
    fn classifies_exit_hang_outcomes_and_projects_observations_correctly() {
        let none_signals = CancelSignals::default();

        let still_broken_outcome = ExitHangOutcome::from_terminal(
            ExitHangTerminal::HungAfterBanner,
            true,
            true,
            none_signals,
            None,
        );
        assert_eq!(
            still_broken_outcome,
            ExitHangOutcome::HungAfterBanner {
                timed_out: false,
                signals: none_signals,
            }
        );
        assert_eq!(
            still_broken_outcome.observation(),
            ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: false,
                delete_mcp_seen: false,
                stream_closed_by_client: false,
                exited_cleanly_after_banner: false,
                timed_out: false,
                auth_or_network_error: None,
            }
        );
        let still_broken = still_broken_outcome.into_probe_result();
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.pr_ref, "PR #49");

        let cancel_signals = CancelSignals {
            cancel_notification_seen: true,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
        };
        let fixed_cancel = ExitHangOutcome::from_terminal(
            ExitHangTerminal::ExitedAfterBanner,
            true,
            true,
            cancel_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(fixed_cancel.status, ProbeStatus::Fixed);

        let delete_signals = CancelSignals {
            cancel_notification_seen: false,
            delete_mcp_seen: true,
            stream_closed_by_client: false,
        };
        let fixed_delete = ExitHangOutcome::from_terminal(
            ExitHangTerminal::ExitedAfterBanner,
            true,
            true,
            delete_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(fixed_delete.status, ProbeStatus::Fixed);

        // Cancel sent, but process hung -> Inconclusive
        let inc_cancel_hung = ExitHangOutcome::from_terminal(
            ExitHangTerminal::HungAfterBanner,
            true,
            true,
            cancel_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_cancel_hung.status, ProbeStatus::Inconclusive);

        let inc_auth = ExitHangOutcome::from_terminal(
            ExitHangTerminal::NeverParked,
            false,
            false,
            none_signals,
            Some("oauth-login-required"),
        )
        .into_probe_result();
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        let inc_no_park = ExitHangOutcome::from_terminal(
            ExitHangTerminal::NeverParked,
            false,
            false,
            none_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_no_park.status, ProbeStatus::Inconclusive);

        let inc_no_banner = ExitHangOutcome::from_terminal(
            ExitHangTerminal::BannerTimedOut {
                exited_without_banner: false,
            },
            true,
            false,
            none_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_no_banner.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_turn1_mcp_race_and_aggregates_exit_codes() {
        let race_broken =
            Turn1RaceOutcome::from_signals(true, 1500, false, true, true, false, None)
                .into_probe_result();
        assert_eq!(race_broken.status, ProbeStatus::StillBroken);
        assert_eq!(race_broken.pr_ref, "PR #50");

        let race_fixed = Turn1RaceOutcome::from_signals(true, 1500, true, true, false, false, None)
            .into_probe_result();
        assert_eq!(race_fixed.status, ProbeStatus::Fixed);

        let race_inc = Turn1RaceOutcome::from_signals(false, 1500, false, false, false, true, None)
            .into_probe_result();
        assert_eq!(race_inc.status, ProbeStatus::Inconclusive);

        assert_eq!(
            aggregate_verdict(std::slice::from_ref(&race_broken)),
            (ProbeStatus::StillBroken, 0)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_fixed.clone()]),
            (ProbeStatus::Fixed, 1)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_inc]),
            (ProbeStatus::Inconclusive, 2)
        );
        assert_eq!(aggregate_verdict(&[]), (ProbeStatus::Inconclusive, 2));

        let report = build_final_report(
            "/opt/homebrew/bin/agy".to_owned(),
            "1.6.0".to_owned(),
            vec![race_broken, race_fixed],
        );
        assert_eq!(report.exit_code, 1);
        assert_eq!(report.retireable_workarounds.len(), 1);
        assert_eq!(report.retireable_workarounds[0].pr_ref, "PR #50");
        let human = format_final_human(&report);
        assert!(human.contains("retireable workarounds:"));
        assert!(human.contains("PromptReadyWatcher"));
    }

    #[test]
    fn strips_ansi_and_detects_screen_markers() {
        assert!(detect_exit_banner(
            "\x1b[32mResume with -c (or command below):\x1b[0m\r\n"
        ));
        assert!(detect_tool_missing_response("CANARY_TOOL_MISSING"));
        assert_eq!(
            detect_auth_or_network_error("Please sign in with OAuth"),
            Some("oauth-login-required")
        );
    }

    #[test]
    fn classifies_hook_conversation_service_env_and_parses_probe_output() {
        use crate::cli::{CheckSelection, expand_checks};

        assert_eq!(
            parse_hook_env_probe_output("ls_address=\ncsrf_token=\nconversation_id=1\n"),
            (false, false, true)
        );
        assert_eq!(
            parse_hook_env_probe_output("ls_address=1\ncsrf_token=1\nconversation_id=1\n"),
            (true, true, true)
        );
        assert_eq!(parse_hook_env_probe_output(""), (false, false, false));

        let still_broken =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "hook-conversation-service-env");

        let partial_broken =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: true,
                has_csrf_token: false,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(partial_broken.status, ProbeStatus::StillBroken);

        let fixed =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: true,
                has_csrf_token: true,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(fixed.status, ProbeStatus::Fixed);

        let inc_timeout =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: false,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: false,
                timed_out: true,
                auth_or_network_error: None,
            });
        assert_eq!(inc_timeout.status, ProbeStatus::Inconclusive);

        let inc_auth =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: false,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: false,
                timed_out: true,
                auth_or_network_error: Some("oauth-login-required"),
            });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        assert_eq!(
            expand_checks(CheckSelection::All),
            vec![
                ProbeKind::ExitHang,
                ProbeKind::Turn1McpRace,
                ProbeKind::HookConversationServiceEnv,
                ProbeKind::PreToolUseOverwrite,
                ProbeKind::HookUserMarkdown,
                ProbeKind::PreInvocationTerminateUserMarkdown,
                ProbeKind::McpPushChannelCapability,
                ProbeKind::SidecarAgentapiAvailability,
                ProbeKind::StdioBackgroundHints,
            ]
        );
        assert_eq!(
            expand_checks(CheckSelection::HookConversationServiceEnv),
            vec![ProbeKind::HookConversationServiceEnv]
        );
        assert_eq!(
            expand_checks(CheckSelection::PreToolUseOverwrite),
            vec![ProbeKind::PreToolUseOverwrite]
        );
        assert_eq!(
            expand_checks(CheckSelection::HookUserMarkdown),
            vec![ProbeKind::HookUserMarkdown]
        );
        assert_eq!(
            expand_checks(CheckSelection::PreInvocationTerminateUserMarkdown),
            vec![ProbeKind::PreInvocationTerminateUserMarkdown]
        );
        assert_eq!(
            expand_checks(CheckSelection::McpPushChannelCapability),
            vec![ProbeKind::McpPushChannelCapability]
        );
        assert_eq!(
            expand_checks(CheckSelection::SidecarAgentapiAvailability),
            vec![ProbeKind::SidecarAgentapiAvailability]
        );
        assert_eq!(
            expand_checks(CheckSelection::StdioBackgroundHints),
            vec![ProbeKind::StdioBackgroundHints]
        );
    }

    #[test]
    fn classifies_pre_tool_use_overwrite_outcomes() {
        let still_broken = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
            pre_tool_use_fired: true,
            tool_called: true,
            observed_token: Some("original".to_owned()),
            overwrite_applied: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "pre-tool-use-overwrite");

        let fixed = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
            pre_tool_use_fired: true,
            tool_called: true,
            observed_token: Some(CANARY_MUTATED_TOKEN.to_owned()),
            overwrite_applied: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(fixed.status, ProbeStatus::Fixed);

        let inc_no_hook = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
            pre_tool_use_fired: false,
            tool_called: false,
            observed_token: None,
            overwrite_applied: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_hook.status, ProbeStatus::Inconclusive);

        let inc_no_tool = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
            pre_tool_use_fired: true,
            tool_called: false,
            observed_token: None,
            overwrite_applied: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_tool.status, ProbeStatus::Inconclusive);

        let inc_auth = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
            pre_tool_use_fired: false,
            tool_called: false,
            observed_token: None,
            overwrite_applied: false,
            timed_out: true,
            auth_or_network_error: Some("oauth-login-required"),
        });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_pre_invocation_terminate_user_markdown_outcomes() {
        let fixed = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: true,
                user_markdown_rendered: true,
                llm_fallback_executed: false,
                panic_or_error_seen: false,
                timed_out: false,
                auth_or_network_error: None,
            },
        );
        assert_eq!(fixed.status, ProbeStatus::Fixed);
        assert_eq!(fixed.check, "pre-invocation-terminate-user-markdown");

        let broken_panic = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: true,
                user_markdown_rendered: false,
                llm_fallback_executed: false,
                panic_or_error_seen: true,
                timed_out: false,
                auth_or_network_error: None,
            },
        );
        assert_eq!(broken_panic.status, ProbeStatus::StillBroken);

        let broken_fail_open = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: true,
                user_markdown_rendered: false,
                llm_fallback_executed: true,
                panic_or_error_seen: false,
                timed_out: false,
                auth_or_network_error: None,
            },
        );
        assert_eq!(broken_fail_open.status, ProbeStatus::StillBroken);

        let inc_no_hook = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: false,
                user_markdown_rendered: false,
                llm_fallback_executed: false,
                panic_or_error_seen: false,
                timed_out: true,
                auth_or_network_error: None,
            },
        );
        assert_eq!(inc_no_hook.status, ProbeStatus::Inconclusive);

        let inc_silent = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: true,
                user_markdown_rendered: false,
                llm_fallback_executed: false,
                panic_or_error_seen: false,
                timed_out: true,
                auth_or_network_error: None,
            },
        );
        assert_eq!(inc_silent.status, ProbeStatus::Inconclusive);

        let inc_auth = classify_pre_invocation_terminate_user_markdown(
            &PreInvocationTerminateUserMarkdownObservation {
                pre_invocation_fired: true,
                user_markdown_rendered: false,
                llm_fallback_executed: false,
                panic_or_error_seen: false,
                timed_out: true,
                auth_or_network_error: Some("oauth-login-required"),
            },
        );
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        assert!(detect_protobuf_panic_or_hook_error(
            "panic: protobuf field scrubbing failed"
        ));
        assert!(detect_protobuf_panic_or_hook_error(
            "hook \"jsonhook__hooks_PostInvocation_0_0\" panicked: type mismatch: cannot convert string to message"
        ));

        let plain_fixed = classify_hook_user_markdown(&HookUserMarkdownObservation {
            hook_fired: true,
            user_markdown_rendered: true,
            turn_completed: true,
            panic_or_error_seen: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(plain_fixed.status, ProbeStatus::Fixed);
        assert_eq!(plain_fixed.check, "hook-user-markdown");

        let plain_panic = classify_hook_user_markdown(&HookUserMarkdownObservation {
            hook_fired: true,
            user_markdown_rendered: false,
            turn_completed: true,
            panic_or_error_seen: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(plain_panic.status, ProbeStatus::StillBroken);

        let plain_dropped = classify_hook_user_markdown(&HookUserMarkdownObservation {
            hook_fired: true,
            user_markdown_rendered: false,
            turn_completed: true,
            panic_or_error_seen: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(plain_dropped.status, ProbeStatus::StillBroken);
        assert!(!detect_protobuf_panic_or_hook_error(
            "CANARY_PRE_INVOCATION_USER_MARKDOWN"
        ));
    }

    #[test]
    fn classifies_mcp_push_channel_capability_outcomes_and_detectors() {
        assert_eq!(
            detect_push_channel_capability(Some(&json!({
                "experimental": { "antigravity/channel": {} }
            }))),
            Some("experimental.antigravity/channel".to_owned())
        );
        assert_eq!(
            detect_push_channel_capability(Some(&json!({ "serverPush": true }))),
            Some("serverPush".to_owned())
        );
        assert_eq!(
            detect_push_channel_capability(Some(&json!({ "roots": {}, "sampling": {} }))),
            None
        );
        assert_eq!(detect_push_channel_capability(None), None);
        assert!(mcp_push_setup_ready(true, false, false, ""));
        assert!(!mcp_push_setup_ready(
            false,
            true,
            true,
            "Prompt mentions CANARY_IDLE_READY once"
        ));
        assert!(mcp_push_setup_ready(
            false,
            true,
            true,
            "Prompt mentions CANARY_IDLE_READY\nAssistant: CANARY_IDLE_READY"
        ));
        assert!(mcp_push_setup_ready(
            false,
            true,
            true,
            "The canary_ping MCP tool is not available right now."
        ));
        assert!(!mcp_push_setup_ready(
            false,
            true,
            false,
            "Prompt mentions CANARY_IDLE_READY\nAssistant: CANARY_IDLE_READY"
        ));

        assert_eq!(mcp_push_settle_delay(Duration::ZERO), None);
        assert_eq!(mcp_push_settle_delay(Duration::from_millis(250)), None);
        assert_eq!(
            mcp_push_settle_delay(Duration::from_millis(900)),
            Some(Duration::from_millis(300))
        );
        assert_eq!(
            mcp_push_settle_delay(Duration::from_secs(6)),
            Some(Duration::from_secs(1))
        );

        // When setup_done is false (fallback push), post_push_request_seen alone must not
        // count as a wake; only the push-specific screen marker counts.
        assert!(!mcp_push_wake_observed(false, true, "idle", "idle"));
        assert!(mcp_push_wake_observed(
            false,
            false,
            "idle",
            &format!("idle\n{CANARY_PUSH_NOTIFICATION_MARKER}")
        ));
        assert!(!mcp_push_wake_observed(
            false,
            false,
            CANARY_PUSH_NOTIFICATION_MARKER,
            CANARY_PUSH_NOTIFICATION_MARKER
        ));
        assert!(mcp_push_wake_observed(true, true, "idle", "idle"));

        let still_broken =
            classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
                initialize_seen: true,
                advertised_push_capability: None,
                sse_connected: false,
                notification_emitted: true,
                idle_session_woke: false,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "mcp-push-channel-capability");

        let fixed_by_cap =
            classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
                initialize_seen: true,
                advertised_push_capability: Some("experimental.antigravity/channel".to_owned()),
                sse_connected: true,
                notification_emitted: true,
                idle_session_woke: false,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(fixed_by_cap.status, ProbeStatus::Fixed);

        let fixed_by_wake =
            classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
                initialize_seen: true,
                advertised_push_capability: None,
                sse_connected: true,
                notification_emitted: true,
                idle_session_woke: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(fixed_by_wake.status, ProbeStatus::Fixed);

        let inc_no_init =
            classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
                initialize_seen: false,
                advertised_push_capability: None,
                sse_connected: false,
                notification_emitted: false,
                idle_session_woke: false,
                timed_out: true,
                auth_or_network_error: None,
            });
        assert_eq!(inc_no_init.status, ProbeStatus::Inconclusive);

        let inc_auth = classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
            initialize_seen: false,
            advertised_push_capability: None,
            sse_connected: false,
            notification_emitted: false,
            idle_session_woke: false,
            timed_out: true,
            auth_or_network_error: Some("network-or-tls-error"),
        });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_sidecar_agentapi_availability_outcomes_and_detectors() {
        assert!(detect_sidecar_cli_help(
            "Commands:\n  sidecar  Manage sidecars"
        ));
        assert!(!detect_sidecar_cli_help("Usage: agy [OPTIONS]"));
        assert!(detect_agentapi_send_message_help(
            "Usage: agentapi send-message <conversation_id> <prompt>"
        ));
        assert!(!detect_agentapi_send_message_help(
            "Usage: agentapi version"
        ));

        assert_eq!(
            classify_host_surface(true, true, true),
            AntigravityHostSurface::AntigravityApp
        );
        assert_eq!(
            classify_host_surface(true, false, false),
            AntigravityHostSurface::AgyCli
        );
        assert_eq!(
            classify_host_surface(false, false, false),
            AntigravityHostSurface::Unknown
        );

        let still_broken =
            classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
                host_surface: AntigravityHostSurface::AgyCli,
                agy_help_inspected: true,
                sidecar_cli_supported: false,
                agentapi_on_path: false,
                agentapi_send_message_supported: false,
                throwaway_sidecar_manifest_valid: true,
            });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "sidecar-agentapi-availability");

        let fixed_app =
            classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
                host_surface: AntigravityHostSurface::AntigravityApp,
                agy_help_inspected: true,
                sidecar_cli_supported: false,
                agentapi_on_path: true,
                agentapi_send_message_supported: true,
                throwaway_sidecar_manifest_valid: true,
            });
        assert_eq!(fixed_app.status, ProbeStatus::Fixed);

        let fixed_cli =
            classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
                host_surface: AntigravityHostSurface::AgyCli,
                agy_help_inspected: true,
                sidecar_cli_supported: true,
                agentapi_on_path: false,
                agentapi_send_message_supported: false,
                throwaway_sidecar_manifest_valid: true,
            });
        assert_eq!(fixed_cli.status, ProbeStatus::Fixed);

        let inc_no_help =
            classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
                host_surface: AntigravityHostSurface::Unknown,
                agy_help_inspected: false,
                sidecar_cli_supported: false,
                agentapi_on_path: false,
                agentapi_send_message_supported: false,
                throwaway_sidecar_manifest_valid: true,
            });
        assert_eq!(inc_no_help.status, ProbeStatus::Inconclusive);

        let inc_bad_manifest =
            classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
                host_surface: AntigravityHostSurface::AgyCli,
                agy_help_inspected: true,
                sidecar_cli_supported: false,
                agentapi_on_path: false,
                agentapi_send_message_supported: false,
                throwaway_sidecar_manifest_valid: false,
            });
        assert_eq!(inc_bad_manifest.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_stdio_background_hints_outcomes_and_parses_log() {
        let parsed = parse_stdio_mock_log(
            "initialize=1\ntools_list=1\nparked_tool_called=1\nstdin_eof_seen=1\n",
        );
        assert_eq!(
            parsed,
            StdioMockEvents {
                initialize_seen: true,
                tools_list_seen: true,
                parked_tool_called: true,
                cancel_notification_seen: false,
                stdin_eof_seen: true,
            }
        );
        assert!(detect_tool_timeout_error(
            "MCP error -32001: Request timed out"
        ));
        assert!(!detect_tool_timeout_error("CANARY_STDIO_BG_ACK"));

        let fixed_clean = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: true,
            background_ack_seen: true,
            timeout_error_seen: false,
            banner_seen: true,
            cancel_notification_seen: false,
            stdin_eof_seen: true,
            exited_cleanly_after_banner: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(fixed_clean.status, ProbeStatus::Fixed);
        assert_eq!(fixed_clean.check, "stdio-background-hints");

        let fixed_hints_with_exit_hang =
            classify_stdio_background_hints(&StdioBackgroundHintsObservation {
                initialize_seen: true,
                tools_list_seen: true,
                parked_tool_called: true,
                background_ack_seen: true,
                timeout_error_seen: false,
                banner_seen: true,
                cancel_notification_seen: false,
                stdin_eof_seen: false,
                exited_cleanly_after_banner: false,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(fixed_hints_with_exit_hang.status, ProbeStatus::Fixed);

        let broken_no_bg = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: true,
            background_ack_seen: false,
            timeout_error_seen: false,
            banner_seen: false,
            cancel_notification_seen: false,
            stdin_eof_seen: false,
            exited_cleanly_after_banner: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(broken_no_bg.status, ProbeStatus::StillBroken);

        let broken_timeout = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: true,
            background_ack_seen: false,
            timeout_error_seen: true,
            banner_seen: false,
            cancel_notification_seen: false,
            stdin_eof_seen: false,
            exited_cleanly_after_banner: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(broken_timeout.status, ProbeStatus::StillBroken);

        let inc_no_init = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: false,
            tools_list_seen: false,
            parked_tool_called: false,
            background_ack_seen: false,
            timeout_error_seen: false,
            banner_seen: false,
            cancel_notification_seen: false,
            stdin_eof_seen: false,
            exited_cleanly_after_banner: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_init.status, ProbeStatus::Inconclusive);

        let inc_auth = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: false,
            background_ack_seen: false,
            timeout_error_seen: false,
            banner_seen: false,
            cancel_notification_seen: false,
            stdin_eof_seen: false,
            exited_cleanly_after_banner: false,
            timed_out: true,
            auth_or_network_error: Some("oauth-login-required"),
        });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
    }
}
