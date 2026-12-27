//! Local caller credential resolution (`session_id` + `session_secret`) for zero-LLM CLI fast-paths.

use std::path::Path;

use agentelegraph::core::{Harness, PreviewMode, RenderTarget};
use agentelegraph::hooks::antigravity::{
    load_conversation_state, load_surface_conversation_state, resolve_surface_key_with,
};
use agentelegraph::hooks::state_store::{
    default_harness_state_dir, find_credential_across_dirs_by_session_id, load_credential_in_dir,
};
use agentelegraph::launch::ENV_LAUNCH_NAME;
use agentelegraph::util::StdoutTerminalEnv;
use agentelegraph::util::xdg::non_empty_trimmed;

/// Environment variable overriding the caller's `session_id` for CLI fast-paths.
pub const ENV_SESSION_ID: &str = "AGENTELEGRAPH_SESSION_ID";

/// Environment variable overriding the caller's `session_secret` for CLI fast-paths.
pub const ENV_SESSION_SECRET: &str = "AGENTELEGRAPH_SESSION_SECRET";

/// Resolved caller credentials for authenticated broker HTTP requests.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedCredentials {
    pub session_id: Option<String>,
    pub session_secret: Option<String>,
}

impl std::fmt::Debug for ResolvedCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedCredentials")
            .field("session_id", &self.session_id)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Injectable environment and cache directories for hermetic credential resolution tests.
#[derive(Debug, Default)]
pub struct CredentialResolutionContext<'a> {
    pub antigravity_state_dir: Option<&'a Path>,
    pub claude_secrets_dir: Option<&'a Path>,
    pub codex_state_dir: Option<&'a Path>,
    pub opencode_state_dir: Option<&'a Path>,
    pub cwd: Option<&'a Path>,
}

/// Detects the appropriate [`RenderTarget`] for interactive CLI stdout.
pub fn detect_cli_render_target() -> RenderTarget {
    StdoutTerminalEnv::detect().render_target(PreviewMode::Auto)
}

/// Resolves caller `session_id` and `session_secret` from explicit CLI flags, environment
/// variables, and unified local credential caches (`antigravity/`, `secrets/`, `codex/`,
/// `opencode/`).
pub fn resolve_credentials_from_env(
    explicit_session_id: Option<&str>,
    explicit_secret: Option<&str>,
) -> ResolvedCredentials {
    let agy_dir = default_harness_state_dir(Harness::Antigravity);
    let claude_dir = default_harness_state_dir(Harness::ClaudeCode);
    let codex_dir = default_harness_state_dir(Harness::Codex);
    let opencode_dir = default_harness_state_dir(Harness::OpenCode);
    let cwd = std::env::current_dir().ok();
    let ctx = CredentialResolutionContext {
        antigravity_state_dir: agy_dir.as_deref(),
        claude_secrets_dir: claude_dir.as_deref(),
        codex_state_dir: codex_dir.as_deref(),
        opencode_state_dir: opencode_dir.as_deref(),
        cwd: cwd.as_deref(),
    };
    resolve_credentials_with(explicit_session_id, explicit_secret, &ctx, |key| {
        std::env::var(key).ok()
    })
}

