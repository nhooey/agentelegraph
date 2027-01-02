{
  lib,
  pkgs,
  defaultPackage,
}:
let
  inherit (lib)
    getExe
    optionalAttrs
    optionals
    ;

  submodules = import ./common/submodules.nix { inherit lib; };
  options = import ./common/options.nix {
    inherit lib defaultPackage submodules;
  };
  render = import ./common/render.nix {
    inherit lib pkgs;
  };
  assertions = import ./common/assertions.nix {
    inherit lib;
  };

  inherit (options) mkOptions;
  inherit (render) mkRawSystemConfigFile mkSystemConfigAttrs mkSystemConfigFile;
  inherit (assertions) mkAssertions;

  mkProgramArguments =
    cfg:
    let
      systemConfigFile = mkSystemConfigFile cfg;
    in
    [
      (getExe cfg.package)
      "serve"
    ]
    ++ optionals (systemConfigFile != null) [
      "--system-config"
      "${systemConfigFile}"
    ]
    ++ optionals (cfg.configFile != null) [
      "--config"
      "${cfg.configFile}"
    ]
    ++ cfg.extraArgs;

  mkLaunchdServiceConfig =
    cfg:
    {
      Label = "io.github.nhooey.agentelegraph";
      ProgramArguments = mkProgramArguments cfg;
      RunAtLoad = true;
      KeepAlive = {
        SuccessfulExit = false;
      };
    }
    // optionalAttrs (cfg.stdoutLogPath != null) {
      StandardOutPath = cfg.stdoutLogPath;
    }
    // optionalAttrs (cfg.stderrLogPath != null) {
      StandardErrorPath = cfg.stderrLogPath;
    };
in
{
  inherit
    mkAssertions
    mkLaunchdServiceConfig
    mkOptions
    mkProgramArguments
    mkRawSystemConfigFile
    mkSystemConfigAttrs
    mkSystemConfigFile
    ;
}
