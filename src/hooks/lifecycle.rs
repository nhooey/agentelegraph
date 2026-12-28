//! Harness-parameterized lifecycle hook helpers shared across hook-capable harnesses
//! (Claude Code and future harnesses such as Grok).
//!
//! Centralizes environment loading ([`HookRuntimeEnv`]), loopback HTTP session
//! pre-registration ([`pre_register_hook_session`]), 6-tool `PreToolUse` title-parity
//! and argument patching ([`evaluate_standard_pre_tool_use`]), and `PostToolUse`
//! `session_secret` caching and card/reminder formatting ([`evaluate_standard_post_register`]),
//! backed directly by [`crate::hooks::state_store`] and [`crate::hooks::patch`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT};
use crate::config::load_shipped_defaults;
use crate::core::{DisplayFormat, Harness, RegisterMode, RenderTarget, format_tool_result_card};
use crate::hooks::patch::{
    McpToolKind, PreToolUsePatchContext, apply_tool_input_patch, compute_tool_input_patch,
};
use crate::hooks::state_store::{
    CredentialUpdate, SessionCredentialRecord, default_harness_state_dir, load_credential_in_dir,
    now_unix_ms, save_credential_in_dir,
};
use crate::hooks::{
    HookDecision, is_register_tool_name, is_wait_tool_name, normalize_injectable_conversation_id,
    resolve_broker_base_url_from_config, sanitize_safe_metadata,
    unwrap_tool_response_json_matching, validate_session_name_parity,
};
use crate::launch::{ENV_LAUNCH_MODE, ENV_LAUNCH_NAME, collect_mux_pane_metadata_from_env};
use crate::protocol::http::{RegisterParams, RegisterResponse};
use crate::util::xdg::{non_empty_trimmed, read_non_empty_env};

/// Environment inputs shared by lifecycle hook handlers across harnesses
/// (injectable for hermetic tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookRuntimeEnv {
    pub launch_mode: Option<String>,
    pub launch_name: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub broker_base_url: Option<String>,
    pub mux_metadata: BTreeMap<String, String>,
}

