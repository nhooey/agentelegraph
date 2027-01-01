# Plans

Active multi-step plans for `agentelegraph` live under `plans/` as domain-first Markdown graphs ordered with zero-padded prefixes when sequencing matters.
Run `plans status` for rollups and `plans ready` for unblocked work waves.

## Active plans

| Plan | Kind | Essence |
| --- | --- | --- |
| [20 Hardening, simplification, and single-source cleanup](<20 Hardening, simplification, and single-source cleanup/_0-overview.md>) | Hardening / simplification | Fix post-`v0.7.0` runtime, security, archive, proxy, hook, and E2E bugs while collapsing phantom plugin config, Nix duplication, custom MCP clients, and dead Go code into single-source seams. |

## Boundaries & cross-plan order

- **[20 Hardening, simplification, and single-source cleanup](<20 Hardening, simplification, and single-source cleanup/_0-overview.md>):** Sole active portfolio plan covering `agentelegraph` runtime correctness, CLI/hooks/proxy fixes, config and Nix collapse, Go/OpenCode simplification, and E2E/test/documentation reconciliation.
