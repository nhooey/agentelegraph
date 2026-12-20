---
state: implemented
needs:
  - 04 Uniform query and outbound status/command-envelope-and-awareness
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/
  - src/core/display/format.rs
  - src/broker/tests/ack.rs
  - tests/integration/e2e_broker/ack_lease.rs
---

# Unread alert defaults in YAML config

## Observed state

`config/defaults.yaml` and `AppConfig` (`src/config/model.rs`, validated via `cli-plugin-config` + `#[serde(deny_unknown_fields)]`) define `server`, `storage`, `sessions`, `messages` (ack-lease defaults), `policy`, `logging`, `display`, `launch`, `hooks`, `proxy`, and `plugins`, with no unread-alert timeout, sweeper poll interval, or unread-alert display prefix.

## Desired state

- `MessagesConfig` under `AppConfig.messages` (composing cleanly alongside the existing ack-lease fields) includes two validated unread-alert defaults backed by commented entries in `config/defaults.yaml`:
  - `messages.default_unread_alert_after_seconds: 300` (`u64`; `0` disables default unread timeout alerts broker-wide, while `300` seconds avoids false alarms during normal 1–3 minute agent turns and still catches wedged or disconnected peers).
  - `messages.unread_alert_poll_interval_ms: 1000` (`u64`, `>= 100`; upper bound on how often the background sweeper polls storage for due deadlines).
- `DisplayConfig` (`DisplayFormat`) includes `display.unread_alert_prefix: "⏳ ❯"` so the unread-timeout alert banner prefix is configurable alongside `inbound_prefix` and `outbound_prefix`.
- `src/config/validate.rs`, `#[serde(deny_unknown_fields)]`, `agentelegraph config check`, and `agentelegraph config print-default` cover all `messages.*` and `display.unread_alert_prefix` keys.
- `config/schema.yaml` is regenerated from `schemars::schema_for!(AppConfig)` so `shipped_schema_yaml_matches_generated_schema` and `yaml-language-server` validation pass cleanly.

## Transition

- Extend `MessagesConfig` (`default_unread_alert_after_seconds`, `unread_alert_poll_interval_ms`) and `DisplayConfig` (`unread_alert_prefix`) in `src/config/model.rs` and `src/config/validate.rs`.
- Add the commented unread-alert keys under `messages:` and `display.unread_alert_prefix` in `config/defaults.yaml`.
- Thread `config.messages` through `BrokerOptions` in `src/cli/daemon/serve.rs`.
- Regenerate `config/schema.yaml` via `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema` and add config merge and validation tests.
