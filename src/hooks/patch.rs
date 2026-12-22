//! Shared 6-tool `PreToolUse` argument patcher for `agentelegraph` MCP tools.
//!
//! Covers all six compact MCP tools (`register`, `wait`, `send`, `revoke`, `ack`, `query`):
//! injects cached caller identity and `session_secret` strictly when the tool call omits
//! its target session or explicitly matches the cached `session_id`, fills missing
//! registration defaults on `register` / `wait`, and merges safe mux/transcript `metadata`
//! on `register` without ever leaking secrets across sessions.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::core::RegisterMode;
use crate::hooks::{
    matches_mcp_tool_name, merge_missing_metadata, normalize_injectable_conversation_id,
};
use crate::util::xdg::non_empty_trimmed;

/// Canonical compact `agentelegraph` MCP tool supported by the shared `PreToolUse` patcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpToolKind {
    Register,
    Wait,
    Send,
    Revoke,
    Ack,
    Query,
}

impl McpToolKind {
    /// All six compact `agentelegraph` MCP tools.
    pub const ALL: [Self; 6] = [
        Self::Register,
        Self::Wait,
        Self::Send,
        Self::Revoke,
        Self::Ack,
        Self::Query,
    ];

    /// Canonical wire tool name in the MCP catalog.
    #[must_use]
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Wait => "wait",
            Self::Send => "send",
            Self::Revoke => "revoke",
            Self::Ack => "ack",
            Self::Query => "query",
        }
    }

    /// JSON argument key that carries the caller's session identity for this tool.
    #[must_use]
    pub const fn identity_field(self) -> &'static str {
        match self {
            Self::Register | Self::Wait | Self::Ack => "session_id",
            Self::Send | Self::Revoke => "from_session",
            Self::Query => "caller_session",
        }
    }

    /// Classifies a hook `tool_name` (bare or broker-namespaced MCP name) into [`McpToolKind`].
    #[must_use]
    pub fn from_tool_name(tool_name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tool| matches_mcp_tool_name(tool_name, tool.canonical_name()))
    }
}

/// Pure resolved context inputs used by [`compute_tool_input_patch`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreToolUsePatchContext<'a> {
    /// Cached or resolved session ID for the active harness conversation.
    pub session_id: Option<&'a str>,
    /// Cached `session_secret` owned by `session_id`.
    ///
    /// Injected strictly when `session_id` is present AND the tool call either omits
    /// its target session or explicitly names this exact `session_id`.
    pub session_secret: Option<&'a str>,
    /// Canonical vendor label (for example `"claude-code"`, `"antigravity"`).
    pub vendor: Option<&'a str>,
    /// Resolved workspace path (for example hook payload `cwd` or `workspace_paths[0]`).
    pub workspace: Option<&'a str>,
    /// Resolved registration mode (`listen`, `on-demand`, `send-only`).
    pub mode: Option<&'a str>,
    /// Native harness conversation/session ID mapped to `register.conversation_id`.
    pub conversation_id: Option<&'a str>,
    /// Optional local transcript path merged into `register.metadata.transcript_path`.
    pub transcript_path: Option<&'a str>,
    /// Additional safe local metadata entries (for example `cmux_pane`, `tmux_pane`, `cmux_workspace`).
    pub metadata: BTreeMap<String, String>,
}

fn non_empty_string_field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .and_then(|raw| non_empty_trimmed(Some(raw)))
}

fn is_missing_string_field(map: &Map<String, Value>, key: &str) -> bool {
    non_empty_string_field(map, key).is_none()
}

fn is_glob_pattern(raw: &str) -> bool {
    raw.contains('*') || raw.contains('?')
}

/// Extracts the explicit caller target session named in `tool_input`, if any.
///
/// For `query`, prefers `caller_session` and falls back to a non-glob `session_id`
/// (matching broker `resolve_query_caller_candidate`) so naming another peer in either
/// field never causes the cached session's secret to be attached.
fn explicit_target_session(tool: McpToolKind, tool_input: &Map<String, Value>) -> Option<&str> {
    match tool {
        McpToolKind::Register | McpToolKind::Wait | McpToolKind::Ack => {
            non_empty_string_field(tool_input, "session_id")
        }
        McpToolKind::Send | McpToolKind::Revoke => {
            non_empty_string_field(tool_input, "from_session")
        }
        McpToolKind::Query => non_empty_string_field(tool_input, "caller_session").or_else(|| {
            non_empty_string_field(tool_input, "session_id").filter(|raw| !is_glob_pattern(raw))
        }),
    }
}

