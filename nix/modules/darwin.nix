defaultPackage:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  common = import ./common-options.nix {
    inherit lib pkgs;
    defaultPackage = defaultPackage pkgs.stdenv.hostPlatform.system;
  };
  cfg = config.services.agentelegraph;
in
{
  options.services.agentelegraph = common.mkOptions;

  config = lib.mkIf cfg.enable {
    assertions = common.mkAssertions cfg;

    environment.systemPackages = [ cfg.package ] ++ common.mkPluginPackages cfg;

    launchd.user.agents.agentelegraph = {
      serviceConfig = common.mkLaunchdServiceConfig cfg;
    };
  };
}
