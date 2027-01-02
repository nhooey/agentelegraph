defaultPackage:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib)
    concatMapStringsSep
    mkIf
    replaceStrings
    ;

  common = import ./common-options.nix {
    inherit lib pkgs;
    defaultPackage = defaultPackage pkgs.stdenv.hostPlatform.system;
  };
  cfg = config.services.agentelegraph;
  systemConfigFile = common.mkSystemConfigFile cfg;
  escapeSystemdExecArg = arg: replaceStrings [ "%" "$" ] [ "%%" "$$" ] (builtins.toJSON arg);
in
{
  options.services.agentelegraph = common.mkOptions;

  config = mkIf cfg.enable {
    assertions = common.mkAssertions cfg;

    home = {
      packages = [ cfg.package ];
      sessionVariables = mkIf (systemConfigFile != null) {
        AGENTELEGRAPH_SYSTEM_CONFIG = "${config.xdg.configHome}/agentelegraph/system.yaml";
      };
    };

    xdg.configFile = mkIf (systemConfigFile != null) {
      "agentelegraph/system.yaml".source = systemConfigFile;
    };

    launchd.agents = mkIf pkgs.stdenv.hostPlatform.isDarwin {
      agentelegraph = {
        enable = true;
        config = common.mkLaunchdServiceConfig cfg;
      };
    };

    systemd.user.services = mkIf pkgs.stdenv.hostPlatform.isLinux {
      agentelegraph = {
        Unit = {
          Description = "agentelegraph Streamable HTTP MCP broker";
          After = [ "network-online.target" ];
        };
        Service = {
          Type = "simple";
          ExecStart = concatMapStringsSep " " escapeSystemdExecArg (common.mkProgramArguments cfg);
          Restart = "on-failure";
          RestartSec = "1s";
        };
        Install = {
          WantedBy = [ "default.target" ];
        };
      };
    };
  };
}
