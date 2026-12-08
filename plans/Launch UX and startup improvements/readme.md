# Launch UX and startup improvements

This plan decomposes `agentelegraph launch` collision handling, end-to-end session naming, Antigravity `SessionStart` title synchronization, and a `flash_lite` relay subagent evaluation into six orthogonal domain workstreams so every supported harness (`agy`, `claude`, `codex`, and `opencode`) starts cleanly without name collisions, transcript clutter, or layer-to-layer title drift.

## Domain boundaries

- **Configuration:** shipped defaults in `config/defaults.yaml`, `LaunchConfig` in `src/config/mod.rs`, strict `KNOWN_KEYS` coverage, and regenerated `config/schema.yaml` for prompt policy, shorthand formatting, and multiplexer tab-title sync.
- **Launch:** pre-launch `GET /sessions` collision check, `/dev/tty` interactive name prompt with auto-incremented defaults and `<repo>: <input>` shorthand expansion, CLI overrides (`--prompt-name` and `--no-prompt-name`), and clean non-TTY and `--resume`/`--continue` fallbacks across all four harnesses.
- **Naming:** end-to-end name synchronization ("names for all things") keeping the broker `session_id`, harness native conversation title, and multiplexer/terminal tab title (`cmux rename-tab`, `tmux rename-window`, and OSC 2) aligned on launch and across `/rename` re-syncs without clobbering multi-tab `cmux` workspaces.
- **Hooks:** Antigravity `SessionStart` hook (`agentelegraph hook antigravity-session-start`), `PostToolUse` secret caching (`agentelegraph hook antigravity-post-register`), and `PreToolUse` cached-title parity and `session_secret` injection backed by `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`), grounded in empirical `agy` v1.5.23 measurements and tracked via `check-agy-workarounds` canaries.
- **Architecture:** explicit evaluation and recommendation on isolating `register` and parked `wait_for_message` inside an optional `flash_lite` relay subagent versus keeping `wait_for_message` in the main agent and deferring the relay pattern.
- **Docs:** concise updates to `skills/agentelegraph/SKILL.md` and `README.md` covering pre-launch naming, shorthand syntax, end-to-end title synchronization, and `/rename` re-sync.

```mermaid
flowchart LR
  config["Configuration (launch defaults and schema)"]
  launch["Launch (collision check and /dev/tty prompt)"]
  naming["Naming (broker, harness, and mux title sync)"]
  hooks["Hooks (Antigravity SessionStart, resume cache, and canaries)"]
  architecture["Architecture (flash_lite relay evaluation)"]
  docs["Docs (skill and README)"]

  config --> launch
  config --> naming
  launch --> naming
  naming --> hooks
  hooks --> architecture
  launch --> docs
  naming --> docs
  hooks --> docs
  architecture --> docs
```
