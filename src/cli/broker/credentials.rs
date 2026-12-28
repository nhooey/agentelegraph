//! Local caller credential resolution (`session_id` + `session_secret`) for zero-LLM CLI fast-paths.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agentelegraph::core::env::ENV_ANTIGRAVITY_CONVERSATION_ID;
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
    pub harness_state_dirs: BTreeMap<Harness, &'a Path>,
    pub cwd: Option<&'a Path>,
}

impl<'a> CredentialResolutionContext<'a> {
    /// Returns the configured state directory for `harness`, if present.
    #[must_use]
    pub fn state_dir(&self, harness: Harness) -> Option<&'a Path> {
        self.harness_state_dirs.get(&harness).copied()
    }

    /// Returns a copy of this context with `harness` mapped to `dir`.
    #[must_use]
    pub fn with_harness_dir(mut self, harness: Harness, dir: &'a Path) -> Self {
        self.harness_state_dirs.insert(harness, dir);
        self
    }

    /// Returns a copy of this context with `cwd` set.
    #[must_use]
    pub fn with_cwd(mut self, cwd: &'a Path) -> Self {
        self.cwd = Some(cwd);
        self
    }
}

/// Detects the appropriate [`RenderTarget`] for interactive CLI stdout.
pub fn detect_cli_render_target() -> RenderTarget {
    StdoutTerminalEnv::detect().render_target(PreviewMode::Auto)
}

