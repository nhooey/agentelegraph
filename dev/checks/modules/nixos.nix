{
  pkgs,
  harness,
  invalidChecks,
}:
let
  inherit (pkgs) lib;
  inherit (harness)
    userOverrideFile
    evalWith
    nixosStubOptions
    expectedPackage
    resolvedNixosModule
    fullStructuredServiceConfig
    relayServiceConfig
    ;
  inherit (invalidChecks)
    assertInvalidCases
    assertInlineSecretsRejected
    ;

  name = "nixos-module";
  commonForHost = import ../../../nix/modules/common-options.nix {
    inherit lib pkgs;
    defaultPackage = expectedPackage;
  };

  baseEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = {
        enable = true;
        port = 7337;
        logLevel = "debug";
      };
    }
  ];

  fullEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = fullStructuredServiceConfig // {
        openFirewall = true;
        environmentFile = "/run/agentelegraph-secrets/env";
      };
    }
  ];

  relayEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = relayServiceConfig;
    }
  ];

  customUserEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = {
        enable = true;
        user = "custom-broker";
        group = "custom-group";
        port = 7444;
        openFirewall = true;
      };
    }
  ];

  storeEnvFileEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = {
        enable = true;
        environmentFile = userOverrideFile;
      };
    }
  ];

  goExtendedEval = evalWith resolvedNixosModule nixosStubOptions [
    {
      services.agentelegraph = {
        enable = true;
        port = 7337;
        openFirewall = true;
        node.id = "laptop-1";
        federation = {
          mode = "peer";
          defaultRelay = "relay";
          nats = {
            leafPort = 7423;
            storeDir = "/var/lib/agentelegraph/nats";
            maxBytes = 134217728;
            dupWindowSeconds = 180;
          };
          peers = {
            relay = {
              leafUrl = "tls://relay.tailnet.ts.net:7423";
              secretFile = "/run/agentelegraph-secrets/relay.secret";
              trustedRelay = true;
              relayForNodes = [ "laptop-2" ];
            };
            laptop-2 = {
              leafUrl = "nats://[::1]:7422";
              secretFile = "/run/agentelegraph-secrets/laptop-2.secret";
              via = "relay";
            };
          };
        };
        tailscale = {
          enabled = true;
          hostname = "laptop-1-broker";
          stateDir = "/var/lib/agentelegraph/tsnet";
          authKeyFile = "/run/agentelegraph-secrets/ts-auth.key";
          ephemeral = false;
          controlUrl = "https://headscale.example.internal";
          serveHttp = false;
          serveTls = true;
          grantCapability = "example.com/cap/agentelegraph";
        };
        eventLog = {
          enabled = true;
          includeBody = false;
          durability = "sync_file";
          sinks = {
            file = {
              enabled = true;
              path = "/var/lib/agentelegraph/events.ndjson";
              maxSizeMb = 32;
              maxBackups = 3;
              maxAgeDays = 14;
            };
            stdout.enabled = true;
            nats = {
              enabled = true;
              stream = "AG_EVENTS";
              maxAgeHours = 48;
              maxBytes = 67108864;
            };
          };
        };
        storage = {
          bboltPath = "/var/lib/agentelegraph/broker.bbolt";
          archive = {
            enabled = true;
            dir = "/var/lib/agentelegraph/archive";
            includeInQueries = true;
            minAge = "24h";
            maxAge = "30d";
            maxActiveBytes = 67108864;
            maxActiveMessages = 50000;
            targetRatio = 0.8;
            mode = "all";
            sweepInterval = "1h";
            compactAfterArchive = true;
            compactMinReclaimRatio = 0.25;
            rules = [
              {
                matchSession = "bot-*";
                whenAge = "7d";
              }
            ];
          };
        };
      };
    }
  ];

  baseService = baseEval.config.systemd.services.agentelegraph;
  fullService = fullEval.config.systemd.services.agentelegraph;
  customService = customUserEval.config.systemd.services.agentelegraph;
  goExtendedService = goExtendedEval.config.systemd.services.agentelegraph;

  fullSystemConfigFile = commonForHost.mkSystemConfigFile fullEval.config.services.agentelegraph;
  relaySystemConfigFile = commonForHost.mkSystemConfigFile relayEval.config.services.agentelegraph;
  goExtendedSystemConfigFile = commonForHost.mkSystemConfigFile goExtendedEval.config.services.agentelegraph;
