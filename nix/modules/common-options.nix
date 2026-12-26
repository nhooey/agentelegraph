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
    imap0
    isDerivation
    mapAttrs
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

  staticIdentitySubmodule = types.submodule {
    options = {
      secretEnv = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Environment variable name holding the pre-provisioned session secret (mutually exclusive with secretFile).";
      };

      secretFile = mkOption {
        type = types.nullOr (types.either types.path types.str);
        default = null;
        description = "Filesystem path to a file containing the pre-provisioned session secret (mutually exclusive with secretEnv).";
      };

      description = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional default session description applied when a caller omits description during register.";
      };

      allowTakeover = mkOption {
        type = types.nullOr types.bool;
        default = null;
        description = "Allows presenting the configured secret to immediately supersede an active harness or listener under this session_id.";
      };

      roles = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "Optional role names attached to this permanent identity for role:<name> selectors in policy.grants.";
      };

      wakeCommand = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "Optional argv array executed directly (never shell-interpolated) to wake this identity when a message arrives while no listener is active.";
      };

      wakeCooldownSeconds = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
        description = "Minimum cooldown interval in seconds between wake invocations for this identity (1..=86400).";
      };

      wakeTimeoutSeconds = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
        description = "Maximum wall-clock timeout in seconds before a running wake process is terminated (1..=86400).";
      };

      wakeWorkingDir = mkOption {
        type = types.nullOr (types.either types.path types.str);
        default = null;
        description = "Optional working directory for the spawned wake process (supports leading ~/ expansion).";
      };
    };
  };

  policyGrantSubmodule = types.submodule {
    options = {
      from = mkOption {
        type = types.listOf types.str;
        description = "Non-empty list of sender selectors (role:<name> or session ID / glob pattern).";
      };

      to = mkOption {
        type = types.listOf types.str;
        description = "Non-empty list of recipient selectors (role:<name> or session ID / glob pattern).";
      };

      broadcast = mkOption {
        type = types.nullOr types.bool;
        default = null;
        description = "Grants to_filter broadcast capability for matched pairs.";
      };
    };
  };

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

  renderStaticIdentity =
    identity:
    optionalAttrs (identity.secretEnv != null) {
      secret_env = identity.secretEnv;
    }
    // optionalAttrs (identity.secretFile != null) {
      secret_file = toString identity.secretFile;
    }
    // optionalAttrs (identity.description != null) {
      inherit (identity) description;
    }
    // optionalAttrs (identity.allowTakeover != null) {
      allow_takeover = identity.allowTakeover;
    }
    // optionalAttrs (identity.roles != [ ]) {
      inherit (identity) roles;
    }
    // optionalAttrs (identity.wakeCommand != [ ]) {
      wake_command = identity.wakeCommand;
    }
    // optionalAttrs (identity.wakeCooldownSeconds != null) {
      wake_cooldown_seconds = identity.wakeCooldownSeconds;
    }
    // optionalAttrs (identity.wakeTimeoutSeconds != null) {
      wake_timeout_seconds = identity.wakeTimeoutSeconds;
    }
    // optionalAttrs (identity.wakeWorkingDir != null) {
      wake_working_dir = toString identity.wakeWorkingDir;
    };

  renderSessions =
    sessions:
    optionalAttrs (sessions.ttlSeconds != null) {
      ttl_seconds = sessions.ttlSeconds;
    }
    // optionalAttrs (sessions.maxWaitSeconds != null) {
      max_wait_seconds = sessions.maxWaitSeconds;
    }
    // optionalAttrs (sessions.identities != { }) {
      identities = mapAttrs (_: renderStaticIdentity) sessions.identities;
    };

  renderMessages =
    messages:
    optionalAttrs (messages.defaultAckTimeoutSeconds != null) {
      default_ack_timeout_seconds = messages.defaultAckTimeoutSeconds;
    }
    // optionalAttrs (messages.redeliverOnAckTimeout != null) {
      redeliver_on_ack_timeout = messages.redeliverOnAckTimeout;
    }
    // optionalAttrs (messages.maxDeliveryAttempts != null) {
      max_delivery_attempts = messages.maxDeliveryAttempts;
    }
    // optionalAttrs (messages.defaultUnreadAlertAfterSeconds != null) {
      default_unread_alert_after_seconds = messages.defaultUnreadAlertAfterSeconds;
    }
    // optionalAttrs (messages.unreadAlertPollIntervalMs != null) {
      unread_alert_poll_interval_ms = messages.unreadAlertPollIntervalMs;
    };

  renderPolicyGrant =
    grant:
    {
      inherit (grant) from to;
    }
    // optionalAttrs (grant.broadcast != null) {
      inherit (grant) broadcast;
    };

  renderPolicy =
    policy:
    optionalAttrs (policy.enforce != null) {
      inherit (policy) enforce;
    }
    // optionalAttrs (policy.grants != [ ]) {
      grants = map renderPolicyGrant policy.grants;
    };

  displayOptionKeyMap = {
    registerPrefix = "register_prefix";
    inboundPrefix = "inbound_prefix";
    outboundPrefix = "outbound_prefix";
    sessionsPrefix = "sessions_prefix";
    unreadAlertPrefix = "unread_alert_prefix";
    sessionEmoji = "session_emoji";
    threadEmoji = "thread_emoji";
    sequenceEmoji = "sequence_emoji";
    fieldConnector = "field_connector";
    groupSeparator = "group_separator";
    quoteThread = "quote_thread";
    underlineHeaders = "underline_headers";
    underlineChar = "underline_char";
    frameBody = "frame_body";
    ruleMaxWidth = "rule_max_width";
    ruleFallbackWidth = "rule_fallback_width";
    programmaticRender = "programmatic_render";
    outboundUnreadFooter = "outbound_unread_footer";
    outboundUnreadMinAgeSeconds = "outbound_unread_min_age_seconds";
    outboundUnreadMaxItems = "outbound_unread_max_items";
    inboundUnreadFooter = "inbound_unread_footer";
  };

  renderDisplay =
    display:
    foldlAttrs (
      acc: name: value:
      if hasPrefix "_" name || value == null then
        acc
      else
        acc // { ${displayOptionKeyMap.${name} or name} = value; }
    ) { } display;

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

  mkIdentityAssertions =
    name: identity:
    let
      optionPath = "services.agentelegraph.sessions.identities.${name}";
      hasSecretEnv = identity.secretEnv != null && isNonEmptyStr identity.secretEnv;
      hasSecretFile = identity.secretFile != null && isNonEmptyStr (toString identity.secretFile);
      bothSet = identity.secretEnv != null && identity.secretFile != null;
    in
    [
      {
        assertion = !bothSet;
        message = "${optionPath} must not set both `secretEnv` and `secretFile`; specify exactly one.";
      }
      {
        assertion = bothSet || hasSecretEnv || hasSecretFile;
        message = "${optionPath} must set either a non-empty `secretEnv` or `secretFile`.";
      }
    ]
    ++ optional (identity.wakeCooldownSeconds != null) {
      assertion = identity.wakeCooldownSeconds <= 86400;
      message = "${optionPath}.wakeCooldownSeconds must be <= 86400.";
    }
    ++ optional (identity.wakeTimeoutSeconds != null) {
      assertion = identity.wakeTimeoutSeconds <= 86400;
      message = "${optionPath}.wakeTimeoutSeconds must be <= 86400.";
    };

  mkMessagesAssertions =
    messages:
    optional (messages.defaultAckTimeoutSeconds != null) {
      assertion = messages.defaultAckTimeoutSeconds <= 86400;
      message = "services.agentelegraph.messages.defaultAckTimeoutSeconds must be <= 86400.";
    }
    ++ optional (messages.unreadAlertPollIntervalMs != null) {
      assertion = messages.unreadAlertPollIntervalMs >= 100;
      message = "services.agentelegraph.messages.unreadAlertPollIntervalMs must be >= 100.";
    };

  mkPolicyAssertions =
    policy:
    concatLists (
      imap0 (idx: grant: [
        {
          assertion = grant.from != [ ];
          message = "services.agentelegraph.policy.grants[${toString idx}].from must not be empty.";
        }
        {
          assertion = grant.to != [ ];
          message = "services.agentelegraph.policy.grants[${toString idx}].to must not be empty.";
        }
      ]) policy.grants
    );

  mkSystemConfigAttrs =
    cfg:
    let
      renderedPlugins = renderPluginAttrset 0 (cfg.plugins or { });
      renderedSessions = renderSessions (cfg.sessions or { });
      renderedMessages = renderMessages (cfg.messages or { });
      renderedPolicy = renderPolicy (cfg.policy or { });
      renderedDisplay = renderDisplay (cfg.display or { });
    in
    optionalAttrs (renderedPlugins != { }) { plugins = renderedPlugins; }
    // optionalAttrs (renderedSessions != { }) { sessions = renderedSessions; }
    // optionalAttrs (renderedMessages != { }) { messages = renderedMessages; }
    // optionalAttrs (renderedPolicy != { }) { policy = renderedPolicy; }
    // optionalAttrs (renderedDisplay != { }) { display = renderedDisplay; };

  mkSystemConfigFile =
    cfg:
    let
      attrs = mkSystemConfigAttrs cfg;
    in
    if attrs == { } then null else yamlFormat.generate "agentelegraph-system-config.yaml" attrs;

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
    )
    ++ concatLists (mapAttrsToList mkIdentityAssertions (cfg.sessions.identities or { }))
    ++ mkMessagesAssertions (cfg.messages or { })
    ++ mkPolicyAssertions (cfg.policy or { });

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
        options = {
          storage = {
            backend = mkOption {
              type = types.nullOr types.str;
              default = null;
              description = "Active storage backend alias selected from plugins.storage.backends.";
            };

            backends = mkOption {
              type = types.attrsOf (mkExternalPluginSubmodule {
                extraOptions.kind = mkOption {
                  type = types.enum [
                    "sqlite"
                    "external"
                  ];
                  default = "external";
                  description = "Storage backend kind (sqlite or external).";
                };
              });
              default = { };
              description = "Named storage backend definitions keyed by alias.";
            };
          };

          multiplexer = {
            syncTitle = mkOption {
              type = types.nullOr types.bool;
              default = null;
              description = "Synchronizes the terminal or multiplexer title with the resolved session name.";
            };

            fallback = mkOption {
              type = types.nullOr (
                types.enum [
                  "osc2"
                  "none"
                ]
              );
              default = null;
              description = "Fallback title mechanism when no configured multiplexer plugin matches detect.";
            };

            order = mkOption {
              type = types.nullOr (types.listOf types.str);
              default = null;
              description = "Ordered priority list of multiplexer plugin aliases tried during detect.";
            };

            plugins = mkOption {
              type = types.attrsOf (mkExternalPluginSubmodule { });
              default = { };
              description = "Named multiplexer plugin definitions keyed by alias.";
            };
          };
        };
      };
      default = { };
      description = "Structured plugin configuration serialized into the generated --system-config YAML file.";
    };

    sessions = mkOption {
      type = types.submodule {
        options = {
          ttlSeconds = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Duration in seconds after a session's last heartbeat before it is considered stale.";
          };

          maxWaitSeconds = mkOption {
            type = types.nullOr types.ints.unsigned;
            default = null;
            description = "Upper bound in seconds on wait blocking duration (0 disables the cap).";
          };

          identities = mkOption {
            type = types.attrsOf staticIdentitySubmodule;
            default = { };
            description = "Permanent named bot identities keyed by session_id with secret references (secretEnv or secretFile).";
          };
        };
      };
      default = { };
      description = "Session liveness, wait, and permanent bot identity settings serialized into --system-config.";
    };

    messages = mkOption {
      type = types.submodule {
        options = {
          defaultAckTimeoutSeconds = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Default acknowledgment lease timeout in seconds when require_ack is true (1..=86400).";
          };

          redeliverOnAckTimeout = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Opt-in flag to re-queue expired pre-start require_ack messages on wait.";
          };

          maxDeliveryAttempts = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Maximum total delivery attempts before ack-timeout redelivery stops.";
          };

          defaultUnreadAlertAfterSeconds = mkOption {
            type = types.nullOr types.ints.unsigned;
            default = null;
            description = "Default unread-timeout alert delay in seconds (0 disables default alerts).";
          };

          unreadAlertPollIntervalMs = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Upper bound in milliseconds on how often the unread-alert sweeper polls storage (>= 100).";
          };
        };
      };
      default = { };
      description = "Message delivery, acknowledgment lease, redelivery, and unread-alert settings serialized into --system-config.";
    };

    policy = mkOption {
      type = types.submodule {
        options = {
          enforce = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Enables strict default-deny enforcement even when grants is empty.";
          };

          grants = mkOption {
            type = types.listOf policyGrantSubmodule;
            default = [ ];
            description = "Purely additive messaging grants connecting from selectors to to selectors.";
          };
        };
      };
      default = { };
      description = "Messaging ACL and to_filter broadcast policy settings serialized into --system-config.";
    };

    display = mkOption {
      type = types.submodule {
        options = {
          registerPrefix = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Non-empty prefix rendered before session registration status lines.";
          };

          inboundPrefix = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Non-empty prefix rendered before inbound peer messages.";
          };

          outboundPrefix = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Non-empty prefix rendered before outbound peer messages.";
          };

          sessionsPrefix = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Non-empty prefix rendered before active session listings.";
          };

          unreadAlertPrefix = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Non-empty prefix rendered before unread-timeout alert banners.";
          };

          sessionEmoji = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Emoji denoter placed before session identifiers and counts.";
          };

          threadEmoji = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Emoji denoter placed before thread subjects.";
          };

          sequenceEmoji = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Emoji denoter placed before message sequence IDs.";
          };

          fieldConnector = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Light connector placed between an emoji denoter and its value.";
          };

          groupSeparator = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Separator placed between metadata groups in a message header.";
          };

          quoteThread = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Wrap thread subjects in double quotes.";
          };

          underlineHeaders = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Render a decorative underline beneath message headers.";
          };

          underlineChar = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Single character repeated to draw header underlines and card rules.";
          };

          frameBody = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Frame message cards using Markdown blockquotes and terminal boxes.";
          };

          ruleMaxWidth = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Maximum visible width in columns for rules and borders (>= 20).";
          };

          ruleFallbackWidth = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Fallback width in columns when terminal width is unknown (>= 20).";
          };

          programmaticRender = mkOption {
            type = types.nullOr (
              types.enum [
                "auto"
                "always"
                "never"
              ]
            );
            default = null;
            description = "Controls whether harnesses with programmatic display support suppress verbatim rendered echoes.";
          };

          outboundUnreadFooter = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Appends a compact unread-outbound awareness footer below rendered tool output.";
          };

          outboundUnreadMinAgeSeconds = mkOption {
            type = types.nullOr types.ints.unsigned;
            default = null;
            description = "Minimum age in whole seconds before a pending outbound message appears in the awareness footer.";
          };

          outboundUnreadMaxItems = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Maximum number of pending outbound messages shown in the awareness footer (>= 1).";
          };

          inboundUnreadFooter = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Appends a compact unread-inbound awareness count below rendered tool output.";
          };
        };
      };
      default = { };
      description = "Message and session list display formatting settings serialized into --system-config.";
    };
  };
}
