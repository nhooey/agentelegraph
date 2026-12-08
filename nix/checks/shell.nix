{
  pkgs,
  muxE2eApp,
  checkAgyWorkaroundsApp,
}:
let
  shellcheckScripts = [
    ../../tools/agentelegraph-mux-e2e
    ../../tools/lib/role_launcher.sh
    ../../tools/lib/mux_tmux.sh
    ../../tools/lib/mux_cmux.sh
    ../../tools/lib/state_io.sh
    ../../tools/lib/reconcile.sh
    ../../tools/lib/verify.sh
    ../../tools/lib/teardown.sh
    ../../tests/fixtures/launch/launch_path_trap.sh
    ../../tests/fixtures/launch/launch_target_ok.sh
    ../../tests/fixtures/launch/launch_healthy_ok.sh
    ../../tests/fixtures/launch/stalled_broker.sh
    ../../tests/fixtures/mux/test_cmux_adapter.sh
    ../../tests/fixtures/mux/test_ink_prompt_regexes.sh
    ../../tests/fixtures/agy/mock_agy_exit_hang.sh
    ../../tests/fixtures/agy/mock_agy_mcp_ready.sh
    ../../tests/fixtures/agy/mock_agy_tmux_exit_hang.sh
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
        check-agy-workarounds --dry-run --json | jq --exit-status '.dry_run == true and .exit_code == 0 and (.planned_probes | length) == 4' > /dev/null
        check-agy-workarounds --check exit-hang --dry-run --json | jq --exit-status '.planned_probes[0].name == "exit-hang" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check hook-conversation-service-env --dry-run --json | jq --exit-status '.planned_probes[0].name == "hook-conversation-service-env" and (.planned_probes | length) == 1' > /dev/null
        check-agy-workarounds --check pre-tool-use-updated-input --dry-run --json | jq --exit-status '.planned_probes[0].name == "pre-tool-use-updated-input" and (.planned_probes | length) == 1' > /dev/null
        touch "$out"
      '';

  mux-e2e-cli =
    pkgs.runCommand "check-mux-e2e-cli"
      {
        nativeBuildInputs = [
          muxE2eApp
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        agentelegraph-mux-e2e --help > /dev/null
        agentelegraph-mux-e2e plan --backend tmux --scenario mock --run-id check-tmux --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "tmux"' > /dev/null
        agentelegraph-mux-e2e plan --backend cmux --scenario live --agents agy,claude --run-id check-cmux --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "cmux"' > /dev/null
        agentelegraph-mux-e2e --dry-run --backend tmux --scenario mock --run-id check-dry --state-dir "$TMPDIR" > /dev/null
        touch "$out"
      '';
}