in
assert lib.assertMsg (builtins.elem expectedPackage baseEval.config.environment.systemPackages)
  "${name} must include services.agentelegraph.package in environment.systemPackages";
assert lib.assertMsg (
  baseEval.config.assertions == [ ]
) "${name} base evaluation must not emit assertions when optional sections are unconfigured";
assert lib.assertMsg (
  baseService.serviceConfig.StateDirectory == "agentelegraph"
) "${name} must configure StateDirectory = \"agentelegraph\"";
assert lib.assertMsg (
  baseService.serviceConfig.Restart == "on-failure"
) "${name} must configure Restart = \"on-failure\"";
assert lib.assertMsg (
  baseService.serviceConfig.User == "agentelegraph"
  && baseService.serviceConfig.Group == "agentelegraph"
) "${name} must default User and Group to agentelegraph";
assert lib.assertMsg (
  builtins.hasAttr "agentelegraph" baseEval.config.users.users
  && builtins.hasAttr "agentelegraph" baseEval.config.users.groups
) "${name} must provision the default agentelegraph system user and group";
assert lib.assertMsg (
  !(lib.hasInfix "--system-config" baseService.serviceConfig.ExecStart)
) "${name} must omit --system-config when structured config sections are empty";
assert lib.assertMsg (builtins.hasContext baseService.serviceConfig.ExecStart)
  "${name} ExecStart must preserve Nix string context";
assert lib.assertMsg (
  baseEval.config.networking.firewall.allowedTCPPorts == [ ]
) "${name} must not open firewall ports when openFirewall is false";
assert lib.assertMsg (builtins.all (
  a: a.assertion
) fullEval.config.assertions) "${name} full valid config must satisfy all assertions";
assert lib.assertMsg (builtins.all (
  a: a.assertion
) relayEval.config.assertions) "${name} relay config must satisfy all assertions";
assert lib.assertMsg (
  lib.hasInfix "--system-config" fullService.serviceConfig.ExecStart
  && lib.hasInfix "--config" fullService.serviceConfig.ExecStart
  && builtins.hasContext fullService.serviceConfig.ExecStart
) "${name} full ExecStart must include --system-config and --config with Nix string context";
assert lib.assertMsg (
  fullService.serviceConfig.EnvironmentFile == [ "/run/agentelegraph-secrets/env" ]
) "${name} must wire environmentFile to systemd EnvironmentFile";
assert lib.assertMsg
  (
    fullEval.config.networking.firewall.allowedTCPPorts == [
      7337
      7422
    ]
  )
  "${name} must open configured HTTP and default NATS leaf TCP ports when federation and openFirewall are enabled";
assert lib.assertMsg (
  !(builtins.elem "AF_NETLINK" baseService.serviceConfig.RestrictAddressFamilies)
  && !(builtins.elem "AF_NETLINK" fullService.serviceConfig.RestrictAddressFamilies)
) "${name} must keep AF_NETLINK blocked when tailscale.enabled is false";
assert lib.assertMsg (builtins.all (a: a.assertion)
  goExtendedEval.config.assertions
) "${name} Go-extended config (nats, tailscale, eventLog) must satisfy all assertions";
assert lib.assertMsg
  (
    builtins.elem "AF_NETLINK" goExtendedService.serviceConfig.RestrictAddressFamilies
    && goExtendedService.serviceConfig.CapabilityBoundingSet == ""
    && goExtendedService.serviceConfig.AmbientCapabilities == ""
    && goExtendedService.serviceConfig.PrivateDevices == true
  )
  "${name} must append AF_NETLINK to RestrictAddressFamilies only when tailscale.enabled = true while keeping zero CAP_NET_ADMIN and PrivateDevices = true";