/// Computes the deterministic set of missing top-level argument fields to inject for `tool`.
///
/// Returns an empty map when no fields should be modified.
/// Never overwrites an explicit non-empty field and withholds `session_secret` whenever
/// the tool call explicitly targets a session different from `ctx.session_id` (or when
/// `ctx.session_id` is absent).
#[must_use]
pub fn compute_tool_input_patch(
    tool: McpToolKind,
    tool_input: &Map<String, Value>,
    ctx: &PreToolUsePatchContext<'_>,
) -> BTreeMap<&'static str, Value> {
    let cached_sid = non_empty_trimmed(ctx.session_id);
    let explicit_target = explicit_target_session(tool, tool_input);

    let target_matches_cached = match (explicit_target, cached_sid) {
        (None, Some(_)) => true,
        (Some(requested), Some(cached)) => requested == cached,
        (_, None) => false,
    };

    let mut patch: BTreeMap<&'static str, Value> = BTreeMap::new();

    // 1. Inject caller identity field when omitted and cached identity is eligible.
    let id_field = tool.identity_field();
    if target_matches_cached
        && is_missing_string_field(tool_input, id_field)
        && let Some(sid) = cached_sid
    {
        patch.insert(id_field, Value::String(sid.to_owned()));
    }

    // 2. Inject cached session_secret strictly when target is omitted or matches cached_sid.
    if target_matches_cached
        && is_missing_string_field(tool_input, "session_secret")
        && let Some(secret) = non_empty_trimmed(ctx.session_secret)
    {
        patch.insert("session_secret", Value::String(secret.to_owned()));
    }

    // 3. Inject missing registration defaults on `register` and auto-registering `wait`.
    if matches!(tool, McpToolKind::Register | McpToolKind::Wait) {
        let reg_candidates: [(&'static str, Option<&str>); 3] = [
            ("vendor", non_empty_trimmed(ctx.vendor)),
            ("workspace", non_empty_trimmed(ctx.workspace)),
            (
                "mode",
                ctx.mode
                    .and_then(|raw| RegisterMode::parse(raw).ok())
                    .map(RegisterMode::as_str),
            ),
        ];
        for (key, value) in reg_candidates {
            if is_missing_string_field(tool_input, key)
                && let Some(val) = value
            {
                patch.insert(key, Value::String(val.to_owned()));
            }
        }
    }

    // 4. Inject `conversation_id` and merge safe session `metadata` strictly on `register`.
    if matches!(tool, McpToolKind::Register) {
        if is_missing_string_field(tool_input, "conversation_id")
            && let Some(conv_id) = normalize_injectable_conversation_id(ctx.conversation_id)
        {
            patch.insert("conversation_id", Value::String(conv_id));
        }

        let mut metadata_candidates = ctx.metadata.clone();
        if let Some(clean_path) = non_empty_trimmed(ctx.transcript_path) {
            metadata_candidates
                .entry("transcript_path".to_owned())
                .or_insert_with(|| clean_path.to_owned());
        }
        if let Some(merged_metadata) = merge_missing_metadata(tool_input, &metadata_candidates) {
            patch.insert("metadata", merged_metadata);
        }
    }

    patch
}

