{
  lib,
  pkgs,
  defaultPackage,
}:
let
  inherit (lib)
    getExe
    optional
    optionalAttrs
    ;

  validators = import ./common/validators.nix { inherit lib; };
  submodules = import ./common/submodules.nix { inherit lib; };
  options = import ./common/options.nix {
    inherit lib defaultPackage submodules;
  };
  render = import ./common/render.nix {
    inherit lib pkgs;
  };
  assertions = import ./common/assertions.nix {
    inherit lib validators;
  };

  inherit (options) mkOptions;
  inherit (render) mkSystemConfigFile;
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
    ++ optional (systemConfigFile != null) "--system-config"
    ++ optional (systemConfigFile != null) "${systemConfigFile}"
    ++ optional (cfg.configFile != null) "--config"
    ++ optional (cfg.configFile != null) "${cfg.configFile}"
    ++ optional (cfg.host != null) "--host"
    ++ optional (cfg.host != null) cfg.host
    ++ optional (cfg.port != null) "--port"
    ++ optional (cfg.port != null) (toString cfg.port)
    ++ optional (cfg.mcpPath != null) "--mcp-path"
    ++ optional (cfg.mcpPath != null) cfg.mcpPath
    ++ optional (cfg.ttlSeconds != null) "--ttl-seconds"
    ++ optional (cfg.ttlSeconds != null) (toString cfg.ttlSeconds)
    ++ optional (cfg.logLevel != null) "--log-level"
    ++ optional (cfg.logLevel != null) cfg.logLevel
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
    mkSystemConfigFile
    ;
}