assert lib.assertMsg (
  goExtendedEval.config.networking.firewall.allowedTCPPorts == [
    7337
    7423
  ]
) "${name} must open custom federation.nats.leafPort when openFirewall = true";
assert lib.assertMsg (
  !(builtins.hasAttr "agentelegraph" customUserEval.config.users.users)
  && !(builtins.hasAttr "agentelegraph" customUserEval.config.users.groups)
  && customService.serviceConfig.User == "custom-broker"
  && customService.serviceConfig.Group == "custom-group"
  && customUserEval.config.networking.firewall.allowedTCPPorts == [ 7444 ]
) "${name} must honor custom user, group, and firewall port";
assert lib.assertMsg (builtins.any (a: !a.assertion)
  storeEnvFileEval.config.assertions
) "${name} must reject environmentFile paths inside the Nix store";
assert assertInlineSecretsRejected name resolvedNixosModule nixosStubOptions;
assert assertInvalidCases name resolvedNixosModule nixosStubOptions;
pkgs.runCommand "check-${name}" { } ''
  printf '%s\n' ${lib.escapeShellArg fullService.serviceConfig.ExecStart} > "$out"
  grep --quiet -- "--system-config" "$out"
  grep --quiet -- "--config" "$out"

  HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
    ${lib.getExe expectedPackage} config check \
    --system-config ${lib.escapeShellArg "${fullSystemConfigFile}"}

  HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
    ${lib.getExe expectedPackage} config check \
    --system-config ${lib.escapeShellArg "${relaySystemConfigFile}"}

  HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
    ${lib.getExe expectedPackage} config check \
    --system-config ${lib.escapeShellArg "${fullSystemConfigFile}"} \
    --config ${lib.escapeShellArg "${userOverrideFile}"}

  ! grep --quiet "tailscale:" ${lib.escapeShellArg "${fullSystemConfigFile}"}
  ! grep --quiet "event_log:" ${lib.escapeShellArg "${fullSystemConfigFile}"}
  ! grep --quiet "^plugins:" ${lib.escapeShellArg "${fullSystemConfigFile}"}
  grep --quiet "sync_title: false" ${lib.escapeShellArg "${fullSystemConfigFile}"}
  grep --quiet "leaf_url: tls://relay.tailnet.ts.net:7422" ${lib.escapeShellArg "${fullSystemConfigFile}"}
  ! grep --quiet "^storage:" ${lib.escapeShellArg "${fullSystemConfigFile}"}

  grep --quiet "leaf_port: 7423" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "store_dir: /var/lib/agentelegraph/nats" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "dup_window_seconds: 180" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "leaf_url: tls://relay.tailnet.ts.net:7423" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "auth_key_file: /run/agentelegraph-secrets/ts-auth.key" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "grant_capability: example.com/cap/agentelegraph" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "durability: sync_file" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "max_size_mb: 32" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "stream: AG_EVENTS" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "bbolt_path: /var/lib/agentelegraph/broker.bbolt" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "dir: /var/lib/agentelegraph/archive" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "include_in_queries: true" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "mode: all" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "sweep_interval: 1h" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "compact_after_archive: true" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "compact_min_reclaim_ratio: 0.25" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  grep --quiet "match_session: bot-\*" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "leafPort" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "leafUrl" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "authKeyFile" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "eventLog" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "maxSizeMb" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "bboltPath" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "sweepInterval" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "compactAfterArchive" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "compactMinReclaimRatio" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  ! grep --quiet "/nix/store" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
  HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
    ${lib.getExe expectedPackage} config check \
    --system-config ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
''
