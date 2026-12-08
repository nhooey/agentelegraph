---
state: proposed
needs:
  - launch-config-and-schema
  - pre-launch-name-prompt
  - end-to-end-name-sync
  - antigravity-session-start
  - antigravity-resume-and-secret-cache
  - flash-lite-relay-evaluation
  - skill-and-launch-docs
observed-commit: 3f9764e
---

# Launch UX and startup improvements

## Observed state

`agentelegraph launch` (`src/cli/launch.rs` and `src/launch/mod.rs`) resolves an unnamed fresh session to `<cwd-basename>` (`default_session_name`) without querying `GET /sessions` for live collisions, so launching a second session in the same repository fails at registration time after the harness has already booted and run Turn 1.
`AppConfig` (`src/config/mod.rs`) and `config/defaults.yaml` have no `launch` configuration section for prompt policy, shorthand formatting, or multiplexer tab-title synchronization.
Session names are synchronized only between the broker `session_id` and the harness conversation title (via `claude --name`, `opencode` `session.update`, or `agentelegraph session-title` in Antigravity), leaving `cmux` tabs, `tmux` windows, and terminal titles out of sync on launch and after `/rename`.
`plugins/antigravity/hooks.json` registers only `PreInvocation` and `PreToolUse` hooks with no `SessionStart` handler, so Antigravity CLI sessions currently emit a `run_command` call (`agentelegraph session-title --ensure/--set`) on Turn 1 to title the conversation.
Isolated `tmux` experiments against bare `agy` v1.5.23 confirmed that `SessionStart` fires synchronously roughly 400 ms before `PreInvocation` with `conversationId` in stdin JSON and `ANTIGRAVITY_CONVERSATION_ID` plus `AGENTELEGRAPH_LAUNCH_NAME` in the environment, but `agy` v1.5.23 does not inject `ANTIGRAVITY_LS_ADDRESS` or `ANTIGRAVITY_CSRF_TOKEN` into hook subprocesses (only into `run_command` subprocesses); when those two variables are present, `ConversationService/UpdateConversation` succeeds with HTTP 200 before Turn 1.
Antigravity also has no on-disk per-conversation `session_secret` or title cache keyed by `conversationId`, so after multiple compactions drop `session_secret` from context, a fast `agy --continue` re-register fails as a live duplicate until TTL expiry, and `antigravity-pre-register` falls back to `Allow` when `ConversationServiceEnv` is absent instead of blocking guessed or drifted session names.

## Non-goals

- Replacing `agentelegraph launch`'s `exec` and Antigravity PTY proxy architecture with a persistent daemon or custom TUI multiplexer is out of scope.
- Renaming multi-tab `cmux` workspaces by default is out of scope because a workspace often hosts several unrelated tabs; workspace renaming must remain opt-in while tab renaming stays safe by default.
- Adding broker-side automatic session-ID suffixing on `register` collision is out of scope; collisions must be resolved intentionally before launch or via explicit rename so peers never silently register under unexpected names.
- Implementing a `flash_lite` relay subagent in this wave is out of scope unless the architecture evaluation criteria reverse the current defer recommendation.

## Rabbit holes

- Do not assume `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` are available in `agy` v1.5.23 hook subprocesses; our controlled `tmux` probe with scrubbed `ANTIGRAVITY_*` variables proved they are absent in `SessionStart`, `PreInvocation`, and `PreToolUse`, so `SessionStart` must gracefully fall back to `agentelegraph session-title` until upstream `agy` injects them.
- Do not read the pre-launch prompt from `stdin` instead of `/dev/tty`, or piped invocations and subshells will silently consume piped data or hang; opening `/dev/tty` fails immediately with `ENXIO` when no controlling terminal exists and preserves `ICANON` and `ECHO` termios flags across `exec`.
- Do not prompt on `--resume`, `--continue`, `-c`, `-r`, `--dry-run`, or explicit `--name`/`--session-title` launches, because those flows already carry an intentional session identity or expect non-interactive stdout.
- Do not emit raw OSC 2 escape sequences directly when running inside `cmux` or `tmux` without checking multiplexer ownership first, or nested multiplexers may swallow or misroute title updates.

## Desired state

- `config/defaults.yaml`, `AppConfig`, `KNOWN_KEYS`, and `config/schema.yaml` define a validated `launch` section covering `prompt_name` (`on-collision` default, `always`, `never`), `name_shorthand` (`true` default), `sync_mux_title` (`true` default), and `sync_cmux_workspace` (`false` default).
- `agentelegraph launch` queries `GET /sessions` before booting any harness (`agy`, `claude`, `codex`, or `opencode`), prompts on `/dev/tty` according to the effective policy and CLI overrides (`--prompt-name` and `--no-prompt-name`), suggests an auto-incremented collision-free default (`<cwd-basename>-2`, `-3`, ...), and applies predictable `<repo>: <input>` shorthand expansion with a `=<literal>` escape hatch.
- Every resolved session name is synchronized across all three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title (`cmux rename-tab --surface "$CMUX_SURFACE_ID"`, `tmux rename-window`, or OSC 2 fallback)—on launch and whenever a session is renamed via `/rename` + `/agentelegraph register` or `agentelegraph session-title --set`.
- `plugins/antigravity/hooks.json` wires `agentelegraph hook antigravity-session-start` on `SessionStart` to sync multiplexer tab titles before Turn 1, call `ConversationService/UpdateConversation` immediately when `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` are present, inject concise `systemMessage` guidance telling the model whether `agentelegraph session-title` can be skipped, and track upstream `agy` hook env injection via a `check-agy-workarounds` canary.
- Antigravity persists owner-only per-conversation state (`$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`, mode `0o600`) across `session-title`, `SessionStart`, and a new `PostToolUse` (`antigravity-post-register`) hook so `agy --continue` and compacted sessions re-inject cached `session_secret` on `register`/`wait_for_message` (tracked by a `check-agy-workarounds` `updatedInput` canary), enforce cached title parity in `PreToolUse` even while `agy` strips `ANTIGRAVITY_LS_ADDRESS`/`ANTIGRAVITY_CSRF_TOKEN`, and surface resumed session state on `SessionStart` without leaking raw secrets.
- The `flash_lite` relay subagent trade-off is documented against empirical harness capabilities (`agy`, `claude`, `codex`, `opencode`) with a clear decision to defer the relay subagent and keep `wait_for_message` in the main agent.
- `skills/agentelegraph/SKILL.md` and `README.md` document pre-launch naming, shorthand expansion, end-to-end title synchronization, and `/rename` re-sync concisely.

### Check

- `agentelegraph config show --defaults` and `agentelegraph config schema` include the `launch` section and pass `shipped_schema_yaml_matches_generated_schema`.
- `cargo test` passes unit and integration tests for `GET /sessions` collision detection, auto-incremented default generation, shorthand expansion and `=<literal>` escape, `/dev/tty` non-TTY fallback, multiplexer title sync adapters, `AntigravitySessionStart` hook handling with and without `ANTIGRAVITY_LS_ADDRESS`/`ANTIGRAVITY_CSRF_TOKEN`, and Antigravity per-conversation state caching, `PostToolUse` secret persistence, and `PreToolUse` cached-title parity enforcement and secret injection.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix checks.
- `plans check --plans plans --stale --json` reports `ok: true` with zero errors.
