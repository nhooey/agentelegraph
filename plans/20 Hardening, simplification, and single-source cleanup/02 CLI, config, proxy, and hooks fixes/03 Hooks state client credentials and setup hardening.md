---
state: implemented
needs:
  - mcp-proxy-and-pty-launch-reliability
touches:
  - internal/core/shell.go
  - internal/core/shell_test.go
  - internal/client/antigravity_state.go
  - internal/client/state_store.go
  - internal/client/credentials.go
  - internal/client/client_test.go
  - internal/hooks/hooks.go
  - internal/hooks/antigravity.go
  - internal/hooks/antigravity_invocation.go
  - internal/hooks/antigravity_lifecycle.go
  - internal/hooks/antigravity_state.go
  - internal/hooks/timing.go
  - internal/hooks/claude.go
  - internal/hooks/hooks_test.go
  - internal/hooks/specs_envelopes_test.go
  - internal/launch/pty_cancel.go
  - internal/launch/pty_runner.go
  - internal/launch/pty_test.go
  - internal/launch/launch.go
  - internal/pushbridge/targets.go
  - internal/pushbridge/bridge_test.go
  - internal/cli/hook_cmds.go
  - internal/cli/config_cmds.go
  - internal/cli/launch_cmd.go
  - internal/cli/push_bridge_cmd.go
  - internal/cli/session_title_cmd.go
  - internal/cli/cli_test.go
  - internal/cli/cli_launch_bridge_test.go
  - internal/muxe2e/reconcile.go
  - internal/setup/
  - nix/modules/launchd-agent.plist.in
observed-commit: d4dd0e8
---

# Hooks state client credentials and setup hardening

## Observed state

`FindCredentialAcrossDirsBySessionID` does not compare `UpdatedAtMs` across harness directories, surface path canonicalization diverges between `client/credentials.go` and `hooks/antigravity_state.go` with unlocked surface RMW, `hooks/timing.go` deletes fresh records on negative clock skew, and `antigravity_invocation.go` drops `AppDataDir` while reloading YAML three times per hook.
Additionally, `hooks/claude.go` duplicates `claude-post-register` and `claude-post-wait-for-message`, `cli/hook_cmds.go` retains retired `grok-pre-register`/`grok-post-register` aliases, and `internal/setup/` wipes comments in `MergeGrokPluginsEnabledTOML`, drops `--config`/endpoint flags in `RenderMCPConfig`/`RenderSidecarConfig`, duplicates writes on repeated `--clients`, and builds `launchd` plists via fragile 8-space string replacement.

## Desired state

- `FindCredentialAcrossDirsBySessionID` selects the freshest credential by `UpdatedAtMs`, and `internal/client/` owns canonical surface-path normalization plus file-locked surface/conversation state RMW (reusing `client.ReadLockedJSON`/`UpdateLockedJSON`), eliminating `internal/launch` and `internal/pushbridge` imports of `internal/hooks`.
- `internal/hooks/timing.go` preserves fresh records under negative clock skew, `antigravity_invocation.go` retains `AppDataDir` with one config load per hook invocation and skips register pre-registration on `SYSTEM_MESSAGE` wakeups or duplicate `USER_INPUT` `step_index` entries while draining queued display cards, `hooks/antigravity_*.go` and `cli/hook_cmds.go` call `internal/workarounds` instead of duplicating version helpers, `claude-post-register` and `claude-post-wait-for-message` share one handler, retired `grok-pre-register`/`grok-post-register` CLI aliases are absent, and `internal/core/shell.go` provides one canonical `core.ShellQuote` used by `internal/launch`, `internal/setup`, and `internal/cli/config_cmds.go`.
- `internal/setup/` preserves user comments and formatting in `~/.grok/config.toml` via `pelletier/go-toml/v2/unstable.Parser` byte ranges (per [Preserve TOML comments via go-toml unstable parser byte ranges](../_1-decisions.md#preserve-toml-comments-via-go-toml-unstable-parser-byte-ranges)), forwards `--config` and endpoint flags in `RenderMCPConfig` and `RenderSidecarConfig`, deduplicates `--clients`, consolidates client registration tables, and renders XML-escaped `launchd` plists via `encoding/xml` and `text/template`.

### Check

- `go test -race ./internal/client/... ./internal/hooks/... ./internal/setup/... ./internal/cli/...` passes tests verifying newest-`UpdatedAtMs` cross-dir credential selection, concurrent locked surface updates, negative-skew timing preservation, single-config-load hook execution, comment-preserving TOML merges, forwarded `--config`/endpoint args, deduplicated `--clients`, and XML-escaped plist values containing `&`, `<`, or spaces.

## Transition

1. Fix `UpdatedAtMs` comparison in `internal/client/state_store.go`, move canonical surface-path locking and Antigravity conversation-state loading into `internal/client/` (backed by `ReadLockedJSON`/`UpdateLockedJSON`), and switch `internal/hooks/antigravity_state.go` and `internal/launch/{pty_cancel,pty_runner,pty_test}.go` onto `internal/client` so `internal/launch` no longer imports `internal/hooks`.
2. Fix negative clock skew in `internal/hooks/timing.go`, preserve `AppDataDir` with a single config load in `antigravity_invocation.go`, delete duplicated version helpers from `hooks/antigravity_state.go` in favor of `internal/workarounds`, merge duplicate Claude post-tool hooks in `claude.go`, remove retired Grok aliases in `internal/cli/hook_cmds.go`, and consolidate `ShellQuote` into `internal/core/shell.go`.
3. Implement AST-range TOML merging (`unstable.Parser` + `toml.Unmarshal` verification), `--config`/endpoint forwarding, `--clients` deduplication, client-table consolidation, and XML-safe plist rendering (`xml.EscapeText` + `template.New`) inside `internal/setup/`.
