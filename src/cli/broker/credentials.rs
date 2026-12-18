//! Local caller credential resolution (`session_id` + `session_secret`) for zero-LLM CLI fast-paths.

use std::io::IsTerminal;
use std::path::Path;

use agentelegraph::core::{
    AGENT_CONTEXT_ENV_VARS, PreviewMode, RenderTarget, detect_render_target,
};
use agentelegraph::hooks::antigravity::{
    default_state_dir as default_antigravity_state_dir, find_conversation_state_by_session_id,
    load_conversation_state, load_surface_conversation_state, resolve_surface_key_with,
};
use agentelegraph::hooks::claude::{
    default_secrets_dir as default_claude_secrets_dir, find_cached_secret_by_session_id,
    load_cached_secret,
};
use agentelegraph::launch::ENV_LAUNCH_NAME;
use agentelegraph::util::xdg::non_empty_trimmed;

/// Environment variable overriding the caller's `session_id` for CLI fast-paths.
pub const ENV_SESSION_ID: &str = "AGENTELEGRAPH_SESSION_ID";

/// Environment variable overriding the caller's `session_secret` for CLI fast-paths.
pub const ENV_SESSION_SECRET: &str = "AGENTELEGRAPH_SESSION_SECRET";

/// Resolved caller credentials for authenticated broker HTTP requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedCredentials {
    pub session_id: Option<String>,
    pub session_secret: Option<String>,
}

/// Injectable environment and cache directories for hermetic credential resolution tests.
pub struct CredentialResolutionContext<'a> {
    pub antigravity_state_dir: Option<&'a Path>,
    pub claude_secrets_dir: Option<&'a Path>,
    pub cwd: Option<&'a Path>,
}

/// Detects the appropriate [`RenderTarget`] for interactive CLI stdout.
pub fn detect_cli_render_target() -> RenderTarget {
    let is_tty = std::io::stdout().is_terminal();
    let in_agent_context = AGENT_CONTEXT_ENV_VARS
        .iter()
        .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()));
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    detect_render_target(PreviewMode::Auto, is_tty, in_agent_context, no_color)
}

/// Resolves caller `session_id` and `session_secret` from explicit CLI flags, environment
/// variables, Antigravity conversation/surface caches, and Claude secrets caches.
pub fn resolve_credentials_from_env(
    explicit_session_id: Option<&str>,
    explicit_secret: Option<&str>,
) -> ResolvedCredentials {
    let agy_dir = default_antigravity_state_dir();
    let claude_dir = default_claude_secrets_dir();
    let cwd = std::env::current_dir().ok();
    let ctx = CredentialResolutionContext {
        antigravity_state_dir: agy_dir.as_deref(),
        claude_secrets_dir: claude_dir.as_deref(),
        cwd: cwd.as_deref(),
    };
    resolve_credentials_with(explicit_session_id, explicit_secret, &ctx, |key| {
        std::env::var(key).ok()
    })
}

