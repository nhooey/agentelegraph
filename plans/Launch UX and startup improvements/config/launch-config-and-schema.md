---
state: implemented
needs: []
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/mod.rs
  - src/cli/mod.rs
observed-commit: 3f9764e
---

# Launch configuration defaults and schema

## Observed state

`config/defaults.yaml` and `AppConfig` (`src/config/mod.rs`) define `server`, `storage`, `sessions`, `logging`, and `display` sections, with no `launch` section.
`KNOWN_KEYS` in `src/config/mod.rs` rejects any `launch.*` key in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`, and `config/schema.yaml` exposes no schema for launch prompt policy, shorthand naming, or multiplexer tab-title synchronization.
`Command::Launch` in `src/cli/mod.rs` has no `--prompt-name` or `--no-prompt-name` override flags.

## Desired state

- `AppConfig` includes a `launch: LaunchConfig` section backed by commented defaults in `config/defaults.yaml`:

  | Key | Type | Default | Semantics |
  | --- | --- | --- | --- |
  | `launch.prompt_name` | `PromptNamePolicy` (`on-collision` \| `always` \| `never`) | `on-collision` | Controls when `agentelegraph launch` prompts on `/dev/tty` for a session name. |
  | `launch.name_shorthand` | `bool` | `true` | Expands bare prompt input `<topic>` into `<cwd-basename>: <topic>` unless prefixed with `=`, containing `:`, or already starting with `<cwd-basename>`. |
  | `launch.sync_mux_title` | `bool` | `true` | Synchronizes `cmux` tab title, `tmux` window title, or OSC 2 terminal title with the resolved session name. |
  | `launch.sync_cmux_workspace` | `bool` | `false` | Opt-in flag allowing `cmux rename-workspace` in addition to `cmux rename-tab`; disabled by default so multi-tab workspaces are never clobbered. |

- `KNOWN_KEYS`, provenance output (`agentelegraph config show --defaults`), and strict unknown-key rejection cover all four `launch.*` keys.
- `Command::Launch` in `src/cli/mod.rs` accepts mutually exclusive `--prompt-name` (forces `always`) and `--no-prompt-name` (forces `never`) flags overriding `launch.prompt_name` for that invocation.
- `config/schema.yaml` is regenerated from `schemars::schema_for!(AppConfig)` so `shipped_schema_yaml_matches_generated_schema` and `yaml-language-server` validation pass cleanly.

## Transition

- Add `PromptNamePolicy` and `LaunchConfig` with `schemars::JsonSchema` and `#[serde(deny_unknown_fields)]` derives to `src/config/mod.rs`, add `launch: LaunchConfig` to `AppConfig`, and append the four `launch.*` entries to `KNOWN_KEYS`.
- Add the commented `launch:` block to `config/defaults.yaml`.
- Add `--prompt-name` and `--no-prompt-name` (mutually exclusive) to `Command::Launch` in `src/cli/mod.rs`.
- Regenerate `config/schema.yaml` via `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema` and add unit tests covering sparse overrides, invalid enum rejection, and CLI flag precedence.
