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
    hasInfix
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
    toIntBase10
    types
    unique
    ;

  yamlFormat = pkgs.formats.yaml { };

  # Domain-level Nix option keys whose YAML schema names use snake_case.
  # Applied only at the domain object level (never to user plugin aliases or opaque `options` maps).
  domainOptionKeyMap = {
    syncTitle = "sync_title";
  };

  defaultFederationInitialBackoffMs = 500;
  defaultFederationMaxBackoffMs = 30000;
  maxFederationConcurrentPeers = 256;
  maxFederationRequestTimeoutMs = 300000;
  maxFederationBackoffMs = 3600000;
  maxFederationRelayPullIntervalSeconds = 86400;

  isNonEmptyStr = value: builtins.isString value && builtins.match "[[:space:]]*" value == null;

  hasNoWhitespaceOrControl =
    value: builtins.isString value && builtins.match "[^[:space:][:cntrl:]]+" value != null;

  isValidEnvVarName =
    value: builtins.isString value && builtins.match "[^[:space:][:cntrl:]=]+" value != null;

  isValidNodeId =
    value:
    builtins.isString value
    && builtins.stringLength value >= 1
    && builtins.stringLength value <= 63
    && builtins.match "[a-z0-9]([a-z0-9-]*[a-z0-9])?" value != null;

  isValidPortStr =
    portStr:
    builtins.isString portStr
    && builtins.match "[0-9]+" portStr != null
    && builtins.stringLength portStr <= 5
    && (
      let
        port = toIntBase10 portStr;
      in
      port >= 1 && port <= 65535
    );

  isValidPeerUrl =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(https?)://(.*)" raw;
        rest = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
        slashMatch = builtins.match "([^/]*)(/.*)?" rest;
        authority = if slashMatch == null then "" else builtins.elemAt slashMatch 0;
        hasForbiddenChars = hasInfix "?" rest || hasInfix "#" rest || hasInfix "\\" rest;
        hasUserinfo = hasInfix "@" authority;
        ipv6Match = builtins.match "([0-9A-Fa-f:.]+)](:([0-9]+))?" (lib.removePrefix "[" authority);
        hostPortMatch = builtins.match "([A-Za-z0-9.-]+)(:([0-9]+))?" authority;
        validIpv6Authority =
          ipv6Match != null
          && hasInfix ":" (builtins.elemAt ipv6Match 0)
          && (
            let
              portCapture = builtins.elemAt ipv6Match 2;
            in
            portCapture == null || isValidPortStr portCapture
          );
        validHostAuthority =
          !(hasInfix "[" authority)
          && !(hasInfix "]" authority)
          && hostPortMatch != null
          && (
            let
              host = builtins.elemAt hostPortMatch 0;
              portCapture = builtins.elemAt hostPortMatch 2;
            in
            builtins.match "[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?" host != null
            && (portCapture == null || isValidPortStr portCapture)
          );
      in
      schemeMatch != null
      && !hasForbiddenChars
      && authority != ""
      && !hasUserinfo
      && (if hasPrefix "[" authority then validIpv6Authority else validHostAuthority)
    );

  isValidLeafUrl =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(nats|tls)://(.*)" raw;
        rest = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
        hasForbiddenChars =
          hasInfix "/" rest || hasInfix "?" rest || hasInfix "#" rest || hasInfix "\\" rest;
        hasUserinfo = hasInfix "@" rest;
        ipv6Match = builtins.match "([0-9A-Fa-f:.]+)]:([0-9]+)" (lib.removePrefix "[" rest);
        hostPortMatch = builtins.match "([A-Za-z0-9.-]+):([0-9]+)" rest;
        validIpv6Authority =
          ipv6Match != null
          && hasInfix ":" (builtins.elemAt ipv6Match 0)
          && isValidPortStr (builtins.elemAt ipv6Match 1);
        validHostAuthority =
          !(hasInfix "[" rest)
          && !(hasInfix "]" rest)
          && hostPortMatch != null
          && (
            let
              host = builtins.elemAt hostPortMatch 0;
              portCapture = builtins.elemAt hostPortMatch 1;
            in
            builtins.match "[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?" host != null && isValidPortStr portCapture
          );
      in
      schemeMatch != null
      && !hasForbiddenChars
      && rest != ""
      && !hasUserinfo
      && (if hasPrefix "[" rest then validIpv6Authority else validHostAuthority)
    );

  isValidStreamName = value: builtins.isString value && builtins.match "[A-Za-z0-9_-]+" value != null;

  isValidRetentionDuration =
    value:
    builtins.isString value
    && (
      value == "0" || builtins.match "\\+?([0-9]+(\\.[0-9]+)?(ns|us|µs|μs|ms|s|m|h|d))+" value != null
    );

  isPositiveRetentionDuration =
    value: isValidRetentionDuration value && builtins.match ".*[1-9].*" value != null;

  isValidOrigin =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(https?)://(.+)" raw;
        authority = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
      in
      schemeMatch != null
      && !(hasInfix "/" authority)
      && !(hasInfix "?" authority)
      && !(hasInfix "#" authority)
    );

  isStorePathStr = value: hasPrefix builtins.storeDir (toString value);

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

  federationPeerSubmodule = types.submodule {
    options = {
      url = mkOption {
        type = types.str;
        description = "Base http:// or https:// endpoint URL of the remote peer broker (no embedded credentials, query, or fragment).";
      };

      leafUrl = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional explicit NATS Leaf Node dial URL (nats://host:port or tls://host:port; no embedded credentials, path, query, or fragment).";
      };

      secretEnv = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Environment variable name holding the per-peer shared bearer secret (mutually exclusive with secretFile).";
      };

      secretFile = mkOption {
        type = types.nullOr (types.either types.path types.str);
        default = null;
        description = "Filesystem path to a file containing the per-peer shared bearer secret (mutually exclusive with secretEnv; must not reside in the Nix store).";
      };

      via = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional relay peer alias from federation.peers used when direct delivery fails or is bypassed.";
      };

      trustedRelay = mkOption {
        type = types.bool;
        default = false;
        description = "Trusts this peer to relay envelopes originating from nodes listed in relayForNodes.";
      };

      relayForNodes = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "Allow-list of origin node IDs this trustedRelay = true peer is permitted to forward on behalf of.";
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

  renderServer =
    server:
    optionalAttrs (server.allowedHosts != [ ]) {
      allowed_hosts = server.allowedHosts;
    }
    // optionalAttrs (server.allowedOrigins != [ ]) {
      allowed_origins = server.allowedOrigins;
    }
    // optionalAttrs (server.adminTokenEnv != null) {
      admin_token_env = server.adminTokenEnv;
    }
    // optionalAttrs (server.adminTokenFile != null) {
      admin_token_file = toString server.adminTokenFile;
    };

  renderNode =
    node:
    optionalAttrs (node.id != null) {
      inherit (node) id;
    };

  renderFederationPeer =
    peer:
    {
      inherit (peer) url;
    }
    // optionalAttrs ((peer.leafUrl or null) != null) {
      leaf_url = peer.leafUrl;
    }
    // optionalAttrs (peer.secretEnv != null) {
      secret_env = peer.secretEnv;
    }
    // optionalAttrs (peer.secretFile != null) {
      secret_file = toString peer.secretFile;
    }
    // optionalAttrs (peer.via != null) {
      inherit (peer) via;
    }
    // optionalAttrs peer.trustedRelay {
      trusted_relay = true;
    }
    // optionalAttrs (peer.relayForNodes != [ ]) {
      relay_for_nodes = peer.relayForNodes;
    };

  renderFederationNats =
    nats:
    optionalAttrs ((nats.leafPort or null) != null) {
      leaf_port = nats.leafPort;
    }
    // optionalAttrs ((nats.storeDir or null) != null) {
      store_dir = toString nats.storeDir;
    }
    // optionalAttrs ((nats.maxBytes or null) != null) {
      max_bytes = nats.maxBytes;
    }
    // optionalAttrs ((nats.dupWindowSeconds or null) != null) {
      dup_window_seconds = nats.dupWindowSeconds;
    };

  renderFederation =
    federation:
    let
      renderedNats = renderFederationNats (federation.nats or { });
    in
    optionalAttrs (federation.mode != null) {
      inherit (federation) mode;
    }
    // optionalAttrs (federation.peers != { }) {
      peers = mapAttrs (_: renderFederationPeer) federation.peers;
    }
    // optionalAttrs (federation.defaultRelay != null) {
      default_relay = federation.defaultRelay;
    }
    // optionalAttrs (federation.maxConcurrentPeers != null) {
      max_concurrent_peers = federation.maxConcurrentPeers;
    }
    // optionalAttrs (federation.requestTimeoutMs != null) {
      request_timeout_ms = federation.requestTimeoutMs;
    }
    // optionalAttrs (federation.initialBackoffMs != null) {
      initial_backoff_ms = federation.initialBackoffMs;
    }
    // optionalAttrs (federation.maxBackoffMs != null) {
      max_backoff_ms = federation.maxBackoffMs;
    }
    // optionalAttrs (federation.relayPullIntervalSeconds != null) {
      relay_pull_interval_seconds = federation.relayPullIntervalSeconds;
    }
    // optionalAttrs (renderedNats != { }) {
      nats = renderedNats;
    };

  renderTailscale =
    tailscale:
    optionalAttrs (tailscale.enabled or false) {
      enabled = true;
    }
    // optionalAttrs ((tailscale.hostname or null) != null) {
      inherit (tailscale) hostname;
    }
    // optionalAttrs ((tailscale.stateDir or null) != null) {
      state_dir = toString tailscale.stateDir;
    }
    // optionalAttrs ((tailscale.authKeyEnv or null) != null) {
      auth_key_env = tailscale.authKeyEnv;
    }
    // optionalAttrs ((tailscale.authKeyFile or null) != null) {
      auth_key_file = toString tailscale.authKeyFile;
    }
    // optionalAttrs ((tailscale.ephemeral or null) != null) {
      inherit (tailscale) ephemeral;
    }
    // optionalAttrs ((tailscale.controlUrl or null) != null) {
      control_url = tailscale.controlUrl;
    }
    // optionalAttrs ((tailscale.serveHttp or null) != null) {
      serve_http = tailscale.serveHttp;
    }
    // optionalAttrs ((tailscale.serveTls or null) != null) {
      serve_tls = tailscale.serveTls;
    }
    // optionalAttrs ((tailscale.grantCapability or null) != null) {
      grant_capability = tailscale.grantCapability;
    };

  archiveRuleSubmodule = types.submodule {
    options = {
      matchSession = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional glob pattern matched against message from_session or to_session.";
      };

      matchThread = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional glob pattern matched against message thread_id.";
      };

      whenAge = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Optional minimum message age duration (supports d day suffix and Go duration units).";
      };

      whenCount = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
        description = "Optional active message count threshold (>= 1).";
      };

      whenSizeBytes = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
        description = "Optional active storage size threshold in bytes (>= 1).";
      };
    };
  };

  renderStorageArchiveRule =
    rule:
    optionalAttrs ((rule.matchSession or null) != null) {
      match_session = rule.matchSession;
    }
    // optionalAttrs ((rule.matchThread or null) != null) {
      match_thread = rule.matchThread;
    }
    // optionalAttrs ((rule.whenAge or null) != null) {
      when_age = rule.whenAge;
    }
    // optionalAttrs ((rule.whenCount or null) != null) {
      when_count = rule.whenCount;
    }
    // optionalAttrs ((rule.whenSizeBytes or null) != null) {
      when_size_bytes = rule.whenSizeBytes;
    };

  renderStorageArchive =
    archive:
    optionalAttrs ((archive.enabled or null) != null) {
      inherit (archive) enabled;
    }
    // optionalAttrs ((archive.dir or null) != null) {
      dir = toString archive.dir;
    }
    // optionalAttrs ((archive.includeInQueries or null) != null) {
      include_in_queries = archive.includeInQueries;
    }
    // optionalAttrs ((archive.minAge or null) != null) {
      min_age = archive.minAge;
    }
    // optionalAttrs ((archive.maxAge or null) != null) {
      max_age = archive.maxAge;
    }
    // optionalAttrs ((archive.maxActiveBytes or null) != null) {
      max_active_bytes = archive.maxActiveBytes;
    }
    // optionalAttrs ((archive.maxActiveMessages or null) != null) {
      max_active_messages = archive.maxActiveMessages;
    }
    // optionalAttrs ((archive.targetRatio or null) != null) {
      target_ratio = archive.targetRatio;
    }
    // optionalAttrs ((archive.mode or null) != null) {
      inherit (archive) mode;
    }
    // optionalAttrs ((archive.rules or [ ]) != [ ]) {
      rules = map renderStorageArchiveRule archive.rules;
    }
    // optionalAttrs ((archive.sweepInterval or null) != null) {
      sweep_interval = archive.sweepInterval;
    }
    // optionalAttrs ((archive.compactAfterArchive or null) != null) {
      compact_after_archive = archive.compactAfterArchive;
    }
    // optionalAttrs ((archive.compactMinReclaimRatio or null) != null) {
      compact_min_reclaim_ratio = archive.compactMinReclaimRatio;
    };

  renderStorage =
    storage:
    let
      renderedArchive = renderStorageArchive (storage.archive or { });
    in
    optionalAttrs ((storage.bboltPath or null) != null) {
      bbolt_path = toString storage.bboltPath;
    }
    // optionalAttrs ((storage.autoMigrateSqlite or null) != null) {
      auto_migrate_sqlite = storage.autoMigrateSqlite;
    }
    // optionalAttrs (renderedArchive != { }) {
      archive = renderedArchive;
    };

  renderEventLogFileSink =
    sink:
    optionalAttrs ((sink.enabled or null) != null) {
      inherit (sink) enabled;
    }
    // optionalAttrs ((sink.path or null) != null) {
      path = toString sink.path;
    }
    // optionalAttrs ((sink.maxSizeMb or null) != null) {
      max_size_mb = sink.maxSizeMb;
    }
    // optionalAttrs ((sink.maxBackups or null) != null) {
      max_backups = sink.maxBackups;
    }
    // optionalAttrs ((sink.maxAgeDays or null) != null) {
      max_age_days = sink.maxAgeDays;
    };

  renderEventLogStdoutSink =
    sink:
    optionalAttrs ((sink.enabled or null) != null) {
      inherit (sink) enabled;
    };

  renderEventLogNatsSink =
    sink:
    optionalAttrs ((sink.enabled or null) != null) {
      inherit (sink) enabled;
    }
    // optionalAttrs ((sink.stream or null) != null) {
      inherit (sink) stream;
    }
    // optionalAttrs ((sink.maxAgeHours or null) != null) {
      max_age_hours = sink.maxAgeHours;
    }
    // optionalAttrs ((sink.maxBytes or null) != null) {
      max_bytes = sink.maxBytes;
    };

  renderEventLog =
    eventLog:
    let
      sinks = eventLog.sinks or { };
      renderedFile = renderEventLogFileSink (sinks.file or { });
      renderedStdout = renderEventLogStdoutSink (sinks.stdout or { });
      renderedNats = renderEventLogNatsSink (sinks.nats or { });
      renderedSinks =
        optionalAttrs (renderedFile != { }) { file = renderedFile; }
        // optionalAttrs (renderedStdout != { }) { stdout = renderedStdout; }
        // optionalAttrs (renderedNats != { }) { nats = renderedNats; };
    in
    optionalAttrs (eventLog.enabled or false) {
      enabled = true;
    }
    // optionalAttrs ((eventLog.includeBody or null) != null) {
      include_body = eventLog.includeBody;
    }
    // optionalAttrs ((eventLog.durability or null) != null) {
      inherit (eventLog) durability;
    }
    // optionalAttrs (renderedSinks != { }) {
      sinks = renderedSinks;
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

  mkSecretSourceAssertions =
    {
      optionPath,
      envField,
      fileField,
      envValue,
      fileValue,
      required,
    }:
    let
      bothSet = envValue != null && fileValue != null;
      noneSet = envValue == null && fileValue == null;
    in
    optional bothSet {
      assertion = false;
      message = "${optionPath} must not set both `${envField}` and `${fileField}`; specify ${
        if required then "exactly" else "at most"
      } one.";
    }
    ++ optional (required && noneSet) {
      assertion = false;
      message = "${optionPath} must set either a non-empty `${envField}` or `${fileField}`.";
    }
    ++ optional (envValue != null) {
      assertion = isValidEnvVarName envValue;
      message = "${optionPath}.${envField} must be a non-empty environment variable name without whitespace, control characters, or `=`.";
    }
    ++ optional (fileValue != null) {
      assertion = isNonEmptyStr (toString fileValue);
      message = "${optionPath}.${fileField} must not be empty.";
    }
    ++ optional (fileValue != null) {
      assertion = !(isStorePathStr fileValue);
      message = "${optionPath}.${fileField} must reference a runtime secret file outside ${builtins.storeDir}.";
    };

  mkIdentityAssertions =
    name: identity:
    let
      optionPath = "services.agentelegraph.sessions.identities.${name}";
    in
    mkSecretSourceAssertions {
      inherit optionPath;
      envField = "secretEnv";
      fileField = "secretFile";
      envValue = identity.secretEnv;
      fileValue = identity.secretFile;
      required = true;
    }
    ++ optional (identity.wakeCooldownSeconds != null) {
      assertion = identity.wakeCooldownSeconds <= 86400;
      message = "${optionPath}.wakeCooldownSeconds must be <= 86400.";
    }
    ++ optional (identity.wakeTimeoutSeconds != null) {
      assertion = identity.wakeTimeoutSeconds <= 86400;
      message = "${optionPath}.wakeTimeoutSeconds must be <= 86400.";
    };

  mkServerAssertions =
    server:
    concatLists (
      imap0 (idx: host: [
        {
          assertion = hasNoWhitespaceOrControl host;
          message = "services.agentelegraph.server.allowedHosts[${toString idx}] must be non-empty and contain no whitespace or control characters.";
        }
      ]) (server.allowedHosts or [ ])
    )
    ++ concatLists (
      imap0 (idx: origin: [
        {
          assertion = isValidOrigin origin;
          message = "services.agentelegraph.server.allowedOrigins[${toString idx}] must be an http:// or https:// origin without whitespace, control characters, path, query, or fragment.";
        }
      ]) (server.allowedOrigins or [ ])
    )
    ++ mkSecretSourceAssertions {
      optionPath = "services.agentelegraph.server";
      envField = "adminTokenEnv";
      fileField = "adminTokenFile";
      envValue = server.adminTokenEnv or null;
      fileValue = server.adminTokenFile or null;
      required = false;
    };

  mkRelayAliasAssertions =
    {
      optionPath,
      localNodeId,
      ownerPeer,
      relayAlias,
      peers,
    }:
    let
      peerExists = builtins.hasAttr relayAlias peers;
      targetPeer = if peerExists then peers.${relayAlias} else null;
    in
    [
      {
        assertion = isNonEmptyStr relayAlias;
        message = "${optionPath} must not be empty.";
      }
      {
        assertion = isValidNodeId relayAlias;
        message = "${optionPath} must be a valid DNS-label node ID (1..=63 [a-z0-9-], starting and ending with [a-z0-9]).";
      }
      {
        assertion = ownerPeer == null || relayAlias != ownerPeer;
        message = "${optionPath} must not reference its own peer (`${toString ownerPeer}`).";
      }
      {
        assertion = localNodeId == null || relayAlias != localNodeId;
        message = "${optionPath} must not reference local `services.agentelegraph.node.id`.";
      }
      {
        assertion = peerExists;
        message = "${optionPath} references unknown peer `${relayAlias}` not declared in `services.agentelegraph.federation.peers`.";
      }
    ]
    ++ optional peerExists {
      assertion = targetPeer.trustedRelay;
      message = "${optionPath} references peer `${relayAlias}` which must have `trustedRelay = true`.";
    }
    ++ optional peerExists {
      assertion = targetPeer.via == null;
      message = "${optionPath} references relay peer `${relayAlias}` which must be directly reachable (`via = null`).";
    };

  mkFederationPeerAssertions =
    localNodeId: peers: peerId: peer:
    let
      optionPath = "services.agentelegraph.federation.peers.${peerId}";
    in
    [
      {
        assertion = isValidNodeId peerId;
        message = "${optionPath} key must be a valid DNS-label node ID (1..=63 [a-z0-9-], starting and ending with [a-z0-9]).";
      }
      {
        assertion = localNodeId == null || peerId != localNodeId;
        message = "${optionPath} key must not equal local `services.agentelegraph.node.id`.";
      }
      {
        assertion = isValidPeerUrl peer.url;
        message = "${optionPath}.url must be a valid http:// or https:// base URL with a non-empty host and no embedded credentials, query string, or fragment.";
      }
      {
        assertion = peer.trustedRelay || peer.relayForNodes == [ ];
        message = "${optionPath}.relayForNodes is only allowed when `trustedRelay = true`.";
      }
    ]
    ++ optional ((peer.leafUrl or null) != null) {
      assertion = isValidLeafUrl peer.leafUrl;
      message = "${optionPath}.leafUrl must be a valid nats://host:port or tls://host:port URL without embedded credentials, path, query string, or fragment.";
    }
    ++ mkSecretSourceAssertions {
      inherit optionPath;
      envField = "secretEnv";
      fileField = "secretFile";
      envValue = peer.secretEnv;
      fileValue = peer.secretFile;
      required = true;
    }
    ++ concatLists (
      imap0 (idx: originNode: [
        {
          assertion = isValidNodeId originNode;
          message = "${optionPath}.relayForNodes[${toString idx}] must be a valid DNS-label node ID.";
        }
      ]) peer.relayForNodes
    )
    ++ concatLists (
      optional (peer.via != null) (mkRelayAliasAssertions {
        optionPath = "${optionPath}.via";
        inherit localNodeId peers;
        ownerPeer = peerId;
        relayAlias = peer.via;
      })
    );

  mkNodeAndFederationAssertions =
    node: federation:
    let
      localNodeId = node.id or null;
      mode = federation.mode or null;
      peers = federation.peers or { };
      federationEnabled = mode != null && mode != "disabled";
      initialBackoffMs = federation.initialBackoffMs or null;
      maxBackoffMs = federation.maxBackoffMs or null;
      effectiveInitialBackoffMs =
        if initialBackoffMs != null then initialBackoffMs else defaultFederationInitialBackoffMs;
      effectiveMaxBackoffMs =
        if maxBackoffMs != null then maxBackoffMs else defaultFederationMaxBackoffMs;
    in
    optional (localNodeId != null) {
      assertion = isValidNodeId localNodeId;
      message = "services.agentelegraph.node.id must be a valid DNS-label node ID (1..=63 [a-z0-9-], starting and ending with [a-z0-9]).";
    }
    ++ optional federationEnabled {
      assertion = localNodeId != null;
      message = "services.agentelegraph.node.id must be set when `services.agentelegraph.federation.mode` is \"${toString mode}\".";
    }
    ++ optional ((federation.maxConcurrentPeers or null) != null) {
      assertion = federation.maxConcurrentPeers <= maxFederationConcurrentPeers;
      message = "services.agentelegraph.federation.maxConcurrentPeers must be <= ${toString maxFederationConcurrentPeers}.";
    }
    ++ optional ((federation.requestTimeoutMs or null) != null) {
      assertion = federation.requestTimeoutMs <= maxFederationRequestTimeoutMs;
      message = "services.agentelegraph.federation.requestTimeoutMs must be <= ${toString maxFederationRequestTimeoutMs}.";
    }
    ++ optional (initialBackoffMs != null) {
      assertion = initialBackoffMs <= maxFederationBackoffMs;
      message = "services.agentelegraph.federation.initialBackoffMs must be <= ${toString maxFederationBackoffMs}.";
    }
    ++ optional (maxBackoffMs != null) {
      assertion = maxBackoffMs <= maxFederationBackoffMs;
      message = "services.agentelegraph.federation.maxBackoffMs must be <= ${toString maxFederationBackoffMs}.";
    }
    ++ optional (initialBackoffMs != null || maxBackoffMs != null) {
      assertion = effectiveInitialBackoffMs <= effectiveMaxBackoffMs;
      message = "services.agentelegraph.federation.maxBackoffMs (${toString effectiveMaxBackoffMs}) must be >= initialBackoffMs (${toString effectiveInitialBackoffMs}).";
    }
    ++ optional ((federation.relayPullIntervalSeconds or null) != null) {
      assertion = federation.relayPullIntervalSeconds <= maxFederationRelayPullIntervalSeconds;
      message = "services.agentelegraph.federation.relayPullIntervalSeconds must be <= ${toString maxFederationRelayPullIntervalSeconds}.";
    }
    ++ optional (((federation.nats or { }).storeDir or null) != null) {
      assertion = isNonEmptyStr (toString federation.nats.storeDir);
      message = "services.agentelegraph.federation.nats.storeDir must not be empty.";
    }
    ++ optional (((federation.nats or { }).storeDir or null) != null) {
      assertion = !(isStorePathStr federation.nats.storeDir);
      message = "services.agentelegraph.federation.nats.storeDir must reference a writable runtime directory outside ${builtins.storeDir}.";
    }
    ++ concatLists (mapAttrsToList (mkFederationPeerAssertions localNodeId peers) peers)
    ++ concatLists (
      optional ((federation.defaultRelay or null) != null) (mkRelayAliasAssertions {
        optionPath = "services.agentelegraph.federation.defaultRelay";
        inherit localNodeId peers;
        ownerPeer = null;
        relayAlias = federation.defaultRelay;
      })
    );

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

  mkTailscaleAssertions =
    tailscale:
    optional ((tailscale.hostname or null) != null) {
      assertion = hasNoWhitespaceOrControl tailscale.hostname;
      message = "services.agentelegraph.tailscale.hostname must be non-empty and contain no whitespace or control characters.";
    }
    ++ optional ((tailscale.stateDir or null) != null) {
      assertion = isNonEmptyStr (toString tailscale.stateDir);
      message = "services.agentelegraph.tailscale.stateDir must not be empty.";
    }
    ++ optional ((tailscale.stateDir or null) != null) {
      assertion = !(isStorePathStr tailscale.stateDir);
      message = "services.agentelegraph.tailscale.stateDir must reference a writable runtime directory outside ${builtins.storeDir}.";
    }
    ++ mkSecretSourceAssertions {
      optionPath = "services.agentelegraph.tailscale";
      envField = "authKeyEnv";
      fileField = "authKeyFile";
      envValue = tailscale.authKeyEnv or null;
      fileValue = tailscale.authKeyFile or null;
      required = false;
    }
    ++ optional ((tailscale.controlUrl or null) != null) {
      assertion = isValidPeerUrl tailscale.controlUrl;
      message = "services.agentelegraph.tailscale.controlUrl must be a valid http:// or https:// base URL without embedded credentials, query string, or fragment.";
    }
    ++ optional ((tailscale.grantCapability or null) != null) {
      assertion = hasNoWhitespaceOrControl tailscale.grantCapability;
      message = "services.agentelegraph.tailscale.grantCapability must be non-empty and contain no whitespace or control characters.";
    };

  mkStorageAssertions =
    storage:
    let
      archive = storage.archive or { };
    in
    optional ((storage.bboltPath or null) != null) {
      assertion = isNonEmptyStr (toString storage.bboltPath);
      message = "services.agentelegraph.storage.bboltPath must not be empty.";
    }
    ++ optional ((storage.bboltPath or null) != null) {
      assertion = !(isStorePathStr storage.bboltPath);
      message = "services.agentelegraph.storage.bboltPath must reference a writable runtime file outside ${builtins.storeDir}.";
    }
    ++ optional ((archive.dir or null) != null) {
      assertion = isNonEmptyStr (toString archive.dir);
      message = "services.agentelegraph.storage.archive.dir must not be empty.";
    }
    ++ optional ((archive.dir or null) != null) {
      assertion = !(isStorePathStr archive.dir);
      message = "services.agentelegraph.storage.archive.dir must reference a writable runtime directory outside ${builtins.storeDir}.";
    }
    ++ optional ((archive.minAge or null) != null) {
      assertion = isValidRetentionDuration archive.minAge;
      message = "services.agentelegraph.storage.archive.minAge must be a valid non-negative duration (e.g. \"24h\", \"7d\").";
    }
    ++ optional ((archive.maxAge or null) != null) {
      assertion = isValidRetentionDuration archive.maxAge;
      message = "services.agentelegraph.storage.archive.maxAge must be a valid non-negative duration (e.g. \"30d\", \"720h\").";
    }
    ++ optional ((archive.sweepInterval or null) != null) {
      assertion = isPositiveRetentionDuration archive.sweepInterval;
      message = "services.agentelegraph.storage.archive.sweepInterval must be a positive duration (e.g. \"1h\", \"15m\").";
    }
    ++ optional ((archive.targetRatio or null) != null) {
      assertion = archive.targetRatio > 0 && archive.targetRatio < 1;
      message = "services.agentelegraph.storage.archive.targetRatio must be strictly between 0 and 1 (0 < targetRatio < 1).";
    }
    ++ optional ((archive.compactMinReclaimRatio or null) != null) {
      assertion = archive.compactMinReclaimRatio >= 0 && archive.compactMinReclaimRatio <= 1;
      message = "services.agentelegraph.storage.archive.compactMinReclaimRatio must be between 0 and 1 inclusive (0 <= ratio <= 1).";
    }
    ++ concatLists (
      imap0 (
        idx: rule:
        let
          optionPath = "services.agentelegraph.storage.archive.rules[${toString idx}]";
          hasConditionOrMatcher =
            (rule.matchSession or null) != null
            || (rule.matchThread or null) != null
            || (rule.whenAge or null) != null
            || (rule.whenCount or null) != null
            || (rule.whenSizeBytes or null) != null;
        in
        [
          {
            assertion = hasConditionOrMatcher;
            message = "${optionPath} must specify at least one condition or matcher.";
          }
        ]
        ++ optional ((rule.matchSession or null) != null) {
          assertion = isNonEmptyStr rule.matchSession;
          message = "${optionPath}.matchSession must not be empty.";
        }
        ++ optional ((rule.matchThread or null) != null) {
          assertion = isNonEmptyStr rule.matchThread;
          message = "${optionPath}.matchThread must not be empty.";
        }
        ++ optional ((rule.whenAge or null) != null) {
          assertion = isValidRetentionDuration rule.whenAge;
          message = "${optionPath}.whenAge must be a valid non-negative duration (e.g. \"7d\", \"24h\").";
        }
      ) (archive.rules or [ ])
    );

  mkEventLogAssertions =
    eventLog:
    let
      sinks = eventLog.sinks or { };
      fileSink = sinks.file or { };
      natsSink = sinks.nats or { };
    in
    optional ((fileSink.path or null) != null) {
      assertion = isNonEmptyStr (toString fileSink.path);
      message = "services.agentelegraph.eventLog.sinks.file.path must not be empty.";
    }
    ++ optional ((fileSink.path or null) != null) {
      assertion = !(isStorePathStr fileSink.path);
      message = "services.agentelegraph.eventLog.sinks.file.path must reference a writable runtime file outside ${builtins.storeDir}.";
    }
    ++ optional ((natsSink.stream or null) != null) {
      assertion = isValidStreamName natsSink.stream;
      message = "services.agentelegraph.eventLog.sinks.nats.stream must be non-empty and contain only ASCII alphanumeric characters, '-', or '_'.";
    };

  mkSystemConfigAttrs =
    cfg:
    let
      renderedServer = renderServer (cfg.server or { });
      renderedPlugins = renderPluginAttrset 0 (cfg.plugins or { });
      renderedSessions = renderSessions (cfg.sessions or { });
      renderedMessages = renderMessages (cfg.messages or { });
      renderedPolicy = renderPolicy (cfg.policy or { });
      renderedDisplay = renderDisplay (cfg.display or { });
      renderedNode = renderNode (cfg.node or { });
      renderedFederation = renderFederation (cfg.federation or { });
      renderedTailscale = renderTailscale (cfg.tailscale or { });
      renderedEventLog = renderEventLog (cfg.eventLog or { });
      renderedStorage = renderStorage (cfg.storage or { });
    in
    optionalAttrs (renderedServer != { }) { server = renderedServer; }
    // optionalAttrs (renderedPlugins != { }) { plugins = renderedPlugins; }
    // optionalAttrs (renderedSessions != { }) { sessions = renderedSessions; }
    // optionalAttrs (renderedMessages != { }) { messages = renderedMessages; }
    // optionalAttrs (renderedPolicy != { }) { policy = renderedPolicy; }
    // optionalAttrs (renderedDisplay != { }) { display = renderedDisplay; }
    // optionalAttrs (renderedNode != { }) { node = renderedNode; }
    // optionalAttrs (renderedFederation != { }) { federation = renderedFederation; }
    // optionalAttrs (renderedTailscale != { }) { tailscale = renderedTailscale; }
    // optionalAttrs (renderedEventLog != { }) { event_log = renderedEventLog; }
    // optionalAttrs (renderedStorage != { }) { storage = renderedStorage; };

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
    ++ mkServerAssertions (cfg.server or { })
    ++ mkMessagesAssertions (cfg.messages or { })
    ++ mkPolicyAssertions (cfg.policy or { })
    ++ mkNodeAndFederationAssertions (cfg.node or { }) (cfg.federation or { })
    ++ mkTailscaleAssertions (cfg.tailscale or { })
    ++ mkEventLogAssertions (cfg.eventLog or { })
    ++ mkStorageAssertions (cfg.storage or { });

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

    server = mkOption {
      type = types.submodule {
        options = {
          allowedHosts = mkOption {
            type = types.listOf types.str;
            default = [ ];
            description = "Additional allowed HTTP Host header values (hostname or host:port) beyond loopback hosts and server.host.";
          };

          allowedOrigins = mkOption {
            type = types.listOf types.str;
            default = [ ];
            description = "Allowed HTTP Origin header values for browser requests; empty rejects all non-empty Origin headers.";
          };

          adminTokenEnv = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional environment variable name holding the operator admin token for POST /waiters/cancel with all: true (mutually exclusive with adminTokenFile).";
          };

          adminTokenFile = mkOption {
            type = types.nullOr (types.either types.path types.str);
            default = null;
            description = "Optional filesystem path to a file containing the operator admin token (mutually exclusive with adminTokenEnv; must not reside in the Nix store).";
          };
        };
      };
      default = { };
      description = "Streamable HTTP server security settings serialized into --system-config.";
    };

    node = mkOption {
      type = types.submodule {
        options = {
          id = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional DNS-label-compatible lowercase ASCII identifier for this broker node (1..=63 [a-z0-9-], starting and ending with [a-z0-9]; null keeps single-host mode).";
          };
        };
      };
      default = { };
      description = "Local node identity settings serialized into --system-config.";
    };

    federation = mkOption {
      type = types.submodule {
        options = {
          mode = mkOption {
            type = types.nullOr (
              types.enum [
                "disabled"
                "peer"
                "relay"
              ]
            );
            default = null;
            description = "Store-and-forward federation operating mode (disabled, peer, or relay).";
          };

          peers = mkOption {
            type = types.attrsOf federationPeerSubmodule;
            default = { };
            description = "Configured remote peer definitions keyed by remote node ID.";
          };

          defaultRelay = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional default relay peer alias from federation.peers used as fallback when a peer has no explicit via.";
          };

          maxConcurrentPeers = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Maximum number of peers forwarded concurrently by the background outbox worker (1..=256).";
          };

          requestTimeoutMs = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Per-request HTTP timeout in milliseconds for outbound federation requests (1..=300000).";
          };

          initialBackoffMs = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Initial exponential backoff delay in milliseconds after a retryable peer delivery failure (1..=3600000).";
          };

          maxBackoffMs = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Maximum exponential backoff delay in milliseconds between retry attempts (1..=3600000; >= initialBackoffMs).";
          };

          relayPullIntervalSeconds = mkOption {
            type = types.nullOr types.ints.positive;
            default = null;
            description = "Periodic interval in seconds between outbound relay pull sweeps against configured relays (1..=86400).";
          };

          nats = mkOption {
            type = types.submodule {
              options = {
                leafPort = mkOption {
                  type = types.nullOr types.port;
                  default = null;
                  description = "TCP port for incoming embedded NATS Leaf Node connections (1..=65535; default 7422).";
                };

                storeDir = mkOption {
                  type = types.nullOr (types.either types.path types.str);
                  default = null;
                  description = "Writable runtime directory for embedded NATS JetStream durable storage (must not reside in the Nix store).";
                };

                maxBytes = mkOption {
                  type = types.nullOr types.ints.positive;
                  default = null;
                  description = "Maximum total bytes retained by federation JetStream streams (>= 1).";
                };

                dupWindowSeconds = mkOption {
                  type = types.nullOr types.ints.positive;
                  default = null;
                  description = "JetStream MsgID deduplication window in seconds (>= 1).";
                };
              };
            };
            default = { };
            description = "Embedded NATS JetStream Leaf Node federation transport settings serialized into --system-config when set.";
          };
        };
      };
      default = { };
      description = "Multi-machine store-and-forward federation settings serialized into --system-config.";
    };

    tailscale = mkOption {
      type = types.submodule {
        options = {
          enabled = mkOption {
            type = types.bool;
            default = false;
            description = "Enable opt-in embedded userspace Tailscale networking via tsnet (zero initialization or network contact when false).";
          };

          hostname = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Tailnet node hostname presented to the coordination server.";
          };

          stateDir = mkOption {
            type = types.nullOr (types.either types.path types.str);
            default = null;
            description = "Writable runtime directory for tsnet persistent state (must not reside in the Nix store).";
          };

          authKeyEnv = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional environment variable name holding a Tailscale auth key (mutually exclusive with authKeyFile).";
          };

          authKeyFile = mkOption {
            type = types.nullOr (types.either types.path types.str);
            default = null;
            description = "Optional runtime file path containing a Tailscale auth key (mutually exclusive with authKeyEnv; must not reside in the Nix store).";
          };

          ephemeral = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Register as an ephemeral Tailscale node.";
          };

          controlUrl = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional custom Tailscale coordination server base URL (http:// or https://, no embedded credentials, query, or fragment).";
          };

          serveHttp = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Serve HTTP/MCP over the tailnet via tsnet.Server.Listen.";
          };

          serveTls = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Serve HTTPS/MCP over the tailnet via tsnet.Server.ListenTLS.";
          };

          grantCapability = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Optional Tailscale Grants capability key required in PeerCapMap for tailnet callers.";
          };
        };
      };
      default = { };
      description = "Opt-in embedded userspace Tailscale networking (tsnet) settings serialized into --system-config when enabled or configured.";
    };

    storage = mkOption {
      type = types.submodule {
        options = {
          bboltPath = mkOption {
            type = types.nullOr (types.either types.path types.str);
            default = null;
            description = "Writable runtime path to the primary bbolt embedded key-value database file (must not reside in the Nix store).";
          };

          autoMigrateSqlite = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Opt-in flag to automatically migrate an existing legacy SQLite database into bbolt on daemon startup.";
          };

          archive = mkOption {
            type = types.submodule {
              options = {
                enabled = mkOption {
                  type = types.nullOr types.bool;
                  default = null;
                  description = "Master toggle for automatic background archival of terminal messages.";
                };

                dir = mkOption {
                  type = types.nullOr (types.either types.path types.str);
                  default = null;
                  description = "Writable runtime directory where monthly compressed archive partitions and sidecar manifests are stored (must not reside in the Nix store).";
                };

                includeInQueries = mkOption {
                  type = types.nullOr types.bool;
                  default = null;
                  description = "Include archived messages when serving message history and query requests.";
                };

                minAge = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  description = "Minimum age safety floor before any terminal message becomes eligible for archival (e.g. \"24h\").";
                };

                maxAge = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  description = "Maximum age before terminal messages trigger time-based archival (supports d day suffix, e.g. \"30d\").";
                };

                maxActiveBytes = mkOption {
                  type = types.nullOr types.ints.unsigned;
                  default = null;
                  description = "Active database size watermark in bytes before size-based archival triggers (0 disables).";
                };

                maxActiveMessages = mkOption {
                  type = types.nullOr types.ints.unsigned;
                  default = null;
                  description = "Active message count watermark before count-based archival triggers (0 disables).";
                };

                targetRatio = mkOption {
                  type = types.nullOr types.number;
                  default = null;
                  description = "Target fraction of watermarks to drain down to during an archive sweep (0 < targetRatio < 1).";
                };

                mode = mkOption {
                  type = types.nullOr (
                    types.enum [
                      "any"
                      "all"
                    ]
                  );
                  default = null;
                  description = "Trigger combination mode (any archives on age or watermark pressure; all requires both).";
                };

                rules = mkOption {
                  type = types.listOf archiveRuleSubmodule;
                  default = [ ];
                  description = "Optional ordered retention rules evaluated top-to-bottom against eligible terminal messages.";
                };

                sweepInterval = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  description = "Positive interval between periodic background archive sweeps (e.g. \"1h\").";
                };

                compactAfterArchive = mkOption {
                  type = types.nullOr types.bool;
                  default = null;
                  description = "Compact the active bbolt database after an archive sweep when reclaimable space meets the threshold.";
                };

                compactMinReclaimRatio = mkOption {
                  type = types.nullOr types.number;
                  default = null;
                  description = "Minimum fraction of active database size reclaimed before triggering post-archive compaction (0 <= ratio <= 1).";
                };
              };
            };
            default = { };
            description = "Automatic archival and retention policy settings for terminal messages.";
          };
        };
      };
      default = { };
      description = "bbolt active storage and tiered monthly archive settings serialized into --system-config when configured.";
    };

    eventLog = mkOption {
      type = types.submodule {
        options = {
          enabled = mkOption {
            type = types.bool;
            default = false;
            description = "Enable emitting downstream-agnostic CloudEvents 1.0 append-only domain event records.";
          };

          includeBody = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Opt-in flag to include raw message bodies in emitted events (false emits only body_bytes and body_sha256).";
          };

          durability = mkOption {
            type = types.nullOr (
              types.enum [
                "best_effort"
                "sync_file"
              ]
            );
            default = null;
            description = "Write durability policy for the append-only event log (best_effort or sync_file).";
          };

          sinks = mkOption {
            type = types.submodule {
              options = {
                file = mkOption {
                  type = types.submodule {
                    options = {
                      enabled = mkOption {
                        type = types.nullOr types.bool;
                        default = null;
                        description = "Enable writing CloudEvents 1.0 NDJSON lines to a rotating 0o600 local file.";
                      };

                      path = mkOption {
                        type = types.nullOr (types.either types.path types.str);
                        default = null;
                        description = "Writable runtime path to the rotating NDJSON event log file (must not reside in the Nix store).";
                      };

                      maxSizeMb = mkOption {
                        type = types.nullOr types.ints.positive;
                        default = null;
                        description = "Maximum file size in megabytes before rotation (>= 1).";
                      };

                      maxBackups = mkOption {
                        type = types.nullOr types.ints.unsigned;
                        default = null;
                        description = "Maximum number of rotated backup files to retain (0 keeps no backups).";
                      };

                      maxAgeDays = mkOption {
                        type = types.nullOr types.ints.unsigned;
                        default = null;
                        description = "Maximum age in days to retain rotated backup files (0 disables age-based pruning).";
                      };
                    };
                  };
                  default = { };
                  description = "Rotating NDJSON file sink settings.";
                };

                stdout = mkOption {
                  type = types.submodule {
                    options = {
                      enabled = mkOption {
                        type = types.nullOr types.bool;
                        default = null;
                        description = "Enable emitting single-line CloudEvents 1.0 NDJSON records to stdout.";
                      };
                    };
                  };
                  default = { };
                  description = "Single-line NDJSON stdout sink settings.";
                };

                nats = mkOption {
                  type = types.submodule {
                    options = {
                      enabled = mkOption {
                        type = types.nullOr types.bool;
                        default = null;
                        description = "Enable publishing CloudEvents 1.0 records to the local embedded JetStream stream.";
                      };

                      stream = mkOption {
                        type = types.nullOr types.str;
                        default = null;
                        description = "Local JetStream stream name for append-only domain events (ASCII alphanumeric, '-', or '_').";
                      };

                      maxAgeHours = mkOption {
                        type = types.nullOr types.ints.positive;
                        default = null;
                        description = "Maximum retention age in hours for events in the local JetStream stream (>= 1).";
                      };

                      maxBytes = mkOption {
                        type = types.nullOr types.ints.positive;
                        default = null;
                        description = "Maximum retention size in bytes for events in the local JetStream stream (>= 1).";
                      };
                    };
                  };
                  default = { };
                  description = "Local embedded JetStream event stream sink settings.";
                };
              };
            };
            default = { };
            description = "Independent zero-coupling event log output sinks.";
          };
        };
      };
      default = { };
      description = "Downstream-agnostic CloudEvents 1.0 append-only event log settings serialized into --system-config when enabled or configured.";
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
