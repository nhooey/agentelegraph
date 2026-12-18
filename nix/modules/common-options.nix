{
  lib,
  pkgs,
  defaultPackage,
}:
let
  inherit (lib)
    concatLists
    concatMap
    concatStringsSep
    foldlAttrs
    getExe
    hasPrefix
    isDerivation
    mapAttrsToList
    mkDefault
    mkEnableOption
    mkIf
    mkOption
    optional
    optionalAttrs
    types
    unique
    ;

  yamlFormat = pkgs.formats.yaml { };

  # Domain-level Nix option keys whose YAML schema names use snake_case.
  # Applied only at the domain object level (never to user plugin aliases or opaque `options` maps).
  domainOptionKeyMap = {
    syncTitle = "sync_title";
  };

  isNonEmptyStr = value: builtins.isString value && builtins.match "[[:space:]]*" value == null;

  isExternalPlugin = value: builtins.isAttrs value && (value._isExternalPlugin or false);

  externalPluginOptions = {
    package = mkOption {
      type = types.nullOr types.package;
      default = null;
      description = "Optional Nix package providing the external plugin executable (resolved via lib.getExe).";
    };

    command = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Executable name or path for the external plugin (defaults to lib.getExe package when package is set).";
    };

    args = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Additional command-line arguments passed to the plugin executable.";
    };

    env = mkOption {
      type = types.attrsOf types.str;
      default = { };
      description = "Extra environment variables merged into the plugin subprocess environment.";
    };

    timeoutMs = mkOption {
      type = types.nullOr types.ints.positive;
      default = null;
      description = "Optional per-request RPC timeout in milliseconds.";
    };

    startup = mkOption {
      type = types.nullOr (
        types.enum [
          "eager"
          "lazy"
        ]
      );
      default = null;
      description = "Optional startup policy for long-lived supervised plugins.";
    };

    restartPolicy = mkOption {
      type = types.nullOr (
        types.enum [
          "on-failure"
          "never"
        ]
      );
      default = null;
      description = "Optional crash-recovery restart policy for long-lived supervised plugins.";
    };

    options = mkOption {
      type = types.attrsOf types.anything;
      default = { };
      description = "Opaque plugin-specific configuration object forwarded verbatim in the initialize handshake.";
    };

    _isExternalPlugin = mkOption {
      type = types.bool;
      default = true;
      internal = true;
      readOnly = true;
      description = "Internal marker identifying external plugin submodule entries.";
    };
  };

  mkExternalPluginSubmodule =
    {
      extraOptions ? { },
      extraModules ? [ ],
    }:
    types.submodule (
      [
        (
          { config, ... }:
          {
            options = externalPluginOptions // extraOptions;

            config = mkIf (config.package != null) {
              command = mkDefault (getExe config.package);
            };
          }
        )
      ]
      ++ extraModules
    );

  serializePluginEntry =
    plugin:
    let
      kind = plugin.kind or "external";
    in
    if kind == "external" then
      {
        inherit kind;
      }
      // optionalAttrs (plugin.command != null) {
        inherit (plugin) command;
      }
      // optionalAttrs (plugin.args != [ ]) {
        inherit (plugin) args;
      }
      // optionalAttrs (plugin.env != { }) {
        inherit (plugin) env;
      }
      // optionalAttrs (plugin.timeoutMs != null) {
        timeout_ms = plugin.timeoutMs;
      }
      // optionalAttrs (plugin.startup != null) {
        inherit (plugin) startup;
      }
      // optionalAttrs (plugin.restartPolicy != null) {
        restart_policy = plugin.restartPolicy;
      }
      // optionalAttrs (plugin.options != { }) {
        inherit (plugin) options;
      }
    else
      {
        inherit kind;
      }
      // optionalAttrs (plugin.options != { }) {
        inherit (plugin) options;
      };

  renderPluginAttrset =
    depth: attrs:
    foldlAttrs (
      acc: name: value:
      if hasPrefix "_" name || value == null then
        acc
      else
        let
          outputName = if depth == 1 then domainOptionKeyMap.${name} or name else name;
          rendered =
            if isExternalPlugin value then
              serializePluginEntry value
            else if builtins.isAttrs value && !isDerivation value then
              renderPluginAttrset (depth + 1) value
            else
              value;
          shouldOmit = builtins.isAttrs rendered && !isDerivation rendered && rendered == { };
        in
        if shouldOmit then acc else acc // { ${outputName} = rendered; }
    ) { } attrs;

  collectExternalPlugins =
    path: value:
    if isExternalPlugin value then
      [
        {
          inherit path;
          plugin = value;
        }
      ]
    else if builtins.isAttrs value && !isDerivation value then
      concatLists (
        mapAttrsToList (
          name: child: if hasPrefix "_" name then [ ] else collectExternalPlugins (path ++ [ name ]) child
        ) value
      )
    else
      [ ];

  mkExternalPluginAssertions =
    path: plugin:
    let
      optionPath = concatStringsSep "." path;
      kind = plugin.kind or "external";
      expectedCommand = if plugin.package != null then getExe plugin.package else "";
      hasExternalFields =
        plugin.package != null
        || plugin.command != null
        || plugin.args != [ ]
        || plugin.env != { }
        || plugin.timeoutMs != null
        || plugin.startup != null
        || plugin.restartPolicy != null;
    in
    if kind == "external" then
      [
        {
          assertion = isNonEmptyStr plugin.command;
          message = "${optionPath} must set either `package` or a non-empty `command`.";
        }
        {
          assertion =
            plugin.package == null || !isNonEmptyStr plugin.command || plugin.command == expectedCommand;
          message = "${optionPath} sets both `package` and a conflicting `command` (${toString plugin.command} != ${expectedCommand}); set either `package` or `command`.";
        }
      ]
    else
      [
        {
          assertion = !hasExternalFields;
          message = "${optionPath} has `kind = \"${kind}\"` and must not set external-plugin fields (`package`, `command`, `args`, `env`, `timeoutMs`, `startup`, or `restartPolicy`).";
        }
      ];

  mkSystemConfigFile =
    cfg:
    let
      renderedPlugins = renderPluginAttrset 0 (cfg.plugins or { });
    in
    if renderedPlugins == { } then
      null
    else
      yamlFormat.generate "agentelegraph-system-config.yaml" {
        plugins = renderedPlugins;
      };

  mkPluginPackages =
    cfg:
    unique (
      concatMap (entry: optional (entry.plugin.package != null) entry.plugin.package) (
        collectExternalPlugins [ "services" "agentelegraph" "plugins" ] (cfg.plugins or { })
      )
    );

  mkAssertions =
    cfg:
    concatMap (entry: mkExternalPluginAssertions entry.path entry.plugin) (
      collectExternalPlugins [ "services" "agentelegraph" "plugins" ] (cfg.plugins or { })
    );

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
    ++ optional (cfg.dbPath != null) "--db-path"
    ++ optional (cfg.dbPath != null) cfg.dbPath
    ++ optional (cfg.ttlSeconds != null) "--ttl-seconds"
    ++ optional (cfg.ttlSeconds != null) (toString cfg.ttlSeconds)
    ++ optional (cfg.logLevel != null) "--log-level"
    ++ optional (cfg.logLevel != null) cfg.logLevel
    ++ cfg.extraArgs;
in
{
  inherit
    mkAssertions
    mkExternalPluginSubmodule
    mkPluginPackages
    mkProgramArguments
    mkSystemConfigFile
    ;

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

    plugins = mkOption {
      type = types.submodule {
        options = { };
      };
      default = { };
      description = "Structured plugin configuration serialized into the generated --system-config YAML file.";
    };
  };
}