/// Pure/injectable credential resolver for testing and CLI execution.
pub fn resolve_credentials_with<F>(
    explicit_session_id: Option<&str>,
    explicit_secret: Option<&str>,
    ctx: &CredentialResolutionContext<'_>,
    env_lookup: F,
) -> ResolvedCredentials
where
    F: Fn(&str) -> Option<String>,
{
    let lookup_trimmed = |key: &str| -> Option<String> {
        env_lookup(key)
            .as_deref()
            .and_then(|v| non_empty_trimmed(Some(v)))
            .map(ToOwned::to_owned)
    };

    let mut session_id = non_empty_trimmed(explicit_session_id)
        .map(ToOwned::to_owned)
        .or_else(|| lookup_trimmed(ENV_SESSION_ID));
    let mut session_secret = non_empty_trimmed(explicit_secret)
        .map(ToOwned::to_owned)
        .or_else(|| lookup_trimmed(ENV_SESSION_SECRET));

    // 1. Antigravity conversation state via ANTIGRAVITY_CONVERSATION_ID.
    if (session_id.is_none() || session_secret.is_none())
        && let Some(agy_dir) = ctx.antigravity_state_dir
        && let Some(conv_id) = lookup_trimmed("ANTIGRAVITY_CONVERSATION_ID")
        && let Some(state) = load_conversation_state(agy_dir, &conv_id)
    {
        if session_id.is_none() {
            session_id = state
                .session_id
                .as_ref()
                .map(agentelegraph::core::SessionId::as_str)
                .or_else(|| non_empty_trimmed(state.title.as_deref()))
                .map(ToOwned::to_owned);
        }
        if session_secret.is_none() {
            session_secret = state.session_secret.as_ref().map(|s| s.as_str().to_owned());
        }
    }

    // 2. Antigravity surface state via CMUX_SURFACE_ID / TMUX_PANE + cwd.
    if (session_id.is_none() || session_secret.is_none())
        && let (Some(agy_dir), Some(cwd)) = (ctx.antigravity_state_dir, ctx.cwd)
        && let Some(surface_key) = resolve_surface_key_with(&env_lookup)
        && let Some(surface) = load_surface_conversation_state(agy_dir, &surface_key, cwd)
    {
        let conv_state = load_conversation_state(agy_dir, surface.conversation_id.as_str());
        if session_id.is_none() {
            session_id = conv_state
                .as_ref()
                .and_then(|s| {
                    s.session_id
                        .as_ref()
                        .map(agentelegraph::core::SessionId::as_str)
                })
                .or_else(|| {
                    surface
                        .session_id
                        .as_ref()
                        .map(agentelegraph::core::SessionId::as_str)
                })
                .or_else(|| {
                    conv_state
                        .as_ref()
                        .and_then(|s| non_empty_trimmed(s.title.as_deref()))
                })
                .map(ToOwned::to_owned);
        }
        if session_secret.is_none() {
            session_secret = conv_state
                .as_ref()
                .and_then(|s| s.session_secret.as_ref().map(|sec| sec.as_str().to_owned()));
        }
    }

    // 3. Claude Code secrets cache via CLAUDE_SESSION_ID.
    if (session_id.is_none() || session_secret.is_none())
        && let Some(claude_dir) = ctx.claude_secrets_dir
        && let Some(claude_sid) = lookup_trimmed("CLAUDE_SESSION_ID")
        && let Some(cached) = load_cached_secret(claude_dir, &claude_sid)
    {
        if session_id.is_none() {
            session_id = non_empty_trimmed(Some(cached.session_id.as_str())).map(ToOwned::to_owned);
        }
        if session_secret.is_none() {
            session_secret =
                non_empty_trimmed(Some(cached.session_secret.as_str())).map(ToOwned::to_owned);
        }
    }

    // 4. Fallback session_id from AGENTELEGRAPH_LAUNCH_NAME.
    if session_id.is_none() {
        session_id = lookup_trimmed(ENV_LAUNCH_NAME);
    }

    // 5. If session_id is known but session_secret is still missing, look up by session_id
    //    across Antigravity state cache and Claude secrets cache.
    if let Some(ref sid) = session_id
        && session_secret.is_none()
    {
        if let Some(agy_dir) = ctx.antigravity_state_dir
            && let Some(state) = find_conversation_state_by_session_id(agy_dir, sid)
        {
            session_secret = state
                .session_secret
                .as_ref()
                .map(|sec| sec.as_str().to_owned());
        }
        if session_secret.is_none()
            && let Some(claude_dir) = ctx.claude_secrets_dir
            && let Some(cached) = find_cached_secret_by_session_id(claude_dir, sid)
        {
            session_secret =
                non_empty_trimmed(Some(cached.session_secret.as_str())).map(ToOwned::to_owned);
        }
    }

    ResolvedCredentials {
        session_id,
        session_secret,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use agentelegraph::hooks::antigravity::{
        SurfaceKey, record_registration_credentials, record_surface_conversation_state,
    };
    use tempfile::TempDir;

    use super::*;

    fn map_lookup<'a>(
        vars: &'a BTreeMap<&'a str, &'a str>,
    ) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| vars.get(key).map(|v| (*v).to_owned())
    }

    #[test]
    fn resolves_explicit_flags_over_env_and_caches() {
        let vars = BTreeMap::from([
            (ENV_SESSION_ID, "env-session"),
            (ENV_SESSION_SECRET, "env-secret"),
        ]);
        let ctx = CredentialResolutionContext {
            antigravity_state_dir: None,
            claude_secrets_dir: None,
            cwd: None,
        };
        let resolved = resolve_credentials_with(
            Some("flag-session"),
            Some("flag-secret"),
            &ctx,
            map_lookup(&vars),
        );
        assert_eq!(resolved.session_id.as_deref(), Some("flag-session"));
        assert_eq!(resolved.session_secret.as_deref(), Some("flag-secret"));
    }

    #[test]
    fn resolves_from_antigravity_conversation_and_surface_caches() {
        let dir = TempDir::new().unwrap();
        let agy_dir = dir.path().join("agy");
        let cwd = dir.path().join("repo");
        std::fs::create_dir_all(&cwd).unwrap();

        record_registration_credentials(&agy_dir, "conv-42", "agy-main", "sec-agy", 1_000).unwrap();
        record_surface_conversation_state(
            &agy_dir,
            &SurfaceKey::Cmux("surface-9".to_owned()),
            &cwd,
            "conv-42",
            Some("agy-main"),
            1_000,
        )
        .unwrap();

        let ctx = CredentialResolutionContext {
            antigravity_state_dir: Some(&agy_dir),
            claude_secrets_dir: None,
            cwd: Some(&cwd),
        };

        // Via ANTIGRAVITY_CONVERSATION_ID
        let conv_vars = BTreeMap::from([("ANTIGRAVITY_CONVERSATION_ID", "conv-42")]);
        let from_conv = resolve_credentials_with(None, None, &ctx, map_lookup(&conv_vars));
        assert_eq!(from_conv.session_id.as_deref(), Some("agy-main"));
        assert_eq!(from_conv.session_secret.as_deref(), Some("sec-agy"));

        // Via CMUX_SURFACE_ID + cwd
        let surf_vars = BTreeMap::from([("CMUX_SURFACE_ID", "surface-9")]);
        let from_surf = resolve_credentials_with(None, None, &ctx, map_lookup(&surf_vars));
        assert_eq!(from_surf.session_id.as_deref(), Some("agy-main"));
        assert_eq!(from_surf.session_secret.as_deref(), Some("sec-agy"));

        // Via explicit --from session_id scanning state cache for secret
        let empty_vars = BTreeMap::new();
        let by_id = resolve_credentials_with(Some("agy-main"), None, &ctx, map_lookup(&empty_vars));
        assert_eq!(by_id.session_id.as_deref(), Some("agy-main"));
        assert_eq!(by_id.session_secret.as_deref(), Some("sec-agy"));
    }

    #[test]
    fn resolves_from_claude_secrets_cache() {
        let dir = TempDir::new().unwrap();
        let claude_dir = dir.path().join("secrets");
        std::fs::create_dir_all(&claude_dir).unwrap();
        agentelegraph::util::fs::write_owner_only_atomic(
            &claude_dir.join("claude-abc.json"),
            br#"{"session_id":"claude-peer","session_secret":"sec-claude","mode":"listen"}"#,
        )
        .unwrap();

        let ctx = CredentialResolutionContext {
            antigravity_state_dir: None,
            claude_secrets_dir: Some(&claude_dir),
            cwd: None,
        };

        // Via CLAUDE_SESSION_ID
        let claude_vars = BTreeMap::from([("CLAUDE_SESSION_ID", "claude-abc")]);
        let resolved = resolve_credentials_with(None, None, &ctx, map_lookup(&claude_vars));
        assert_eq!(resolved.session_id.as_deref(), Some("claude-peer"));
        assert_eq!(resolved.session_secret.as_deref(), Some("sec-claude"));

        // Via explicit --from scanning Claude secrets store
        let empty_vars = BTreeMap::new();
        let by_id =
            resolve_credentials_with(Some("claude-peer"), None, &ctx, map_lookup(&empty_vars));
        assert_eq!(by_id.session_id.as_deref(), Some("claude-peer"));
        assert_eq!(by_id.session_secret.as_deref(), Some("sec-claude"));
    }
}
