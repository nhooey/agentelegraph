{ lib, defaultPackage }:
let
  inherit (lib)
    mkEnableOption
    mkOption
    optional
    optionalAttrs
    types
    ;

  mkProgramArguments =
    cfg:
    [
      (lib.getExe cfg.package)
      "serve"
    ]
    ++ optional (cfg.configFile != null) "--config"
    ++ optional (cfg.configFile != null) (toString cfg.configFile)
    ++ optional (cfg.host != null) "--host"
    ++ optional (cfg.host != null) cfg.host
    ++ optional (cfg.port != null) "--port"
    ++ optional (cfg.port != null) (toString cfg.port)
    ++ optional (cfg.mcpPath != null) "--mcp-path"
    ++ optional (cfg.mcpPath != null) cfg.mcpPath
    ++ optional (cfg.dbPath != null) "--db-path"
    ++ optional (cfg.dbPath != null) cfg.dbPath
    ++ optional (cfg.ttlSeconds != null) "--ttl-seconds"
    ++ optional (cfg.ttlSeconds != null) (toString cfg.ttlSeconds)
    ++ optional (cfg.logLevel != null) "--log-level"
    ++ optional (cfg.logLevel != null) cfg.logLevel
    ++ cfg.extraArgs;
in
{
  inherit mkProgramArguments;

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

  mkOptions = {
    enable = mkEnableOption "agentelegraph local Streamable HTTP MCP broker";

    package = mkOption {
      type = types.package;
      default = defaultPackage;
      description = "The agentelegraph package providing the broker binary.";
    };

    host = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional loopback bind address override (--host).";
    };

    port = mkOption {
      type = types.nullOr types.port;
      default = null;
      description = "Optional TCP port override (--port).";
    };

    mcpPath = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional Streamable HTTP MCP endpoint path override (--mcp-path).";
    };

    dbPath = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional SQLite database path override (--db-path).";
    };

    ttlSeconds = mkOption {
      type = types.nullOr types.ints.positive;
      default = null;
      description = "Optional session TTL override in seconds (--ttl-seconds).";
    };

    logLevel = mkOption {
      type = types.nullOr (
        types.enum [
          "error"
          "warn"
          "info"
          "debug"
          "trace"
        ]
      );
      default = null;
      description = "Optional log level override (--log-level).";
    };

    configFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "Optional path to a sparse user YAML configuration file (--config).";
    };

    extraArgs = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Extra command-line arguments appended to the broker invocation.";
    };

    stdoutLogPath = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional stdout log file path for the launchd agent.";
    };

    stderrLogPath = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional stderr log file path for the launchd agent.";
    };
  };
}
