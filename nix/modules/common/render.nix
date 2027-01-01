{
  lib,
  pkgs,
  validators,
}:
let
  inherit (lib)
    foldlAttrs
    hasPrefix
    isDerivation
    mapAttrs
    optionalAttrs
    ;

  inherit (validators) isExternalPlugin;

  yamlFormat = pkgs.formats.yaml { };

  # Domain-level Nix option keys whose YAML schema names use snake_case.
  # Applied only at the domain object level (never to user plugin aliases or opaque `options` maps).
  domainOptionKeyMap = {
    syncTitle = "sync_title";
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

  renderDisplay =
    display:
    foldlAttrs (
      acc: name: value:
      if hasPrefix "_" name || value == null then
        acc
      else
        acc // { ${displayOptionKeyMap.${name} or name} = value; }
    ) { } display;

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
in
{
  inherit
    displayOptionKeyMap
    domainOptionKeyMap
    mkSystemConfigAttrs
    mkSystemConfigFile
    renderDisplay
    renderEventLog
    renderEventLogFileSink
    renderEventLogNatsSink
    renderEventLogStdoutSink
    renderFederation
    renderFederationNats
    renderFederationPeer
    renderMessages
    renderNode
    renderPluginAttrset
    renderPolicy
    renderPolicyGrant
    renderServer
    renderSessions
    renderStaticIdentity
    renderStorage
    renderStorageArchive
    renderStorageArchiveRule
    renderTailscale
    serializePluginEntry
    ;
}