/// Resolves caller `session_id` and `session_secret` from explicit CLI flags, environment
/// variables, and unified local credential caches across all supported harnesses.
pub fn resolve_credentials_from_env(
    explicit_session_id: Option<&str>,
    explicit_secret: Option<&str>,
) -> ResolvedCredentials {
    let owned_dirs: BTreeMap<Harness, PathBuf> = Harness::ALL
        .into_iter()
        .filter_map(|harness| default_harness_state_dir(harness).map(|dir| (harness, dir)))
        .collect();
    let cwd = std::env::current_dir().ok();
    let ctx = owned_dirs.iter().fold(
        CredentialResolutionContext::default(),
        |ctx, (&harness, dir)| ctx.with_harness_dir(harness, dir.as_path()),
    );
    let ctx = match cwd.as_deref() {
        Some(cwd) => ctx.with_cwd(cwd),
        None => ctx,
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
        && let Some(agy_dir) = ctx.state_dir(Harness::Antigravity)
        && let Some(conv_id) = lookup_trimmed(ENV_ANTIGRAVITY_CONVERSATION_ID)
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

    // 2. Antigravity surface state via TMUX_PANE + cwd.
    if (session_id.is_none() || session_secret.is_none())
        && let (Some(agy_dir), Some(cwd)) = (ctx.state_dir(Harness::Antigravity), ctx.cwd)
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

    // 3. Harness ambient session-ID credential caches (e.g. CLAUDE_SESSION_ID -> secrets/).
    for harness in Harness::ALL {
        if session_id.is_some() && session_secret.is_some() {
            break;
        }
        if let Some(env_var) = harness.adapter().ambient_session_id_env_var()
            && let Some(state_dir) = ctx.state_dir(harness)
            && let Some(ambient_sid) = lookup_trimmed(env_var)
            && let Some(cached) = load_credential_in_dir(state_dir, &ambient_sid)
        {
            apply_ambient_credential(
                &mut session_id,
                &mut session_secret,
                cached.session_id.as_deref(),
                cached.session_secret.as_deref(),
            );
        }
    }

    // 4. Fallback session_id from AGENTELEGRAPH_LAUNCH_NAME.
    if session_id.is_none() {
        session_id = lookup_trimmed(ENV_LAUNCH_NAME);
    }

    // 5. If session_id is known but session_secret is still missing, look up by exact
    //    session_id across configured harness credential stores in canonical order.
    if let Some(ref sid) = session_id
        && session_secret.is_none()
    {
        let dirs: Vec<(Harness, &Path)> = Harness::ALL
            .into_iter()
            .filter_map(|harness| ctx.state_dir(harness).map(|dir| (harness, dir)))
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
            &SurfaceKey::Tmux("%9".to_owned()),
            &cwd,
            "conv-42",
            Some("agy-main"),
            1_000,
        )
        .unwrap();

        let ctx = CredentialResolutionContext::default()
            .with_harness_dir(Harness::Antigravity, &agy_dir)
            .with_cwd(&cwd);

        // Via ANTIGRAVITY_CONVERSATION_ID
        let conv_vars = BTreeMap::from([("ANTIGRAVITY_CONVERSATION_ID", "conv-42")]);
        let from_conv = resolve_credentials_with(None, None, &ctx, map_lookup(&conv_vars));
        assert_eq!(from_conv.session_id.as_deref(), Some("agy-main"));
        assert_eq!(from_conv.session_secret.as_deref(), Some("sec-agy"));

        // Via TMUX_PANE + cwd
        let surf_vars = BTreeMap::from([("TMUX_PANE", "%9")]);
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

        let ctx = CredentialResolutionContext::default()
            .with_harness_dir(Harness::ClaudeCode, &claude_dir)
            .with_harness_dir(Harness::Codex, &codex_dir);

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
            &SurfaceKey::Tmux("%1".to_owned()),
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

        let ctx = CredentialResolutionContext::default()
            .with_harness_dir(Harness::Antigravity, &agy_dir)
            .with_harness_dir(Harness::ClaudeCode, &claude_dir)
            .with_cwd(&cwd);

        // Ambient Antigravity conversation, surface, and Claude session all belong to other IDs.
        let ambient_vars = BTreeMap::from([
            ("ANTIGRAVITY_CONVERSATION_ID", "conv-own"),
            ("TMUX_PANE", "%1"),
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

    #[test]
    fn resolves_from_grok_state_store_via_ambient_env_launch_name_and_explicit_from() {
        use agentelegraph::core::env::ENV_GROK_SESSION_ID;
        use agentelegraph::hooks::state_store::harness_state_dir;

        let dir = TempDir::new().unwrap();
        let grok_dir = harness_state_dir(dir.path(), Harness::Grok);
        assert!(grok_dir.ends_with("grok"));
        save_credential_in_dir(
            &grok_dir,
            Harness::Grok,
            "grok-uuid-42",
            CredentialUpdate {
                session_id: Some("grok-worker"),
                session_secret: Some("sec-grok-42"),
                mode: Some("listen"),
                workspace: Some("/repo/grok"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();

        let ctx = CredentialResolutionContext::default().with_harness_dir(Harness::Grok, &grok_dir);

        // 1. Ambient GROK_SESSION_ID resolves both session_id and session_secret.
        let grok_env = BTreeMap::from([(ENV_GROK_SESSION_ID, "grok-uuid-42")]);
        let via_ambient = resolve_credentials_with(None, None, &ctx, map_lookup(&grok_env));
        assert_eq!(via_ambient.session_id.as_deref(), Some("grok-worker"));
        assert_eq!(via_ambient.session_secret.as_deref(), Some("sec-grok-42"));

        // 2. AGENTELEGRAPH_LAUNCH_NAME scans $XDG_STATE_HOME/agentelegraph/grok/ by session_id.
        let launch_env = BTreeMap::from([(ENV_LAUNCH_NAME, "grok-worker")]);
        let via_launch = resolve_credentials_with(None, None, &ctx, map_lookup(&launch_env));
        assert_eq!(via_launch.session_id.as_deref(), Some("grok-worker"));
        assert_eq!(via_launch.session_secret.as_deref(), Some("sec-grok-42"));

        // 3. Explicit --from scans $XDG_STATE_HOME/agentelegraph/grok/ without env vars.
        let empty = BTreeMap::new();
        let via_flag =
            resolve_credentials_with(Some("grok-worker"), None, &ctx, map_lookup(&empty));
        assert_eq!(via_flag.session_id.as_deref(), Some("grok-worker"));
        assert_eq!(via_flag.session_secret.as_deref(), Some("sec-grok-42"));

        // 4. Explicit --from <other> never leaks ambient GROK_SESSION_ID secret.
        let other = resolve_credentials_with(Some("other-peer"), None, &ctx, map_lookup(&grok_env));
        assert_eq!(other.session_id.as_deref(), Some("other-peer"));
        assert_eq!(other.session_secret, None);
    }
}
