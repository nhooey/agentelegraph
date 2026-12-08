{
  pkgs,
  craneLib,
  commonArgs,
  cargoArtifacts,
  agentelegraph,
  muxE2eApp,
  checkAgyWorkaroundsApp,
  pluginPackages,
  homeManagerModule,
  darwinModule,
  harnessPermissions,
}:
let
  rustChecks = import ./rust.nix {
    inherit
      pkgs
      craneLib
      commonArgs
      cargoArtifacts
      ;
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
      ;
  };
  harnessPermissionsCheck = import ./harness-permissions.nix {
    inherit pkgs harnessPermissions;
  };
in
{
  inherit agentelegraph;
  agentelegraph-mux-e2e = muxE2eApp;
  claude-plugin = pluginPackages.plugin;
  antigravity-plugin = pluginPackages.antigravity-plugin;
  codex-plugin = pluginPackages.codex-plugin;
  opencode-plugin = pluginPackages.opencode-plugin;
  harness-permissions = harnessPermissionsCheck;
}
// rustChecks
// shellChecks
// moduleChecks
