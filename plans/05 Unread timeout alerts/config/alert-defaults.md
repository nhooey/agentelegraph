---
state: proposed
needs:
  - 04 Uniform query and outbound status/goal
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/
  - src/cli/serve.rs
observed-commit: b784864
---

# Unread alert defaults in YAML config

## Observed state

`config/defaults.yaml` and `AppConfig` (`src/config/`) define `server`, `storage`, `sessions`, `logging`, `display`, and `launch` sections, with no `messages` section and no default unread-alert timeout or sweeper interval setting.
`KNOWN_KEYS` in `src/config/validate.rs` validates no `messages` keys, and `config/schema.yaml` exposes no `messages` schema or unread-alert display prefix.

## Desired state

- `AppConfig` includes a `messages: MessagesConfig` section backed by shipped defaults in `config/defaults.yaml` with a descriptive comment above every key:
  - `messages.default_unread_alert_after_seconds: 300` (`u64`; `0` disables default unread timeout alerts broker-wide, while `300` seconds avoids false alarms during normal 1–3 minute agent turns and still catches wedged or disconnected peers).
  - `messages.unread_alert_poll_interval_ms: 1000` (`u64`, `>= 100`; upper bound on how often the background sweeper polls storage for due deadlines).
- `DisplayConfig` includes `display.unread_alert_prefix: "⏳ ❯"` so the unread-timeout alert banner prefix is configurable alongside `inbound_prefix` and `outbound_prefix`.
- `KNOWN_KEYS`, provenance reporting (`agentelegraph config show --defaults`), and strict unknown-key rejection cover all `messages.*` and `display.unread_alert_prefix` keys.
- `config/schema.yaml` is regenerated from `schemars::schema_for!(AppConfig)` so `shipped_schema_yaml_matches_generated_schema` and `yaml-language-server` validation pass cleanly.

## Transition

- Add `MessagesConfig` with `schemars::JsonSchema` derives and `unread_alert_prefix` on `DisplayConfig` in `src/config/`, updating `KNOWN_KEYS` and config validation.
- Add the commented `messages` block and `display.unread_alert_prefix` entry to `config/defaults.yaml`.
- Thread `config.messages` into `BrokerService` construction in `src/cli/serve.rs`.
- Regenerate `config/schema.yaml` via `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema` and add config merge and validation tests.
