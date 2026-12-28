//! PreToolUse hook handlers enforcing native session-name parity before `register`.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod lifecycle;
pub mod metadata;
pub mod patch;
pub mod state_store;
pub mod timing;
mod unwrap;

use serde_json::{Value, json};

use crate::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use crate::core::{Harness, PreToolUseHookSchema};

pub use metadata::{
    is_safe_metadata_key, merge_missing_metadata, normalize_injectable_conversation_id,
    sanitize_safe_metadata,
};
pub use timing::record_prompt_submit_timing;
pub use unwrap::{MAX_TOOL_RESPONSE_UNWRAP_DEPTH, unwrap_tool_response_json_matching};

/// Resolves the broker HTTP base URL from the effective environment configuration,
/// falling back to shipped defaults when user config cannot be loaded.
#[must_use]
pub fn resolve_broker_base_url_from_config() -> Option<String> {
    let effective = load_from_environment(None, &FlagOverrides::default())
        .or_else(|_| load_shipped_defaults())
        .ok()?;
    let addr = effective.config.bind_addr().ok()?;
    Some(format!("http://{addr}"))
}

/// Outcome of a `PreToolUse` session-name parity check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    AllowWithUpdatedInput(Value),
    Deny { reason: String },
}

impl HookDecision {
    /// Serializes this decision according to `harness`'s `PreToolUse` JSON stdout schema
    /// via [`crate::core::HarnessAdapter::pre_tool_use_hook_schema`].
    #[must_use]
    pub fn to_hook_json(&self, harness: Harness) -> Option<Value> {
        match harness.adapter().pre_tool_use_hook_schema() {
            PreToolUseHookSchema::ClaudeCode => self.to_pre_tool_use_json(),
            PreToolUseHookSchema::Antigravity => Some(self.to_antigravity_pre_tool_use_json()),
            PreToolUseHookSchema::None => None,
        }
    }

    /// Serializes a deny or updated-input allow decision as the standard Claude Code
    /// `PreToolUse` JSON envelope.
    pub fn to_pre_tool_use_json(&self) -> Option<Value> {
        match self {
            Self::Allow => None,
            Self::AllowWithUpdatedInput(updated_input) => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "updatedInput": updated_input,
                }
            })),
            Self::Deny { reason } => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            })),
        }
    }

    /// Serializes an allow or deny decision in Antigravity's `PreToolUse` JSON schema.
    ///
    /// Antigravity parses `PreToolUse` hook stdout with strict protojson and applies
    /// shallow top-level argument mutations via `"overwrite"`.
    pub fn to_antigravity_pre_tool_use_json(&self) -> Value {
        match self {
            Self::Allow => json!({ "decision": "allow" }),
            Self::AllowWithUpdatedInput(overwrite) => json!({
                "decision": "allow",
                "overwrite": overwrite,
            }),
            Self::Deny { reason } => json!({
                "decision": "deny",
                "reason": reason,
            }),
        }
    }
}

/// Typed errors returned by hook subcommands.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("failed to parse hook JSON payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("failed to query local Antigravity ConversationService: {0}")]
    Http(#[from] reqwest::Error),
}

/// Pure parity check ensuring a native session title exists and matches `session_id`.
pub fn validate_session_name_parity(
    requested_session_id: Option<&str>,
    native_title: Option<&str>,
    rename_hint: &str,
) -> HookDecision {
    let Some(title) = native_title.map(str::trim).filter(|s| !s.is_empty()) else {
        return HookDecision::Deny {
            reason: format!(
                "no native session name is set; name this session first ({rename_hint}), then call `register` with that exact `session_id`"
            ),
        };
    };

    let Some(requested) = requested_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HookDecision::Deny {
            reason: format!(
                "`register` must specify `session_id` equal to this session's native name ({title:?})"
            ),
        };
    };

    if requested != title {
        return HookDecision::Deny {
            reason: format!(
                "`session_id` ({requested:?}) does not match this session's native name ({title:?}); pass `session_id: {title:?}` or rename the session first ({rename_hint})"
            ),
        };
    }

    HookDecision::Allow
}

/// Returns true when `tool_name` matches `canonical` either directly or with a
/// broker-namespaced MCP prefix (`agentelegraph` or `broker`) and separator (`_`, `__`, `:`, or `/`).
pub fn matches_mcp_tool_name(tool_name: &str, canonical: &str) -> bool {
    tool_name == canonical
        || tool_name.strip_suffix(canonical).is_some_and(|prefix| {
            prefix.ends_with(['_', ':', '/']) && {
                let lower = prefix.to_ascii_lowercase();
                lower.contains("agentelegraph") || lower.contains("broker")
            }
        })
}

/// Returns true when a hook's `tool_name` targets `agentelegraph`'s `register` tool.
pub fn is_register_tool_name(tool_name: &str) -> bool {
    matches_mcp_tool_name(tool_name, "register")
}

/// Returns true when a hook's `tool_name` targets `agentelegraph`'s `wait` tool.
pub fn is_wait_tool_name(tool_name: &str) -> bool {
    matches_mcp_tool_name(tool_name, "wait")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parity_allows_exact_match_and_denies_missing_or_mismatched() {
        assert_eq!(
            validate_session_name_parity(Some("my-session"), Some("my-session"), "/rename <name>"),
            HookDecision::Allow
        );

        let missing = validate_session_name_parity(Some("my-session"), None, "/rename <name>");
        assert!(matches!(missing, HookDecision::Deny { .. }));

        let mismatch =
            validate_session_name_parity(Some("other"), Some("my-session"), "/rename <name>");
        match mismatch {
            HookDecision::Deny { reason } => {
                assert!(reason.contains("\"other\""));
                assert!(reason.contains("\"my-session\""));
            }
            HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                panic!("expected deny on mismatch")
            }
        }

        let updated = HookDecision::AllowWithUpdatedInput(json!({ "session_id": "my-session" }));
        assert_eq!(
            updated.to_pre_tool_use_json(),
            Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "updatedInput": { "session_id": "my-session" },
                }
            }))
        );
        assert_eq!(
            updated.to_antigravity_pre_tool_use_json(),
            json!({
                "decision": "allow",
                "overwrite": { "session_id": "my-session" },
            })
        );
    }

    #[test]
    fn wait_tool_matcher_accepts_broker_names_and_rejects_unrelated_servers() {
        assert!(is_wait_tool_name("wait"));
        assert!(is_wait_tool_name("mcp__agentelegraph__wait"));
        assert!(is_wait_tool_name("mcp_agentelegraph_broker_wait"));
        assert!(is_wait_tool_name("broker:wait"));
        assert!(is_wait_tool_name("agentelegraph/wait"));
        assert!(!is_wait_tool_name("mcp__other__wait"));
        assert!(!is_wait_tool_name("mcp__agentelegraph__await"));
        assert!(!is_wait_tool_name("mcp__agentelegraph__wait_for_message"));
    }
}
