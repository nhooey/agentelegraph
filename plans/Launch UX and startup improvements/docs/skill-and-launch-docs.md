---
state: implemented
needs:
  - pre-launch-name-prompt
  - end-to-end-name-sync
  - antigravity-session-start
  - antigravity-resume-and-secret-cache
  - flash-lite-relay-evaluation
touches:
  - skills/agentelegraph/SKILL.md
  - README.md
observed-commit: 114883f
---

# Document launch prompting, title sync, and SessionStart behavior

## Observed state

`skills/agentelegraph/SKILL.md` documents `agentelegraph session-title --ensure <name>` unconditionally for Antigravity CLI and does not mention `SessionStart` title synchronization, pre-launch collision prompting, shorthand expansion, or multiplexer tab-title synchronization on launch and `/rename`.
`README.md` does not document the `launch.*` YAML config keys (`prompt_name`, `name_shorthand`, `sync_mux_title`, `sync_cmux_workspace`) or the `--prompt-name` and `--no-prompt-name` flags on `agentelegraph launch`.

## Desired state

- `skills/agentelegraph/SKILL.md` stays compact (preserving the Antigravity CLI customization token budget) while documenting:
  - Skipping `agentelegraph session-title` when the `SessionStart` hook confirms the conversation title is already synced, while keeping `agentelegraph session-title --ensure`/`--set` as the fallback when `ANTIGRAVITY_LS_ADDRESS` is absent from hooks.
  - Resumed `agy --continue` and post-compaction behavior: per-conversation title and `session_secret` caching under `$XDG_STATE_HOME/agentelegraph/antigravity/`, automatic `PreToolUse` parity checks against cached titles, and safe fallback guidance while upstream `agy` omits `updatedInput`.
  - End-to-end name sync expectations on `/rename` + `/agentelegraph register` across broker `session_id`, harness conversation title, and multiplexer tab title.
- `README.md` documents `agentelegraph launch` collision handling, `launch.prompt_name` (`on-collision` \| `always` \| `never`), `--prompt-name` / `--no-prompt-name`, `<repo>: <input>` shorthand expansion with `=<literal>` escape, and `cmux`/`tmux`/OSC 2 tab-title synchronization (noting `launch.sync_cmux_workspace: false` default safety).

## Transition

- Update the "Session naming rule" section in `skills/agentelegraph/SKILL.md` to reflect `SessionStart` title sync, resumed `agy --continue` state caching, and end-to-end `/rename` re-sync without adding verbose prose.
- Update the `agentelegraph launch` and configuration sections in `README.md` with the new flags, YAML keys, and shorthand table.
- Enforce one sentence per line across both updated Markdown files.
