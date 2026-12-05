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
      serviceConfig = {
        Label = "io.github.nhooey.agentelegraph";
        ProgramArguments = common.mkProgramArguments cfg;
        RunAtLoad = true;
        KeepAlive = {
          SuccessfulExit = false;
        };
      }
      // lib.optionalAttrs (cfg.stdoutLogPath != null) {
        StandardOutPath = cfg.stdoutLogPath;
      }
      // lib.optionalAttrs (cfg.stderrLogPath != null) {
        StandardErrorPath = cfg.stderrLogPath;
      };
    };
  };
}
