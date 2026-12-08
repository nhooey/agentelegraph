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
    environment.systemPackages = [ cfg.package ];

    launchd.user.agents.agentelegraph = {
      serviceConfig = common.mkLaunchdServiceConfig cfg;
    };
  };
}