/// Applies a non-empty patch returned by [`compute_tool_input_patch`] onto `tool_input`,
/// returning `None` when `patch` is empty.
#[must_use]
pub fn apply_tool_input_patch(
    tool_input: &Map<String, Value>,
    patch: BTreeMap<&'static str, Value>,
) -> Option<Map<String, Value>> {
    if patch.is_empty() {
        return None;
    }
    let updated: Map<String, Value> = tool_input
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .chain(patch.into_iter().map(|(k, v)| (k.to_owned(), v)))
        .collect();
    Some(updated)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample_context() -> PreToolUsePatchContext<'static> {
        PreToolUsePatchContext {
            session_id: Some("alice"),
            session_secret: Some("sec-alice-123"),
            vendor: Some("claude-code"),
            workspace: Some("/repo/app"),
            mode: Some("on-demand"),
            conversation_id: Some("conv-uuid-1"),
            transcript_path: Some("/tmp/transcript.jsonl"),
            metadata: BTreeMap::from([
                ("cmux_pane".to_owned(), "surface:4".to_owned()),
                ("session_secret".to_owned(), "sec-must-not-copy".to_owned()),
            ]),
        }
    }

    fn obj(val: Value) -> Map<String, Value> {
        val.as_object().unwrap().clone()
    }

    #[test]
    fn from_tool_name_matches_all_six_tools_across_broker_namespaces_only() {
        let expected = [
            ("register", McpToolKind::Register),
            ("wait", McpToolKind::Wait),
            ("send", McpToolKind::Send),
            ("revoke", McpToolKind::Revoke),
            ("ack", McpToolKind::Ack),
            ("query", McpToolKind::Query),
        ];

        for (name, kind) in expected {
            assert_eq!(McpToolKind::from_tool_name(name), Some(kind));
            assert_eq!(
                McpToolKind::from_tool_name(&format!("mcp__agentelegraph__{name}")),
                Some(kind)
            );
            assert_eq!(
                McpToolKind::from_tool_name(&format!("mcp_agentelegraph_broker_{name}")),
                Some(kind)
            );
            assert_eq!(
                McpToolKind::from_tool_name(&format!("broker:{name}")),
                Some(kind)
            );
            assert_eq!(
                McpToolKind::from_tool_name(&format!("agentelegraph/{name}")),
                Some(kind)
            );
            assert_eq!(
                McpToolKind::from_tool_name(&format!("mcp__other__{name}")),
                None
            );
        }

        assert_eq!(
            McpToolKind::from_tool_name("mcp__agentelegraph__send_message"),
            None
        );
        assert_eq!(McpToolKind::from_tool_name("unknown"), None);
    }

    #[test]
    fn all_six_tools_inject_identity_and_secret_when_target_is_omitted() {
        let ctx = sample_context();

        // 1. register
        let reg_patch = compute_tool_input_patch(McpToolKind::Register, &obj(json!({})), &ctx);
        assert_eq!(reg_patch.get("session_id"), Some(&json!("alice")));
        assert_eq!(
            reg_patch.get("session_secret"),
            Some(&json!("sec-alice-123"))
        );
        assert_eq!(reg_patch.get("vendor"), Some(&json!("claude-code")));
        assert_eq!(reg_patch.get("workspace"), Some(&json!("/repo/app")));
        assert_eq!(reg_patch.get("mode"), Some(&json!("on-demand")));
        assert_eq!(
            reg_patch.get("conversation_id"),
            Some(&json!("conv-uuid-1"))
        );
        assert_eq!(
            reg_patch.get("metadata"),
            Some(&json!({
                "cmux_pane": "surface:4",
                "transcript_path": "/tmp/transcript.jsonl",
            }))
        );

        // 2. wait
        let wait_patch = compute_tool_input_patch(
            McpToolKind::Wait,
            &obj(json!({ "timeout_seconds": 0 })),
            &ctx,
        );
        assert_eq!(wait_patch.get("session_id"), Some(&json!("alice")));
        assert_eq!(
            wait_patch.get("session_secret"),
            Some(&json!("sec-alice-123"))
        );
        assert_eq!(wait_patch.get("vendor"), Some(&json!("claude-code")));
        assert_eq!(wait_patch.get("workspace"), Some(&json!("/repo/app")));
        assert_eq!(wait_patch.get("mode"), Some(&json!("on-demand")));
        assert!(!wait_patch.contains_key("conversation_id"));
        assert!(!wait_patch.contains_key("metadata"));

        // 3. send
        let send_patch = compute_tool_input_patch(
            McpToolKind::Send,
            &obj(json!({ "to_session": "bob", "body": "hello" })),
            &ctx,
        );
        assert_eq!(
            send_patch,
            BTreeMap::from([
                ("from_session", json!("alice")),
                ("session_secret", json!("sec-alice-123")),
            ])
        );

        // 4. revoke
        let revoke_patch =
            compute_tool_input_patch(McpToolKind::Revoke, &obj(json!({ "message_id": 42 })), &ctx);
        assert_eq!(
            revoke_patch,
            BTreeMap::from([
                ("from_session", json!("alice")),
                ("session_secret", json!("sec-alice-123")),
            ])
        );

        // 5. ack
        let ack_patch = compute_tool_input_patch(
            McpToolKind::Ack,
            &obj(json!({ "message_id": 42, "status": "accepted" })),
            &ctx,
        );
        assert_eq!(
            ack_patch,
            BTreeMap::from([
                ("session_id", json!("alice")),
                ("session_secret", json!("sec-alice-123")),
            ])
        );

        // 6. query
        let query_patch = compute_tool_input_patch(
            McpToolKind::Query,
            &obj(json!({ "view": "messages", "include_body": true })),
            &ctx,
        );
        assert_eq!(
            query_patch,
            BTreeMap::from([
                ("caller_session", json!("alice")),
                ("session_secret", json!("sec-alice-123")),
            ])
        );
    }

    #[test]
    fn all_six_tools_inject_secret_when_target_matches_cached_session() {
        let ctx = sample_context();

        for (tool, input) in [
            (McpToolKind::Register, json!({ "session_id": "alice" })),
            (McpToolKind::Wait, json!({ "session_id": "alice" })),
            (
                McpToolKind::Send,
                json!({ "from_session": "alice", "to_session": "bob", "body": "hi" }),
            ),
            (
                McpToolKind::Revoke,
                json!({ "from_session": "alice", "message_id": 7 }),
            ),
            (
                McpToolKind::Ack,
                json!({ "session_id": "alice", "message_id": 7, "status": "finished" }),
            ),
            (
                McpToolKind::Query,
                json!({ "view": "messages", "caller_session": "alice" }),
            ),
            (
                McpToolKind::Query,
                json!({ "view": "messages", "session_id": "alice" }),
            ),
        ] {
            let patch = compute_tool_input_patch(tool, &obj(input), &ctx);
            assert_eq!(
                patch.get("session_secret"),
                Some(&json!("sec-alice-123")),
                "expected secret injection for matching {tool:?}"
            );
        }
    }

    #[test]
    fn all_six_tools_withhold_secret_when_caller_names_different_session() {
        let ctx = sample_context();

        for (tool, input) in [
            (McpToolKind::Register, json!({ "session_id": "bob" })),
            (McpToolKind::Wait, json!({ "session_id": "bob" })),
            (
                McpToolKind::Send,
                json!({ "from_session": "bob", "to_session": "carol", "body": "spoof" }),
            ),
            (
                McpToolKind::Revoke,
                json!({ "from_session": "bob", "message_id": 9 }),
            ),
            (
                McpToolKind::Ack,
                json!({ "session_id": "bob", "message_id": 9, "status": "accepted" }),
            ),
            (
                McpToolKind::Query,
                json!({ "view": "messages", "caller_session": "bob" }),
            ),
            (
                McpToolKind::Query,
                json!({ "view": "messages", "session_id": "bob" }),
            ),
        ] {
            let patch = compute_tool_input_patch(tool, &obj(input), &ctx);
            assert!(
                !patch.contains_key("session_secret"),
                "must withhold session_secret for mismatched {tool:?}, got: {patch:?}"
            );
            assert!(
                !patch.contains_key(tool.identity_field()),
                "must not overwrite identity field for mismatched {tool:?}, got: {patch:?}"
            );
        }
    }

    #[test]
    fn query_with_glob_session_filter_still_authenticates_cached_caller() {
        let ctx = sample_context();
        let patch = compute_tool_input_patch(
            McpToolKind::Query,
            &obj(json!({ "view": "sessions", "session_id": "worker-*" })),
            &ctx,
        );
        assert_eq!(
            patch,
            BTreeMap::from([
                ("caller_session", json!("alice")),
                ("session_secret", json!("sec-alice-123")),
            ])
        );
    }

    #[test]
    fn withholds_secret_when_cached_session_id_is_missing_or_explicit_secret_exists() {
        let missing_id_ctx = PreToolUsePatchContext {
            session_id: None,
            session_secret: Some("orphan-secret"),
            ..PreToolUsePatchContext::default()
        };
        assert!(
            compute_tool_input_patch(
                McpToolKind::Send,
                &obj(json!({ "body": "hi" })),
                &missing_id_ctx
            )
            .is_empty()
        );

        let ctx = sample_context();
        let existing_secret = obj(json!({
            "from_session": "alice",
            "session_secret": "explicit-secret",
            "body": "hi",
        }));
        assert!(compute_tool_input_patch(McpToolKind::Send, &existing_secret, &ctx).is_empty());
        assert_eq!(
            apply_tool_input_patch(&existing_secret, BTreeMap::new()),
            None
        );
    }

    #[test]
    fn register_merges_safe_metadata_without_overwriting_explicit_keys() {
        let ctx = sample_context();
        let input = obj(json!({
            "session_id": "alice",
            "vendor": "claude-code",
            "workspace": "/repo/app",
            "mode": "on-demand",
            "session_secret": "sec-alice-123",
            "conversation_id": "conv-uuid-1",
            "metadata": {
                "cmux_pane": "surface:explicit",
                "role": "reviewer",
            }
        }));
        let patch = compute_tool_input_patch(McpToolKind::Register, &input, &ctx);
        assert_eq!(
            patch,
            BTreeMap::from([(
                "metadata",
                json!({
                    "cmux_pane": "surface:explicit",
                    "role": "reviewer",
                    "transcript_path": "/tmp/transcript.jsonl",
                }),
            )])
        );

        let applied = apply_tool_input_patch(&input, patch).unwrap();
        assert_eq!(applied["metadata"]["cmux_pane"], "surface:explicit");
        assert_eq!(
            applied["metadata"]["transcript_path"],
            "/tmp/transcript.jsonl"
        );
        assert!(applied["metadata"].get("session_secret").is_none());
    }
}
