{
  pkgs,
  muxE2eApp,
  checkAgyWorkaroundsApp,
}:
let
  shellcheckScripts = [
    ../../tests/fixtures/launch/launch_path_trap.sh
    ../../tests/fixtures/launch/launch_target_ok.sh
    ../../tests/fixtures/launch/launch_healthy_ok.sh
    ../../tests/fixtures/launch/stalled_broker.sh
    ../../tests/fixtures/agy/mock_agentapi.sh
    ../../tests/fixtures/agy/mock_agy_exit_hang.sh
    ../../tests/fixtures/agy/mock_agy_mcp_ready.sh
    ../../tests/fixtures/agy/mock_agy_tmux_exit_hang.sh
    ../../tools/check-go-sdk-session-store-canary.sh
  ];
in
{
  mux-e2e-shellcheck =
    pkgs.runCommand "check-mux-e2e-shellcheck"
      {
        nativeBuildInputs = [ pkgs.shellcheck ];
      }
      ''
        shellcheck --severity=warning ${pkgs.lib.escapeShellArgs shellcheckScripts}
        touch "$out"
      '';

  agy-workaround-canary =
    pkgs.runCommand "check-agy-workaround-canary"
      {
        nativeBuildInputs = [
          checkAgyWorkaroundsApp
          pkgs.jq
        ];
      }
      ''
        check-agy-workarounds --help > /dev/null
        check-agy-workarounds --dry-run --json | jq --exit-status '.dry_run == true and .exit_code == 0 and (.planned_probes | length) == 9' > /dev/null
        check-agy-workarounds --check exit-hang --dry-run --json | jq --exit-status '.planned_probes[0].name == "exit-hang" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check hook-conversation-service-env --dry-run --json | jq --exit-status '.planned_probes[0].name == "hook-conversation-service-env" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check pre-tool-use-overwrite --dry-run --json | jq --exit-status '.planned_probes[0].name == "pre-tool-use-overwrite" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check hook-user-markdown --dry-run --json | jq --exit-status '.planned_probes[0].name == "hook-user-markdown" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check pre-invocation-terminate-user-markdown --dry-run --json | jq --exit-status '.planned_probes[0].name == "pre-invocation-terminate-user-markdown" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check mcp-push-channel-capability --dry-run --json | jq --exit-status '.planned_probes[0].name == "mcp-push-channel-capability" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check sidecar-agentapi-availability --dry-run --json | jq --exit-status '.planned_probes[0].name == "sidecar-agentapi-availability" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check stdio-background-hints --dry-run --json | jq --exit-status '.planned_probes[0].name == "stdio-background-hints" and (.planned_probes | length) == 1' > /dev/null
        touch "$out"
      '';

  mux-e2e-cli =
    pkgs.runCommand "check-mux-e2e-cli"
      {
        nativeBuildInputs = [
          muxE2eApp
          pkgs.jq
        ];
      }
      ''
        agentelegraph-mux-e2e --help > /dev/null
        agentelegraph-mux-e2e plan --backend tmux --scenario mock --run-id check-tmux --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "tmux"' > /dev/null
        agentelegraph-mux-e2e plan --backend tmux --scenario live --agents agy,claude --run-id check-tmux-live --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "tmux" and .scenario == "live"' > /dev/null
        agentelegraph-mux-e2e --dry-run --backend tmux --scenario mock --run-id check-dry --state-dir "$TMPDIR" > /dev/null
        touch "$out"
      '';
}