impl HookRuntimeEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_*`, safe multiplexer pane metadata, harness XDG state
    /// directory (via [`crate::core::HarnessAdapter::state_subdir`]), and resolved broker
    /// base URL from the process environment and configuration.
    #[must_use]
    pub fn from_env(harness: Harness) -> Self {
        Self {
            launch_mode: read_non_empty_env(ENV_LAUNCH_MODE),
            launch_name: read_non_empty_env(ENV_LAUNCH_NAME),
            state_dir: default_harness_state_dir(harness),
            broker_base_url: resolve_broker_base_url_from_config(),
            mux_metadata: collect_mux_pane_metadata_from_env(),
        }
    }

    /// Parses `launch_mode` into a canonical [`RegisterMode`].
    #[must_use]
    pub fn parsed_launch_mode(&self) -> Option<RegisterMode> {
        RegisterMode::parse(self.launch_mode.as_deref()?).ok()
    }

    /// Returns the canonical wire label of `launch_mode` when valid.
    #[must_use]
    pub fn normalized_launch_mode(&self) -> Option<&'static str> {
        self.parsed_launch_mode().map(RegisterMode::as_str)
    }

    /// Returns the trimmed non-empty `launch_name`, if present.
    #[must_use]
    pub fn normalized_launch_name(&self) -> Option<&str> {
        non_empty_trimmed(self.launch_name.as_deref())
    }

    /// Loads a cached [`SessionCredentialRecord`] from `self.state_dir` keyed by
    /// `native_session_id` when both are present and non-empty.
    #[must_use]
    pub fn load_credential(
        &self,
        native_session_id: Option<&str>,
    ) -> Option<SessionCredentialRecord> {
        let state_dir = self.state_dir.as_deref()?;
        let native_id = non_empty_trimmed(native_session_id)?;
        load_credential_in_dir(state_dir, native_id)
    }
}

/// Inputs for loopback HTTP session pre-registration from a lifecycle hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreRegisterHookRequest<'a> {
    /// Native harness conversation/session ID (used as credential cache key and `conversation_id`).
    pub native_session_id: Option<&'a str>,
    /// Optional local transcript path recorded in `metadata.transcript_path`.
    pub transcript_path: Option<&'a str>,
    /// Resolved broker `session_id` to register.
    pub session_id: &'a str,
    /// Resolved workspace path for the session.
    pub workspace: &'a str,
    /// Optional explicit registration mode.
    pub mode: Option<RegisterMode>,
}

/// Attempts loopback HTTP `POST /sessions/register` for `harness` and persists returned
/// `0o600` credentials under `env.state_dir` via [`save_credential_in_dir`] when
/// `request.native_session_id` is known.
pub async fn pre_register_hook_session(
    harness: Harness,
    env: &HookRuntimeEnv,
    request: PreRegisterHookRequest<'_>,
) -> Option<RegisterResponse> {
    let base_url = non_empty_trimmed(env.broker_base_url.as_deref())?;
    let session_id = non_empty_trimmed(Some(request.session_id))?;
    let workspace = non_empty_trimmed(Some(request.workspace))?;
    let clean_native_id = non_empty_trimmed(request.native_session_id);

    let cached_secret = env
        .load_credential(clean_native_id)
        .filter(|cached| non_empty_trimmed(cached.session_id.as_deref()) == Some(session_id))
        .and_then(|cached| {
            non_empty_trimmed(cached.session_secret.as_deref()).map(ToOwned::to_owned)
        });

    let raw_metadata: BTreeMap<String, String> = env
        .mux_metadata
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .chain(
            non_empty_trimmed(request.transcript_path)
                .map(|clean_path| ("transcript_path".to_owned(), clean_path.to_owned())),
        )
        .collect();
    let metadata = sanitize_safe_metadata(&raw_metadata);

    let adapter = harness.adapter();
    let client = BrokerClient::from_base_url(base_url, DEFAULT_REGISTER_TIMEOUT).ok()?;
    let params = RegisterParams {
        session_id: Some(session_id.to_owned()),
        vendor: adapter.canonical_vendor_label().to_owned(),
        workspace: workspace.to_owned(),
        description: None,
        conversation_id: normalize_injectable_conversation_id(request.native_session_id),
        metadata,
        supports_claude_channel: None,
        session_secret: cached_secret,
        mode: request.mode,
        include_recent_messages: None,
    };

    let resp = client.register_session(&params).await.ok()?;
    if !resp.is_success() {
        return None;
    }
    let reg = resp.body.ok()?.data;

    if let (Some(state_dir), Some(native_id)) = (env.state_dir.as_deref(), clean_native_id) {
        let update = CredentialUpdate {
            session_id: Some(reg.session.session_id.as_str()),
            session_secret: Some(reg.session_secret.as_str()),
            vendor: Some(adapter.canonical_vendor_label()),
            mode: Some(reg.mode.as_str()),
            workspace: Some(workspace),
        };
        let _ = save_credential_in_dir(state_dir, harness, native_id, update, now_unix_ms());
    }

    Some(reg)
}

/// Normalized `PreToolUse` inputs shared across hook-capable harnesses.
#[derive(Debug, Clone, Copy)]
pub struct StandardPreToolUseInput<'a> {
    /// Native harness conversation/session ID (used for credential lookup and `conversation_id`).
    pub native_session_id: Option<&'a str>,
    /// Hook `tool_name` (bare or broker-namespaced MCP tool name).
    pub tool_name: &'a str,
    /// Raw JSON `tool_input` value from the hook payload.
    pub tool_input: &'a Value,
    /// Optional workspace path (`cwd`) from the hook payload.
    pub workspace: Option<&'a str>,
    /// Optional local transcript path recorded in `register.metadata.transcript_path`.
    pub transcript_path: Option<&'a str>,
}

/// Evaluates a standard `PreToolUse` hook payload for `harness` across all six compact
/// `agentelegraph` MCP tools (`register`, `wait`, `send`, `revoke`, `ack`, `query`).
///
/// Enforces native-title parity on `register` and auto-registering `wait`, looks up cached
/// credentials from `env.state_dir`, and applies [`compute_tool_input_patch`] without
/// leaking `session_secret` across sessions.
///
/// `resolve_native_title` is invoked lazily only when needed (skipped for unrelated tools
/// and skipped for non-register/wait tools when a cached `session_id` is already present).
/// Returning `Err(reason)` denies `register`/`wait` with that exact reason.
#[must_use]
pub fn evaluate_standard_pre_tool_use(
    harness: Harness,
    env: &HookRuntimeEnv,
    input: StandardPreToolUseInput<'_>,
    resolve_native_title: impl FnOnce() -> Result<Option<String>, String>,
) -> HookDecision {
    let Some(tool) = McpToolKind::from_tool_name(input.tool_name) else {
        return HookDecision::Allow;
    };

    let base_input = input
        .tool_input
        .as_object()
        .cloned()
        .unwrap_or_else(Map::new);
    let cached_record = env.load_credential(input.native_session_id);
    let adapter = harness.adapter();

    match tool {
        McpToolKind::Send | McpToolKind::Revoke | McpToolKind::Ack | McpToolKind::Query => {
            let effective_sid = cached_record
                .as_ref()
                .and_then(|cached| non_empty_trimmed(cached.session_id.as_deref()))
                .map(ToOwned::to_owned)
                .or_else(|| {
                    resolve_native_title()
                        .ok()
                        .flatten()
                        .and_then(|title| non_empty_trimmed(Some(&title)).map(ToOwned::to_owned))
                })
                .or_else(|| env.normalized_launch_name().map(ToOwned::to_owned));
            let cached_secret = cached_record
                .as_ref()
                .filter(|cached| {
                    effective_sid.is_some()
                        && non_empty_trimmed(cached.session_id.as_deref())
                            == effective_sid.as_deref()
                })
                .and_then(|cached| non_empty_trimmed(cached.session_secret.as_deref()));
            let patch_ctx = PreToolUsePatchContext {
                session_id: effective_sid.as_deref(),
                session_secret: cached_secret,
                ..PreToolUsePatchContext::default()
            };
            apply_patch_decision(tool, &base_input, &patch_ctx)
        }
        McpToolKind::Register | McpToolKind::Wait => {
            let is_register = tool == McpToolKind::Register;
            let requested = input
                .tool_input
                .get("session_id")
                .and_then(Value::as_str)
                .and_then(|raw| non_empty_trimmed(Some(raw)));

            let native_title = match resolve_native_title() {
                Ok(title) => title,
                Err(reason) => return HookDecision::Deny { reason },
            };

            let effective_title = if let Some(title) = non_empty_trimmed(native_title.as_deref()) {
                if let Some(req) = requested
                    && req != title
                {
                    return validate_session_name_parity(
                        Some(req),
                        Some(title),
                        adapter.rename_hint(),
                    );
                }
                title.to_owned()
            } else if is_register || has_registration_metadata(&base_input) {
                return validate_session_name_parity(requested, None, adapter.rename_hint());
            } else {
                let Some(cached_sid) = cached_record
                    .as_ref()
                    .and_then(|cached| non_empty_trimmed(cached.session_id.as_deref()))
                else {
                    return HookDecision::Allow;
                };
                if let Some(req) = requested
                    && req != cached_sid
                {
                    return HookDecision::Allow;
                }
                cached_sid.to_owned()
            };

            let matching_cached = cached_record.as_ref().filter(|cached| {
                non_empty_trimmed(cached.session_id.as_deref()) == Some(effective_title.as_str())
            });
            let cached_secret = matching_cached
                .and_then(|cached| non_empty_trimmed(cached.session_secret.as_deref()));
            let launch_mode = non_empty_trimmed(env.launch_mode.as_deref())
                .or_else(|| matching_cached.and_then(|cached| cached.mode.as_deref()));

            let patch_ctx = PreToolUsePatchContext {
                session_id: Some(effective_title.as_str()),
                session_secret: cached_secret,
                vendor: Some(adapter.canonical_vendor_label()),
                workspace: input.workspace,
                mode: launch_mode,
                conversation_id: input.native_session_id,
                transcript_path: input.transcript_path,
                metadata: if is_register {
                    env.mux_metadata.clone()
                } else {
                    BTreeMap::new()
                },
            };
            apply_patch_decision(tool, &base_input, &patch_ctx)
        }
    }
}

/// Normalized `PostToolUse` inputs for `register` or auto-registering `wait`.
#[derive(Debug, Clone, Copy)]
pub struct StandardPostRegisterInput<'a> {
    /// Native harness conversation/session ID used as the credential cache filename key.
    pub native_session_id: Option<&'a str>,
    /// Hook `tool_name` (empty string treated as matching `register`/`wait`).
    pub tool_name: &'a str,
    /// Raw JSON `tool_input` value from the hook payload.
    pub tool_input: &'a Value,
    /// Raw JSON `tool_response` value from the hook payload.
    pub tool_response: &'a Value,
    /// Optional workspace path persisted alongside the cached credential when present.
    pub workspace: Option<&'a str>,
}

/// Result of evaluating a standard `PostToolUse` payload for `register` or `wait`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandardPostRegisterOutcome {
    /// Confirmed or resolved broker `session_id`.
    pub registered_session_id: String,
    /// Optional programmatic registration confirmation card and/or unread reminder text
    /// (joined with `\n`), ready to be wrapped into a harness-specific hook envelope.
    pub system_message: Option<String>,
}

impl StandardPostRegisterOutcome {
    /// Wraps `system_message` into the standard `{"systemMessage": "..."}` JSON envelope.
    #[must_use]
    pub fn into_system_message_json(self) -> Option<Value> {
        self.system_message
            .map(|msg| json!({ "systemMessage": msg }))
    }
}

/// Evaluates a standard `PostToolUse` payload for `register` or auto-registering `wait`.
///
/// Unwraps `session_secret`, resolves `registered_session_id` (invoking `resolve_fallback_title`
/// only if neither the response envelope nor `tool_input` identifies the session), persists
/// `0o600` credentials under `env.state_dir` via [`save_credential_in_dir`], and formats
/// optional programmatic confirmation cards (`echo_rendered: false`) and unread reminders
/// (`unread_count > 0`).
#[must_use]
pub fn evaluate_standard_post_register(
    harness: Harness,
    env: &HookRuntimeEnv,
    input: StandardPostRegisterInput<'_>,
    fmt: Option<&DisplayFormat>,
    resolve_fallback_title: impl FnOnce() -> Option<String>,
) -> Option<StandardPostRegisterOutcome> {
    if !input.tool_name.is_empty()
        && !is_register_tool_name(input.tool_name)
        && !is_wait_tool_name(input.tool_name)
    {
        return None;
    }

    let envelope = unwrap_tool_response_json_matching(input.tool_response, |map| {
        map.get("session_secret")
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .is_some()
    })?;

    let session_secret = envelope
        .get("session_secret")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))?;

    let existing_cached = env.load_credential(input.native_session_id);

    let registered_id = resolve_registered_session_id(
        &envelope,
        input.tool_input,
        env,
        existing_cached.as_ref(),
        resolve_fallback_title,
    )?;

    let mode = [
        envelope.get("mode").and_then(Value::as_str),
        input.tool_input.get("mode").and_then(Value::as_str),
        env.launch_mode.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(|raw| RegisterMode::parse(raw).ok())
    .map(|m| m.as_str().to_owned())
    .or_else(|| existing_cached.and_then(|cached| cached.mode));

    let workspace = non_empty_trimmed(input.workspace)
        .or_else(|| {
            envelope
                .get("session")
                .and_then(|s| s.get("workspace"))
                .and_then(Value::as_str)
                .and_then(|s| non_empty_trimmed(Some(s)))
        })
        .or_else(|| {
            input
                .tool_input
                .get("workspace")
                .and_then(Value::as_str)
                .and_then(|s| non_empty_trimmed(Some(s)))
        });

    if let (Some(state_dir), Some(native_id)) = (
        env.state_dir.as_deref(),
        non_empty_trimmed(input.native_session_id),
    ) {
        let update = CredentialUpdate {
            session_id: Some(registered_id.as_str()),
            session_secret: Some(session_secret),
            vendor: Some(harness.adapter().canonical_vendor_label()),
            mode: mode.as_deref(),
            workspace,
        };
        let _ = save_credential_in_dir(state_dir, harness, native_id, update, now_unix_ms());
    }

    let is_register = is_register_tool_name(input.tool_name) || envelope.get("session").is_some();
    let echo_rendered = envelope.get("echo_rendered").and_then(Value::as_bool);
    let card = (is_register && echo_rendered == Some(false))
        .then(|| {
            let owned_default;
            let effective_fmt = match fmt {
                Some(style) => Some(style),
                None => {
                    owned_default = load_shipped_defaults().ok().map(|e| e.config.display);
                    owned_default.as_ref()
                }
            };
            effective_fmt.and_then(|style| {
                format_tool_result_card("register", &envelope, style, RenderTarget::Plain, 0)
            })
        })
        .flatten();

    let unread_reminder = envelope
        .get("unread_count")
        .and_then(Value::as_u64)
        .filter(|&count| count > 0)
        .map(|count| {
            let noun = if count == 1 { "message" } else { "messages" };
            format!(
                "agentelegraph: {count} unread {noun} waiting for \"{registered_id}\" — call `wait(timeout_seconds: 0)` to drain."
            )
        });

    let parts: Vec<String> = card.into_iter().chain(unread_reminder).collect();
    let system_message = (!parts.is_empty()).then(|| parts.join("\n"));

    Some(StandardPostRegisterOutcome {
        registered_session_id: registered_id,
        system_message,
    })
}

fn apply_patch_decision(
    tool: McpToolKind,
    base_input: &Map<String, Value>,
    patch_ctx: &PreToolUsePatchContext<'_>,
) -> HookDecision {
    let patch = compute_tool_input_patch(tool, base_input, patch_ctx);
    match apply_tool_input_patch(base_input, patch) {
        Some(updated) => HookDecision::AllowWithUpdatedInput(Value::Object(updated)),
        None => HookDecision::Allow,
    }
}

fn has_registration_metadata(map: &Map<String, Value>) -> bool {
    ["vendor", "workspace"].into_iter().any(|key| {
        map.get(key)
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .is_some()
    })
}

fn resolve_registered_session_id(
    envelope: &Value,
    tool_input: &Value,
    env: &HookRuntimeEnv,
    existing_cached: Option<&SessionCredentialRecord>,
    resolve_fallback_title: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let from_envelope = envelope
        .get("session")
        .and_then(|s| s.get("session_id"))
        .or_else(|| envelope.get("session_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)));
    if let Some(id) = from_envelope {
        return Some(id.to_owned());
    }

    if let Some(id) = tool_input
        .get("session_id")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
    {
        return Some(id.to_owned());
    }

    if let Some(id) = envelope
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|msgs| msgs.first())
        .and_then(|msg| msg.get("to_session"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
    {
        return Some(id.to_owned());
    }

    if let Some(title) = resolve_fallback_title()
        .and_then(|raw| non_empty_trimmed(Some(&raw)).map(ToOwned::to_owned))
    {
        return Some(title);
    }

    existing_cached
        .and_then(|cached| non_empty_trimmed(cached.session_id.as_deref()))
        .or_else(|| env.normalized_launch_name())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::cell::Cell;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn runtime_env_normalizes_launch_fields_and_derives_harness_state_subdir() {
        let env = HookRuntimeEnv {
            launch_mode: Some(" on-demand ".to_owned()),
            launch_name: Some("  worker-1  ".to_owned()),
            ..HookRuntimeEnv::default()
        };
        assert_eq!(env.parsed_launch_mode(), Some(RegisterMode::OnDemand));
        assert_eq!(env.normalized_launch_mode(), Some("on-demand"));
        assert_eq!(env.normalized_launch_name(), Some("worker-1"));

        let blank_env = HookRuntimeEnv {
            launch_mode: Some("not-a-mode".to_owned()),
            launch_name: Some("   ".to_owned()),
            ..HookRuntimeEnv::default()
        };
        assert_eq!(blank_env.parsed_launch_mode(), None);
        assert_eq!(blank_env.normalized_launch_mode(), None);
        assert_eq!(blank_env.normalized_launch_name(), None);

        for harness in Harness::ALL {
            let from_env = HookRuntimeEnv::from_env(harness);
            if let Some(state_dir) = from_env.state_dir {
                assert_eq!(
                    state_dir.file_name().and_then(|s| s.to_str()),
                    Some(harness.adapter().state_subdir()),
                    "unexpected state_subdir for {harness:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn pre_register_hook_session_persists_0600_credentials_sanitizes_metadata_and_degrades_offline()
     {
        use tokio::net::TcpListener;

        use crate::broker::BrokerService;
        use crate::config::{FlagOverrides, load_config};
        use crate::server::build_router;
        use crate::storage::InMemoryStore;

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let state_dir = tempdir().unwrap();
        let env = HookRuntimeEnv {
            launch_mode: Some("on-demand".to_owned()),
            launch_name: Some("codex-hook".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{addr}")),
            mux_metadata: BTreeMap::from([
                ("tmux_pane".to_owned(), "%7".to_owned()),
                ("session_secret".to_owned(), "must-not-leak".to_owned()),
            ]),
        };

        let first = pre_register_hook_session(
            Harness::Codex,
            &env,
            PreRegisterHookRequest {
                native_session_id: Some("native-codex-1"),
                transcript_path: Some("/tmp/codex.jsonl"),
                session_id: "codex-hook",
                workspace: "/work/repo",
                mode: Some(RegisterMode::OnDemand),
            },
        )
        .await
        .unwrap();
        assert_eq!(first.session.session_id.as_str(), "codex-hook");
        assert_eq!(first.mode, RegisterMode::OnDemand);

        let saved = load_credential_in_dir(state_dir.path(), "native-codex-1").unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("codex-hook"));
        assert_eq!(
            saved.session_secret.as_deref(),
            Some(first.session_secret.as_str())
        );
        assert_eq!(saved.vendor.as_deref(), Some("codex"));
        assert_eq!(saved.mode.as_deref(), Some("on-demand"));
        assert_eq!(saved.workspace.as_deref(), Some("/work/repo"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(state_dir.path().join("native-codex-1.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }

        // Verify metadata was sanitized and conversation_id propagated to broker.
        let crate::core::QueryResponse::Sessions(sessions) = broker
            .query(crate::core::Query::default(), None)
            .await
            .unwrap()
            .data
        else {
            panic!("expected sessions response");
        };
        let peer = sessions
            .iter()
            .find(|s| s.session_id.as_str() == "codex-hook")
            .unwrap();
        assert_eq!(peer.conversation_id.as_deref(), Some("native-codex-1"));
        assert_eq!(
            peer.metadata.get("tmux_pane").map(String::as_str),
            Some("%7")
        );
        assert_eq!(
            peer.metadata.get("transcript_path").map(String::as_str),
            Some("/tmp/codex.jsonl")
        );
        assert!(!peer.metadata.contains_key("session_secret"));

        // Second call reuses the cached secret idempotently.
        let second = pre_register_hook_session(
            Harness::Codex,
            &env,
            PreRegisterHookRequest {
                native_session_id: Some("native-codex-1"),
                transcript_path: Some("/tmp/codex.jsonl"),
                session_id: "codex-hook",
                workspace: "/work/repo",
                mode: Some(RegisterMode::Listen),
            },
        )
        .await
        .unwrap();
        assert_eq!(second.mode, RegisterMode::Listen);
        assert_eq!(second.session_secret, first.session_secret);

        server.abort();

        // Offline broker returns None cleanly without panicking.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let offline_env = HookRuntimeEnv {
            broker_base_url: Some(format!("http://{closed_addr}")),
            ..env
        };
        assert!(
            pre_register_hook_session(
                Harness::Codex,
                &offline_env,
                PreRegisterHookRequest {
                    native_session_id: Some("native-codex-1"),
                    transcript_path: None,
                    session_id: "codex-hook",
                    workspace: "/work/repo",
                    mode: None,
                },
            )
            .await
            .is_none()
        );
    }

    #[test]
    fn evaluate_standard_pre_tool_use_enforces_parity_patches_all_six_tools_and_stays_lazy() {
        let state_dir = tempdir().unwrap();
        save_credential_in_dir(
            state_dir.path(),
            Harness::OpenCode,
            "oc-native-1",
            CredentialUpdate {
                session_id: Some("oc-peer"),
                session_secret: Some("sec-oc-1"),
                mode: Some("listen"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();
        let env = HookRuntimeEnv {
            launch_mode: None,
            launch_name: Some("fallback-name".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: None,
            mux_metadata: BTreeMap::from([("tmux_pane".to_owned(), "%3".to_owned())]),
        };

        // 1. Unrelated tool skips native title lookup completely.
        let resolver_called = Cell::new(false);
        let unrelated = evaluate_standard_pre_tool_use(
            Harness::OpenCode,
            &env,
            StandardPreToolUseInput {
                native_session_id: Some("oc-native-1"),
                tool_name: "mcp__other__register",
                tool_input: &json!({}),
                workspace: Some("/repo"),
                transcript_path: None,
            },
            || {
                resolver_called.set(true);
                Ok(Some("oc-peer".to_owned()))
            },
        );
        assert_eq!(unrelated, HookDecision::Allow);
        assert!(!resolver_called.get());

        // 2. Register populates harness-specific vendor, cached mode, secret, conversation_id, and metadata.
        let reg = evaluate_standard_pre_tool_use(
            Harness::OpenCode,
            &env,
            StandardPreToolUseInput {
                native_session_id: Some("oc-native-1"),
                tool_name: "mcp__agentelegraph__register",
                tool_input: &json!({}),
                workspace: Some("/repo"),
                transcript_path: Some("/tmp/oc.jsonl"),
            },
            || Ok(Some("oc-peer".to_owned())),
        );
        assert_eq!(
            reg,
            HookDecision::AllowWithUpdatedInput(json!({
                "session_id": "oc-peer",
                "session_secret": "sec-oc-1",
                "vendor": "opencode",
                "workspace": "/repo",
                "mode": "listen",
                "conversation_id": "oc-native-1",
                "metadata": {
                    "tmux_pane": "%3",
                    "transcript_path": "/tmp/oc.jsonl",
                }
            }))
        );

        // 3. Resolver error denies register/wait with the exact error string.
        let read_err = evaluate_standard_pre_tool_use(
            Harness::OpenCode,
            &env,
            StandardPreToolUseInput {
                native_session_id: Some("oc-native-1"),
                tool_name: "mcp__agentelegraph__register",
                tool_input: &json!({}),
                workspace: Some("/repo"),
                transcript_path: None,
            },
            || Err("summary.json unreadable".to_owned()),
        );
        assert_eq!(
            read_err,
            HookDecision::Deny {
                reason: "summary.json unreadable".to_owned()
            }
        );

        // 4. Native title mismatch uses the parameterized harness's rename_hint.
        let mismatch = evaluate_standard_pre_tool_use(
            Harness::OpenCode,
            &env,
            StandardPreToolUseInput {
                native_session_id: Some("oc-native-1"),
                tool_name: "mcp__agentelegraph__register",
                tool_input: &json!({ "session_id": "wrong" }),
                workspace: Some("/repo"),
                transcript_path: None,
            },
            || Ok(Some("oc-peer".to_owned())),
        );
        match mismatch {
            HookDecision::Deny { reason } => {
                assert!(
                    reason.contains(Harness::OpenCode.adapter().rename_hint()),
                    "got: {reason}"
                );
            }
            HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                panic!("expected deny on title mismatch")
            }
        }

        // 5. send/revoke/ack/query patch cached identity+secret without calling title resolver,
        //    and withhold secret when targeting a different session.
        for (tool_name, input, expected_id_field) in [
            (
                "mcp__agentelegraph__send",
                json!({ "to_session": "bob", "body": "hi" }),
                "from_session",
            ),
            (
                "mcp__agentelegraph__revoke",
                json!({ "message_id": 1 }),
                "from_session",
            ),
            (
                "mcp__agentelegraph__ack",
                json!({ "message_id": 1, "status": "accepted" }),
                "session_id",
            ),
            (
                "mcp__agentelegraph__query",
                json!({ "view": "messages" }),
                "caller_session",
            ),
        ] {
            let called = Cell::new(false);
            let decision = evaluate_standard_pre_tool_use(
                Harness::OpenCode,
                &env,
                StandardPreToolUseInput {
                    native_session_id: Some("oc-native-1"),
                    tool_name,
                    tool_input: &input,
                    workspace: None,
                    transcript_path: None,
                },
                || {
                    called.set(true);
                    Ok(None)
                },
            );
            assert!(!called.get());
            match decision {
                HookDecision::AllowWithUpdatedInput(updated) => {
                    assert_eq!(updated[expected_id_field], "oc-peer");
                    assert_eq!(updated["session_secret"], "sec-oc-1");
                }
                HookDecision::Allow | HookDecision::Deny { .. } => {
                    panic!("expected patch for {tool_name}")
                }
            }

            let mut spoofed = input.as_object().unwrap().clone();
            spoofed.insert(
                expected_id_field.to_owned(),
                Value::String("other-peer".to_owned()),
            );
            let spoof_decision = evaluate_standard_pre_tool_use(
                Harness::OpenCode,
                &env,
                StandardPreToolUseInput {
                    native_session_id: Some("oc-native-1"),
                    tool_name,
                    tool_input: &Value::Object(spoofed),
                    workspace: None,
                    transcript_path: None,
                },
                || Ok(None),
            );
            assert_eq!(spoof_decision, HookDecision::Allow);
        }
    }

    #[test]
    fn evaluate_standard_post_register_caches_secret_resolves_fallback_and_formats_output() {
        let state_dir = tempdir().unwrap();
        let env = HookRuntimeEnv {
            launch_mode: Some("on-demand".to_owned()),
            launch_name: Some("env-fallback".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            ..HookRuntimeEnv::default()
        };

        // 1. Register response with echo_rendered: false and unread_count: 1 persists 0o600
        //    credential and renders both confirmation card and singular unread reminder.
        let reg_response = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "session": { "session_id": "worker-1", "workspace": "/repo/app" },
                    "session_secret": "sec-post-1",
                    "mode": "listen",
                    "echo_rendered": false,
                    "unread_count": 1
                }).to_string()
            }]
        });
        let outcome = evaluate_standard_post_register(
            Harness::Codex,
            &env,
            StandardPostRegisterInput {
                native_session_id: Some("native-post-1"),
                tool_name: "mcp__agentelegraph__register",
                tool_input: &json!({}),
                tool_response: &reg_response,
                workspace: None,
            },
            None,
            || panic!("fallback title resolver must not run when envelope names session_id"),
        )
        .unwrap();
        assert_eq!(outcome.registered_session_id, "worker-1");
        let msg = outcome.system_message.as_deref().unwrap();
        assert!(msg.contains("worker-1"), "got: {msg}");
        assert!(msg.contains("1 unread message waiting"), "got: {msg}");

        let saved = load_credential_in_dir(state_dir.path(), "native-post-1").unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("worker-1"));
        assert_eq!(saved.session_secret.as_deref(), Some("sec-post-1"));
        assert_eq!(saved.vendor.as_deref(), Some("codex"));
        assert_eq!(saved.mode.as_deref(), Some("listen"));
        assert_eq!(saved.workspace.as_deref(), Some("/repo/app"));

        // 2. Auto-registering wait without session_id in envelope/input/messages falls back
        //    to resolve_fallback_title, then env.launch_name.
        let wait_response = json!({
            "messages": [],
            "timed_out": true,
            "session_secret": "sec-post-2"
        });
        let from_fallback = evaluate_standard_post_register(
            Harness::Codex,
            &env,
            StandardPostRegisterInput {
                native_session_id: Some("native-post-2"),
                tool_name: "mcp__agentelegraph__wait",
                tool_input: &json!({}),
                tool_response: &wait_response,
                workspace: Some("/repo/wait"),
            },
            None,
            || Some("  fallback-title  ".to_owned()),
        )
        .unwrap();
        assert_eq!(from_fallback.registered_session_id, "fallback-title");
        assert_eq!(from_fallback.system_message, None);

        let from_env = evaluate_standard_post_register(
            Harness::Codex,
            &env,
            StandardPostRegisterInput {
                native_session_id: Some("native-post-3"),
                tool_name: "mcp__agentelegraph__wait",
                tool_input: &json!({}),
                tool_response: &wait_response,
                workspace: None,
            },
            None,
            || None,
        )
        .unwrap();
        assert_eq!(from_env.registered_session_id, "env-fallback");

        // 3. Unrelated tool or secretless response returns None.
        assert_eq!(
            evaluate_standard_post_register(
                Harness::Codex,
                &env,
                StandardPostRegisterInput {
                    native_session_id: Some("native-post-1"),
                    tool_name: "mcp__agentelegraph__send",
                    tool_input: &json!({}),
                    tool_response: &reg_response,
                    workspace: None,
                },
                None,
                || None,
            ),
            None
        );
        assert_eq!(
            evaluate_standard_post_register(
                Harness::Codex,
                &env,
                StandardPostRegisterInput {
                    native_session_id: Some("native-post-1"),
                    tool_name: "mcp__agentelegraph__wait",
                    tool_input: &json!({}),
                    tool_response: &json!({ "messages": [], "timed_out": true }),
                    workspace: None,
                },
                None,
                || None,
            ),
            None
        );
    }
}
