---
state: implemented
needs: [rust-workspace]
touches: [config/defaults.toml, src/config/]
observed-commit: 8922160
---

# Shipped defaults config

## Observed state

No configuration file, config loader, or effective-config inspection command exists in the repository.

## Desired state

- `config/defaults.toml` ships inside the binary/package and lists every setting (bind host, bind port, SQLite database path, session TTL, heartbeat interval, log level) with its default value, unit, allowed values, and inline comment.
- No default values are hardcoded in Rust source; every setting is read from the merged config tree.
- Configuration layers merge deterministically in order: shipped defaults, sparse user config (`$XDG_CONFIG_HOME/agentelegraph/config.toml`), environment variables (`AGENTELEGRAPH_<SECTION>_<KEY>`), and CLI flags.
- Unknown keys fail validation with the source file, quoted key/value, and closest known key suggestion.
- `agentelegraph config show --defaults` prints the shipped defaults file verbatim, and `agentelegraph config show` prints the effective merged config annotated with the layer each value came from.
- Tests verify that `config/defaults.toml` parses cleanly, covers every schema key, documents every key with a comment, handles empty user configs, and merges sparse overrides without losing unrelated defaults.

## Transition

- Write `config/defaults.toml` documenting every broker setting and embed or install it as the shipped defaults layer.
- Implement pure config parsing, recursive map merge, provenance tracking, and strict schema validation in `src/config/mod.rs`.
- Expose `config show` and `config show --defaults` subcommands in the CLI.
- Add unit tests verifying schema completeness, comment presence, unknown-key rejection, and multi-layer precedence.
