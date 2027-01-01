{
  lib,
  validators,
}:
let
  inherit (lib)
    concatLists
    concatMap
    concatStringsSep
    getExe
    imap0
    mapAttrsToList
    optional
    ;

  inherit (validators)
    collectExternalPlugins
    hasNoWhitespaceOrControl
    isNonEmptyStr
    isPositiveRetentionDuration
    isStorePathStr
    isValidEnvVarName
    isValidLeafUrl
    isValidNodeId
    isValidOrigin
    isValidPeerUrl
    isValidRetentionDuration
    isValidStreamName
    ;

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
    in
    optional (localNodeId != null) {
      assertion = isValidNodeId localNodeId;
      message = "services.agentelegraph.node.id must be a valid DNS-label node ID (1..=63 [a-z0-9-], starting and ending with [a-z0-9]).";
    }
    ++ optional federationEnabled {
      assertion = localNodeId != null;
      message = "services.agentelegraph.node.id must be set when `services.agentelegraph.federation.mode` is \"${toString mode}\".";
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
in
{
  inherit
    mkAssertions
    mkEventLogAssertions
    mkExternalPluginAssertions
    mkFederationPeerAssertions
    mkIdentityAssertions
    mkMessagesAssertions
    mkNodeAndFederationAssertions
    mkPolicyAssertions
    mkRelayAliasAssertions
    mkSecretSourceAssertions
    mkServerAssertions
    mkStorageAssertions
    mkTailscaleAssertions
    ;
}
