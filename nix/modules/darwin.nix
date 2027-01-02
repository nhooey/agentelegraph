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
  systemConfigFile = common.mkSystemConfigFile cfg;
in
{
  options.services.agentelegraph = common.mkOptions;

  config = lib.mkIf cfg.enable {
    assertions = common.mkAssertions cfg;

    environment = {
      systemPackages = [ cfg.package ];
      etc = lib.mkIf (systemConfigFile != null) {
        "agentelegraph/config.yaml".source = systemConfigFile;
      };
    };

    launchd.user.agents.agentelegraph = {
      serviceConfig = common.mkLaunchdServiceConfig cfg;
    };
  };
}
