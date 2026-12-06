defaultPackage:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  common = import ./common-options.nix {
    inherit lib;
    defaultPackage = defaultPackage pkgs.stdenv.hostPlatform.system;
  };
  cfg = config.services.agentelegraph;
in
{
  options.services.agentelegraph = common.mkOptions;

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    launchd.agents.agentelegraph = {
      enable = true;
      config = common.mkLaunchdServiceConfig cfg;
    };
  };
}
