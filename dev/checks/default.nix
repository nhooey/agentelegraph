{
  pkgs,
  goBuild,
  agentelegraph,
  muxE2eApp,
  checkAgyWorkaroundsApp,
  pluginPackages,
  homeManagerModule,
  darwinModule,
  nixosModule,
  harnessPermissions,
}:
let
  goChecks = import ./go.nix {
    inherit pkgs goBuild agentelegraph;
  };
  shellChecks = import ./shell.nix {
    inherit
      pkgs
      muxE2eApp
      checkAgyWorkaroundsApp
      ;
  };
  moduleChecks = import ./modules.nix {
    inherit
      pkgs
      homeManagerModule
      darwinModule
      nixosModule
      ;
  };
  harnessPermissionsCheck = import ./harness-permissions.nix {
    inherit pkgs harnessPermissions;
  };
  opencodeChecks = import ./opencode.nix {
    inherit pkgs;
  };
  agentelegraphBin = pkgs.lib.getExe agentelegraph;
  agentelegraphSlimBin = pkgs.lib.getExe goBuild.slimPackage;
  pluginProxyWiringCheck =
    pkgs.runCommand "check-plugin-proxy-wiring"
      {
        nativeBuildInputs = [ pkgs.jq ];
      }
      ''
        test "$("${agentelegraphBin}" --version)" = "agentelegraph ${goBuild.version}"
        test "$("${agentelegraphSlimBin}" --version)" = "agentelegraph ${goBuild.version}"

        for manifest in \
          "${pluginPackages.antigravity-plugin}/plugin.json" \
          "${pluginPackages.plugin}/.claude-plugin/plugin.json" \
          "${pluginPackages.codex-plugin}/plugin.json" \
          "${pluginPackages.grok-plugin}/plugin.json"; do
          jq --exit-status --arg version "${goBuild.version}" '
            .version == $version
          ' "$manifest" > /dev/null
        done

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .mcpServers.agentelegraph.command == $bin
          and .mcpServers.agentelegraph.args == ["mcp-proxy"]
          and (.mcpServers.agentelegraph | has("url") | not)
        ' "${pluginPackages.plugin}/.mcp.json" > /dev/null

        jq --exit-status '
          .name == "agentelegraph"
          and ."$schema" == "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"
        ' "${pluginPackages.codex-plugin}/plugin.json" > /dev/null

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .mcpServers.agentelegraph.type == "stdio"
          and .mcpServers.agentelegraph.command == $bin
          and .mcpServers.agentelegraph.args == ["mcp-proxy"]
          and (.mcpServers.agentelegraph | has("url") | not)
        ' "${pluginPackages.codex-plugin}/mcp.json" > /dev/null

        jq --exit-status --arg prefix "${agentelegraphBin} hook " '
          (.hooks.SessionStart[0].hooks[0].command | startswith($prefix))
          and (.hooks.UserPromptSubmit[0].hooks[0].command | startswith($prefix))
          and (.hooks.PreToolUse[0].hooks[0].command | startswith($prefix))
          and (.hooks.PostToolUse[0].hooks[0].command | startswith($prefix))
        ' "${pluginPackages.codex-plugin}/hooks/hooks.json" > /dev/null

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .mcpServers.broker.command == $bin
          and .mcpServers.broker.args == ["mcp-proxy"]
          and (.mcpServers.broker | has("url") | not)
          and .mcpServers.broker.timeoutSeconds == -1
          and .mcpServers.broker.tools.register.eager == true
          and .mcpServers.broker.tools.query.eager == true
          and .mcpServers.broker.tools.send.eager == true
          and .mcpServers.broker.tools.revoke.eager == true
          and .mcpServers.broker.tools.wait.eager == true
          and .mcpServers.broker.tools.wait.background == "always"
          and .mcpServers.broker.tools.ack.eager == true
        ' "${pluginPackages.antigravity-plugin}/mcp_config.json" > /dev/null

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .command == $bin
          and .args == ["push-bridge", "--harness", "antigravity-app"]
        ' "${pluginPackages.antigravity-plugin}/sidecars/agentelegraph-push/sidecar.json" > /dev/null

        test -f "${pluginPackages.opencode-plugin}/agentelegraph.ts"
        for helper in types env state envelopes format listener hooks; do
          test -f "${pluginPackages.opencode-plugin}/agentelegraph/$helper.ts"
        done
        grep --fixed-strings --quiet 'export const PLUGIN_VERSION = "${goBuild.version}";' \
          "${pluginPackages.opencode-plugin}/agentelegraph/types.ts"
        test -f "${pluginPackages.opencode-plugin}/skills/agentelegraph/SKILL.md"

        jq --exit-status '
          .name == "agentelegraph"
          and .mcpServers == "./mcp.json"
          and .hooks == "./hooks.json"
        ' "${pluginPackages.grok-plugin}/plugin.json" > /dev/null

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .mcpServers.agentelegraph.type == "stdio"
          and .mcpServers.agentelegraph.command == $bin
          and .mcpServers.agentelegraph.args == ["mcp-proxy"]
          and (.mcpServers.agentelegraph | has("url") | not)
        ' "${pluginPackages.grok-plugin}/mcp.json" > /dev/null

        jq --exit-status --arg bin "${agentelegraphBin}" '
          .hooks.SessionStart[0].hooks[0].command == $bin
          and .hooks.UserPromptSubmit[0].hooks[0].command == $bin
          and .hooks.PreToolUse[0].hooks[0].command == $bin
          and .hooks.PostToolUse[0].hooks[0].command == $bin
        ' "${pluginPackages.grok-plugin}/hooks.json" > /dev/null

        test -f "${pluginPackages.grok-plugin}/skills/agentelegraph/SKILL.md"

        touch "$out"
      '';
in
{
  inherit agentelegraph;
  agentelegraph-slim = goBuild.slimPackage;
  agentelegraph-mux-e2e = muxE2eApp;
  claude-plugin = pluginPackages.plugin;
  antigravity-plugin = pluginPackages.antigravity-plugin;
  codex-plugin = pluginPackages.codex-plugin;
  grok-plugin = pluginPackages.grok-plugin;
  opencode-plugin = pluginPackages.opencode-plugin;
  harness-permissions = harnessPermissionsCheck;
  plugin-proxy-wiring = pluginProxyWiringCheck;
}
// goChecks
// shellChecks
// moduleChecks
// opencodeChecks
