---
state: proposed
needs:
  - 13 Security and reliability hardening/http-middleware-and-cancel-auth
touches:
  - src/cli/daemon/serve.rs
  - src/cli/config/setup.rs
  - src/setup/mod.rs
  - src/config/validate.rs
  - src/config/legacy.rs
  - src/config/tests/
  - config/schema.yaml
  - nix/modules/common-options.nix
  - nix/modules/darwin.nix
  - nix/modules/home-manager.nix
  - dev/checks/modules.nix
  - flake.nix
  - tests/integration/config_cli.rs
observed-commit: d0c971c
---

# Nix module options, serve backend dispatch, schema validation, and setup parity

## Observed state

`src/cli/daemon/serve.rs` hardcodes `SqliteStore::open` from legacy `config.storage.*` (ignoring `plugins.storage.backend` / `--storage-backend`) and never logs `effective.warnings` or `server.host: 0.0.0.0` notices, `src/config/validate.rs` accepts `server.mcp_path` strings like `"/mcp/{bad"` or `"/healthz"` that panic inside `Router::nest`, `config/schema.yaml` marks every top-level section `required` (rejecting valid sparse user configs) and omits `maximum: 86400` and `oneOf` secret exclusivity, `nix/modules/common-options.nix` ships an empty `services.agentelegraph.plugins` submodule (only masked by a test-only module in `dev/checks/modules.nix`) and lacks typed options for `sessions.identities` (including `wake_command`), `messages`, `policy`, and `display`, and `setup` / `flake.nix` diverge on Antigravity `sidecar.json`, OpenCode `SKILL.md`, Nix-symlinked parent dirs (`EROFS`), launchd flags, `xdg_config_home`/`StdioProxy`/malformed JSON errors, and executable bit checks.

## Desired state

- `serve.rs` resolves the active backend from `config.plugins.storage.backend` (opening `SqliteStore` for `kind: sqlite` and returning a clear diagnostic for unimplemented `kind: external` backends until Plan `08` lands), logs every `effective.warnings` deprecation notice on startup, and emits a clear warning when binding `0.0.0.0` or `::`.
- `src/config/validate.rs` restricts `server.mcp_path` to clean non-empty path segments that cannot conflict with reserved broker routes or Axum path-capture syntax, `src/config/legacy.rs` handles overridden `external` storage backends without silent drops, and `config/schema.yaml` validates sparse user YAML files while enforcing `maximum: 86400` and `oneOf` exclusivity between `secret_env` and `secret_file`.
- `nix/modules/common-options.nix` exposes real typed `services.agentelegraph.plugins` options via `lib.mkOption` / `lib.types.submodule` / `lib.getExe` / `pkgs.formats.yaml` alongside `sessions.identities` (with `secretEnv`/`secretFile`, `roles`, `allowTakeover`, `wakeCommand`, `wakeCooldownSeconds`, `wakeTimeoutSeconds`, `wakeWorkingDir`), `messages`, `policy`, and `display` options serialized into `--system-config`, and `dev/checks/modules.nix` evaluates `darwinModules.default` and `homeManagerModules.default` standalone without injecting test-only option stubs.
- `src/setup/mod.rs` installs Antigravity `sidecars/agentelegraph-push/sidecar.json`, walks `path.ancestors()` in `check_not_nix_managed` to avoid `EROFS` on Nix-symlinked plugin directories, threads custom `--host`/`--port`/`--mcp-path`/`--config` into generated launchd plists, honors `xdg_config_home` and `StdioProxy` in OpenCode setup, surfaces malformed JSON/JSONC merge errors with non-zero exit, and reuses `crate::util::path::find_on_path`; `flake.nix` includes `SKILL.md` in `openCodePlugin`.

### Check

- `dev/checks/modules.nix` evaluates `darwinModules.default` and `homeManagerModules.default` standalone with `services.agentelegraph.plugins` and `sessions.identities` (`wakeCommand`) under `nix flake check`.
- Runtime and unit tests in `src/config/tests/`, `src/setup/mod.rs`, and `tests/integration/config_cli.rs` verify `--storage-backend` dispatch, adversarial `server.mcp_path` rejection without panics, sparse user YAML validation against `config/schema.yaml`, `setup` Nix-symlink ancestor detection, malformed JSON error surfacing, and Antigravity/OpenCode asset parity.

## Transition

1. Restrict `server.mcp_path` in `src/config/validate.rs`, fix `src/config/legacy.rs` `external` override diagnostics, and update `config/schema.yaml` for sparse configs, `maximum: 86400`, and `oneOf` secret exclusivity.
2. Refactor `src/cli/daemon/serve.rs` to dispatch from `plugins.storage.backend`, log `effective.warnings`, and warn on wildcard bind hosts.
3. Move real `services.agentelegraph.plugins` and typed `sessions.identities` (including `wake_*`), `messages`, `policy`, and `display` options into `nix/modules/common-options.nix`, wire `darwin.nix`/`home-manager.nix`, remove the test-only module stub from `dev/checks/modules.nix`, and include `SKILL.md` in `flake.nix`'s `openCodePlugin`.
4. Fix all five `setup` parity/Nix-safety gaps in `src/setup/mod.rs` and `src/cli/config/setup.rs`, adding standalone module, `serve`, `setup`, and sparse-schema tests.
