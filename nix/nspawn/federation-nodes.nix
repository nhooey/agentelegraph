# Reusable NixOS systemd-nspawn container topologies for multi-node federation testing
# under `pkgs.testers.runNixOSTest` (`containers.<name>`).
#
# All peer and identity secret files reside under `/run/agentelegraph-secrets/` and are
# provisioned at test runtime (mode 0600, owned by `agentelegraph:agentelegraph`) with
# zero secret material stored in `/nix/store`. `agentelegraph.service` clears `wantedBy`
# on these test containers so containers boot cleanly to `multi-user.target` before the
# test driver writes runtime secrets and starts `agentelegraph.service`.
{
  nixosModule,
  package ? null,
  transport ? "http",
}:
let
  secretsDir = "/run/agentelegraph-secrets";
  federationPort = 7337;
  natsLeafPort = 7422;
  isNatsTransport = transport == "nats";

  # Fast retry and relay-pull timings keep HTTP-mode chaos scenarios deterministic and brief.
  testFederationTimings = {
    requestTimeoutMs = 3000;
    initialBackoffMs = 150;
    maxBackoffMs = 1000;
    relayPullIntervalSeconds = 1;
  };

  testNatsConfig = {
    leafPort = natsLeafPort;
    storeDir = "/var/lib/agentelegraph/nats";
    maxBytes = 67108864;
    dupWindowSeconds = 120;
  };

  mkLeafUrlAttrs =
    host:
    if isNatsTransport then
      {
        leafUrl = "nats://${host}:${toString natsLeafPort}";
      }
    else
      { };

  mkFederationNode =
    {
      nodeId,
      extraServiceConfig,
    }:
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      resolvedAllowedHosts = lib.filter (host: host != "") [
        nodeId
        (config.networking.primaryIPAddress or "")
        (config.networking.primaryIPv6Address or "")
      ];
    in
    {
      imports = [
        nixosModule
        (
          { pkgs, ... }:
          {
            services.agentelegraph = extraServiceConfig { inherit pkgs; };
          }
        )
      ];

      networking.hostName = lib.mkDefault nodeId;

      environment.systemPackages = [
        pkgs.curl
        pkgs.jq
      ]
      ++ lib.optional isNatsTransport pkgs.python3;

      # Pre-create the runtime secret directory owned by the broker service user so the
      # chaos runner only needs to drop 0600 secret files and start `agentelegraph.service`.
      systemd.tmpfiles.rules = [
        "d ${secretsDir} 0750 agentelegraph agentelegraph -"
      ];

      # Defer starting the daemon until the test runner provisions ephemeral runtime secrets.
      systemd.services.agentelegraph.wantedBy = lib.mkForce [ ];

      services.agentelegraph = {
        enable = true;
        # Dual-stack bind accepts loopback CLI traffic (127.0.0.1 / ::1) as well as
        # inter-container IPv4 and IPv6 federation traffic on the test bridge.
        host = "::";
        port = federationPort;
        openFirewall = true;
        logLevel = "debug";
        node.id = nodeId;
        server.allowedHosts = resolvedAllowedHosts;
        federation = if isNatsTransport then { nats = testNatsConfig; } else testFederationTimings;
      }
      // lib.optionalAttrs isNatsTransport {
        tailscale.enabled = false;
      }
      // lib.optionalAttrs (package != null) { inherit package; };
    };
in
{
  relay = mkFederationNode {
    nodeId = "relay";
    extraServiceConfig = _: {
      federation = {
        mode = "relay";
        peers = {
          laptop1 = {
            url = "http://laptop1:${toString federationPort}";
            secretFile = "${secretsDir}/laptop1.secret";
          }
          // mkLeafUrlAttrs "laptop1";
          laptop2 = {
            url = "http://laptop2:${toString federationPort}";
            secretFile = "${secretsDir}/laptop2.secret";
          }
          // mkLeafUrlAttrs "laptop2";
        };
      };
    };
  };

  laptop1 = mkFederationNode {
    nodeId = "laptop1";
    extraServiceConfig = _: {
      federation = {
        mode = "peer";
        defaultRelay = "relay";
        peers = {
          relay = {
            url = "http://relay:${toString federationPort}";
            secretFile = "${secretsDir}/relay.secret";
            trustedRelay = true;
            relayForNodes = [ "laptop2" ];
          }
          // mkLeafUrlAttrs "relay";
          laptop2 = {
            url = "http://laptop2:${toString federationPort}";
            secretFile = "${secretsDir}/laptop2.secret";
            via = "relay";
          }
          // mkLeafUrlAttrs "laptop2";
        };
      };
    };
  };

  laptop2 = mkFederationNode {
    nodeId = "laptop2";
    extraServiceConfig =
      { pkgs }:
      {
        federation = {
          mode = "peer";
          defaultRelay = "relay";
          peers = {
            relay = {
              url = "http://relay:${toString federationPort}";
              secretFile = "${secretsDir}/relay.secret";
              trustedRelay = true;
              relayForNodes = [ "laptop1" ];
            }
            // mkLeafUrlAttrs "relay";
            laptop1 = {
              url = "http://laptop1:${toString federationPort}";
              secretFile = "${secretsDir}/laptop1.secret";
              via = "relay";
            }
            // mkLeafUrlAttrs "laptop1";
          };
        };

        sessions.identities.agnes = {
          secretFile = "${secretsDir}/agnes.secret";
          description = "Federated worker identity on laptop2";
          roles = [ "worker" ];
          allowTakeover = true;
          wakeCommand = [
            "${pkgs.coreutils}/bin/touch"
            "/var/lib/agentelegraph/agnes-woke"
          ];
          wakeCooldownSeconds = 1;
          wakeTimeoutSeconds = 30;
          wakeWorkingDir = "/var/lib/agentelegraph";
        };

        policy = {
          enforce = true;
          grants = [
            {
              from = [ "hank@laptop1" ];
              to = [
                "agnes"
                "role:worker"
              ];
            }
            {
              from = [
                "agnes"
                "role:worker"
              ];
              to = [ "hank@laptop1" ];
            }
          ];
        };
      };
  };
}
