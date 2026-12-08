---
state: implemented
needs: []
touches:
  - src/config/mod.rs
  - config/defaults.yaml
  - config/schema.yaml
observed-commit: e9926d8
---

# Config YAML nesting and environment typing

## Observed state

In `src/config/mod.rs:643-689`, `collect_env_overrides` encodes each environment variable's type as a boolean `is_int: bool`, which cannot express boolean overrides needed by upcoming `launch.*` settings.
`set_dotted_key` assumes a two-segment `section.key` layout rather than recursing over arbitrary `dotted_key.split('.')` segments.
`EffectiveConfig::render_with_provenance` (`src/config/mod.rs:256-319`), which backs `agentelegraph config show`, emits flat dotted keys such as `server.host: "::1"  # defaults`, producing output that `load_config` rejects with `ConfigError::UnknownKey` if fed back as a user config file.
`ConfigError::InvalidValue` discards the underlying `IpAddr` and `u64` parse errors via `.map_err(|_| ...)` (`src/config/mod.rs:244` and `src/config/mod.rs:676`).

## Desired state

- `collect_env_overrides` uses an explicit `enum EnvValueKind { String, U64, Bool }` where `Bool` parses `true`, `false`, `1`, and `0` (case-insensitively after trimming) into `serde_yaml_ng::Value::Bool`.
- `set_dotted_key` recurses over `dotted_key.split('.')` so nested YAML mappings of arbitrary depth (including `launch.*` subsections) merge cleanly without special cases.
- `EffectiveConfig::render_with_provenance` emits valid nested YAML with inline provenance comments (preserving section indentation and quoting) so `agentelegraph config show` output is directly usable as a user config file.
- A round-trip test verifies that the rendered output of `EffectiveConfig::render_with_provenance` parses cleanly through `load_config` and yields an identical `AppConfig`.
- `ConfigError::InvalidValue` preserves the underlying `IpAddr` and `u64` parse error causes (either as a structured `source` or in the formatted diagnostic chain without discarding the parse error).
- The YAML configuration boundary is documented explicitly: all `agentelegraph`-owned configuration files use YAML (`config/defaults.yaml`, `config/schema.yaml`, and `$XDG_CONFIG_HOME/agentelegraph/config.yaml` or `.yml`), while external harness manifests, hook stdin/stdout envelopes, and machine-written state or cache files remain JSON by protocol boundary.

## Transition

- Introduce `enum EnvValueKind { String, U64, Bool }` in `src/config/mod.rs` and migrate the `collect_env_overrides` mapping table from `is_int: bool` to `EnvValueKind`, adding unit tests for valid and invalid boolean values (`true`, `false`, `1`, `0`, and invalid inputs).
- Rewrite `set_dotted_key` in `src/config/mod.rs` to recurse over `dotted_key.split('.')`, creating intermediate `serde_yaml_ng::Mapping` layers as needed, and add unit tests for two-level and three-level nested keys.
- Update `collect_rendered_provenance_lines` and `EffectiveConfig::render_with_provenance` in `src/config/mod.rs` to emit properly indented nested YAML blocks with inline `# <source>` comments on leaf values, and add a round-trip test feeding `render_with_provenance()` into `load_config`.
- Preserve `std::net::AddrParseError` and `std::num::ParseIntError` causes in `ConfigError::InvalidValue` at `src/config/mod.rs:244` and `src/config/mod.rs:676` and verify the error chain in unit tests.
- Document the YAML-versus-JSON configuration boundary in module doc comments in `src/config/mod.rs`.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