fn apply_ambient_credential(
    session_id: &mut Option<String>,
    session_secret: &mut Option<String>,
    cached_session_id: Option<&str>,
    cached_secret: Option<&str>,
) {
    let clean_cached_id = non_empty_trimmed(cached_session_id);
    let clean_cached_secret = non_empty_trimmed(cached_secret);
    if session_id.is_none() {
        *session_id = clean_cached_id.map(ToOwned::to_owned);
    }
    if session_secret.is_none()
        && let (Some(requested), Some(owner)) = (session_id.as_deref(), clean_cached_id)
        && requested == owner
    {
        *session_secret = clean_cached_secret.map(ToOwned::to_owned);
    }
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
        let cached_sid = state
            .session_id
            .as_ref()
            .map(agentelegraph::core::SessionId::as_str)
            .or_else(|| non_empty_trimmed(state.title.as_deref()));
        let cached_secret = state
            .session_secret
            .as_ref()
            .map(agentelegraph::core::SessionSecret::as_str);
        apply_ambient_credential(
            &mut session_id,
            &mut session_secret,
            cached_sid,
            cached_secret,
        );
    }

    // 2. Antigravity surface state via CMUX_SURFACE_ID / TMUX_PANE + cwd.
    if (session_id.is_none() || session_secret.is_none())
        && let (Some(agy_dir), Some(cwd)) = (ctx.antigravity_state_dir, ctx.cwd)
        && let Some(surface_key) = resolve_surface_key_with(&env_lookup)
        && let Some(surface) = load_surface_conversation_state(agy_dir, &surface_key, cwd)
    {
        let conv_state = load_conversation_state(agy_dir, surface.conversation_id.as_str());
        let cached_sid = conv_state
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
            });
        let cached_secret = conv_state.as_ref().and_then(|s| {
            s.session_secret
                .as_ref()
                .map(agentelegraph::core::SessionSecret::as_str)
        });
        apply_ambient_credential(
            &mut session_id,
            &mut session_secret,
            cached_sid,
            cached_secret,
        );
    }

    // 3. Claude Code secrets cache via CLAUDE_SESSION_ID.
    if (session_id.is_none() || session_secret.is_none())
        && let Some(claude_dir) = ctx.claude_secrets_dir
        && let Some(claude_sid) = lookup_trimmed("CLAUDE_SESSION_ID")
        && let Some(cached) = load_credential_in_dir(claude_dir, &claude_sid)
    {
        apply_ambient_credential(
            &mut session_id,
            &mut session_secret,
            cached.session_id.as_deref(),
            cached.session_secret.as_deref(),
        );
    }

    // 4. Fallback session_id from AGENTELEGRAPH_LAUNCH_NAME.
    if session_id.is_none() {
        session_id = lookup_trimmed(ENV_LAUNCH_NAME);
    }

    // 5. If session_id is known but session_secret is still missing, look up by exact
    //    session_id across Antigravity, Claude, Codex, and OpenCode credential stores.
    if let Some(ref sid) = session_id
        && session_secret.is_none()
    {
        let dirs: Vec<(Harness, &Path)> = [
            ctx.antigravity_state_dir
                .map(|dir| (Harness::Antigravity, dir)),
            ctx.claude_secrets_dir.map(|dir| (Harness::ClaudeCode, dir)),
            ctx.codex_state_dir.map(|dir| (Harness::Codex, dir)),
            ctx.opencode_state_dir.map(|dir| (Harness::OpenCode, dir)),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(record) = find_credential_across_dirs_by_session_id(&dirs, sid) {
            session_secret =
                non_empty_trimmed(record.session_secret.as_deref()).map(ToOwned::to_owned);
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
    use agentelegraph::hooks::state_store::{CredentialUpdate, save_credential_in_dir};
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
        let ctx = CredentialResolutionContext::default();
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
            cwd: Some(&cwd),
            ..CredentialResolutionContext::default()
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
    fn resolves_from_claude_and_codex_state_stores() {
        let dir = TempDir::new().unwrap();
        let claude_dir = dir.path().join("secrets");
        let codex_dir = dir.path().join("codex");
        save_credential_in_dir(
            &claude_dir,
            Harness::ClaudeCode,
            "claude-abc",
            CredentialUpdate {
                session_id: Some("claude-peer"),
                session_secret: Some("sec-claude"),
                mode: Some("listen"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();
        save_credential_in_dir(
            &codex_dir,
            Harness::Codex,
            "codex-worker",
            CredentialUpdate {
                session_id: Some("codex-worker"),
                session_secret: Some("sec-codex"),
                mode: Some("on-demand"),
                workspace: Some("/repo"),
                ..CredentialUpdate::default()
            },
            2_000,
        )
        .unwrap();

        let ctx = CredentialResolutionContext {
            claude_secrets_dir: Some(&claude_dir),
            codex_state_dir: Some(&codex_dir),
            ..CredentialResolutionContext::default()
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

        // Via AGENTELEGRAPH_LAUNCH_NAME or explicit --from scanning Codex state store
        let codex_env = BTreeMap::from([(ENV_LAUNCH_NAME, "codex-worker")]);
        let codex_from_env = resolve_credentials_with(None, None, &ctx, map_lookup(&codex_env));
        assert_eq!(codex_from_env.session_id.as_deref(), Some("codex-worker"));
        assert_eq!(codex_from_env.session_secret.as_deref(), Some("sec-codex"));

        let codex_by_flag =
            resolve_credentials_with(Some("codex-worker"), None, &ctx, map_lookup(&empty_vars));
        assert_eq!(codex_by_flag.session_id.as_deref(), Some("codex-worker"));
        assert_eq!(codex_by_flag.session_secret.as_deref(), Some("sec-codex"));
    }

    #[test]
    fn explicit_from_other_session_never_leaks_ambient_cached_secret() {
        let dir = TempDir::new().unwrap();
        let agy_dir = dir.path().join("antigravity");
        let claude_dir = dir.path().join("secrets");
        let cwd = dir.path().join("repo");
        std::fs::create_dir_all(&cwd).unwrap();

        record_registration_credentials(&agy_dir, "conv-own", "agy-own", "sec-agy-own", 1_000)
            .unwrap();
        record_surface_conversation_state(
            &agy_dir,
            &SurfaceKey::Cmux("surface-1".to_owned()),
            &cwd,
            "conv-own",
            Some("agy-own"),
            1_000,
        )
        .unwrap();
        save_credential_in_dir(
            &claude_dir,
            Harness::ClaudeCode,
            "claude-own-uuid",
            CredentialUpdate {
                session_id: Some("claude-own"),
                session_secret: Some("sec-claude-own"),
                mode: Some("listen"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();

        let ctx = CredentialResolutionContext {
            antigravity_state_dir: Some(&agy_dir),
            claude_secrets_dir: Some(&claude_dir),
            cwd: Some(&cwd),
            ..CredentialResolutionContext::default()
        };

        // Ambient Antigravity conversation, surface, and Claude session all belong to other IDs.
        let ambient_vars = BTreeMap::from([
            ("ANTIGRAVITY_CONVERSATION_ID", "conv-own"),
            ("CMUX_SURFACE_ID", "surface-1"),
            ("CLAUDE_SESSION_ID", "claude-own-uuid"),
        ]);
        let resolved =
            resolve_credentials_with(Some("other-peer"), None, &ctx, map_lookup(&ambient_vars));
        assert_eq!(resolved.session_id.as_deref(), Some("other-peer"));
        assert_eq!(
            resolved.session_secret, None,
            "must never leak ambient secret onto --from <other>"
        );
    }
}
