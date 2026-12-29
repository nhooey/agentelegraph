{
  pkgs,
  homeManagerModule,
  darwinModule,
  nixosModule ? null,
  goPackage ? null,
}:
let
  inherit (pkgs) lib;

  yamlFormat = pkgs.formats.yaml { };

  dummyPlugin = pkgs.writeShellScriptBin "agentelegraph-mux-demo" "exit 0";

  userOverrideFile = yamlFormat.generate "agentelegraph-user-override.yaml" {
    plugins.multiplexer.plugins.demo.timeout_ms = 4000;
  };

  assertionOption = lib.mkOption {
    type = lib.types.listOf (
      lib.types.submodule {
        options = {
          assertion = lib.mkOption { type = lib.types.bool; };
          message = lib.mkOption { type = lib.types.str; };
        };
      }
    );
    default = [ ];
  };

  indexOf =
    needle: list:
    let
      len = builtins.length list;
      go =
        idx:
        if idx >= len then
          null
        else if builtins.elemAt list idx == needle then
          idx
        else
          go (idx + 1);
    in
    go 0;

  nixosUtils = import (pkgs.path + "/nixos/lib/utils.nix") {
    inherit lib pkgs;
    config = { };
  };

  evalWith =
    module: stubOption: extraModules:
    lib.evalModules {
      modules = [
        {
          config._module.args = {
            inherit pkgs;
            utils = nixosUtils;
          };
          options = stubOption // {
            assertions = assertionOption;
          };
        }
        module
      ]
      ++ extraModules;
    };

  homeManagerStubOptions = {
    home.packages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
    };
    launchd.agents = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
  };

  darwinStubOptions = {
    environment.systemPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
    };
    launchd.user.agents = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
  };

  nixosStubOptions = {
    environment.systemPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
    };
    networking.hostName = lib.mkOption {
      type = lib.types.str;
      default = "test-host";
    };
    networking.firewall.allowedTCPPorts = lib.mkOption {
      type = lib.types.listOf lib.types.port;
      default = [ ];
    };
    users.users = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
    users.groups = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
    systemd.services = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
    systemd.tmpfiles.rules = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
    };
  };

  expectedPackage =
    (evalWith darwinModule darwinStubOptions [
      { services.agentelegraph.enable = true; }
    ]).config.services.agentelegraph.package;

  resolvedNixosModule =
    if nixosModule != null then
      nixosModule
    else
      import ../../nix/modules/nixos.nix (_system: expectedPackage);

  fullStructuredServiceConfig = {
    enable = true;
    port = 7337;
    logLevel = "debug";
    configFile = userOverrideFile;
    server = {
      allowedHosts = [
        "laptop1"
        "laptop1.tailnet.ts.net:7337"
      ];
      allowedOrigins = [ "https://console.example.internal" ];
      adminTokenEnv = "BROKER_ADMIN_TOKEN";
    };
    node.id = "laptop-1";
    federation = {
      mode = "peer";
      defaultRelay = "relay";
      maxConcurrentPeers = 4;
      requestTimeoutMs = 5000;
      initialBackoffMs = 250;
      maxBackoffMs = 15000;
      relayPullIntervalSeconds = 15;
      peers = {
        relay = {
          url = "https://relay.tailnet.ts.net:7337";
          secretEnv = "RELAY_PEER_SECRET";
          trustedRelay = true;
          relayForNodes = [
            "laptop-2"
            "workstation-a"
          ];
        };
        laptop-2 = {
          url = "http://[::1]:7338";
          secretFile = "/run/agentelegraph-secrets/laptop-2.secret";
          via = "relay";
        };
        workstation-a = {
          url = "https://workstation.example.internal/agentelegraph";
          secretEnv = "WORKSTATION_SECRET";
        };
      };
    };
    plugins.multiplexer = {
      syncTitle = false;
      order = [
        "demo"
        "tmux"
      ];
      plugins.demo = {
        package = dummyPlugin;
        args = [ "--stdio" ];
        env.DEMO_FLAG = "1";
        timeoutMs = 2500;
        startup = "lazy";
        restartPolicy = "never";
        options.customCamel = true;
      };
    };
    sessions = {
      ttlSeconds = 600;
      maxWaitSeconds = 0;
      identities = {
        hank = {
          secretEnv = "HANK_SECRET";
          description = "Coordinator bot";
          roles = [ "coordinator" ];
          allowTakeover = true;
          wakeCommand = [
            "codex"
            "exec"
            "Check agentelegraph inbox"
          ];
          wakeCooldownSeconds = 45;
          wakeTimeoutSeconds = 180;
          wakeWorkingDir = "~/repos/app";
        };
        agnes = {
          secretFile = "/run/secrets/agnes";
          roles = [ "worker" ];
          allowTakeover = false;
        };
      };
    };
    messages = {
      defaultAckTimeoutSeconds = 90;
      redeliverOnAckTimeout = true;
      maxDeliveryAttempts = 4;
      defaultUnreadAlertAfterSeconds = 120;
      unreadAlertPollIntervalMs = 500;
    };
    policy = {
      enforce = true;
      grants = [
        {
          from = [ "role:coordinator" ];
          to = [ "role:worker" ];
          broadcast = true;
        }
      ];
    };
    display = {
      quoteThread = false;
      outboundUnreadFooter = true;
      outboundUnreadMaxItems = 3;
    };
  };

  relayServiceConfig = {
    enable = true;
    node.id = "relay-01";
    federation = {
      mode = "relay";
      peers = {
        laptop-1 = {
          url = "http://10.99.0.11:7337";
          secretFile = "/run/agentelegraph-secrets/laptop-1.secret";
        };
        laptop-2 = {
          url = "http://10.99.0.12:7337";
          secretFile = "/run/agentelegraph-secrets/laptop-2.secret";
        };
      };
    };
  };

  sixtyFourAs = lib.concatStrings (builtins.genList (_: "a") 64);

  # Table-driven invalid configuration cases shared across Home Manager, Darwin, and NixOS.
  invalidConfigCases = [
    {
      name = "external-plugin-missing-command";
      service = {
        plugins.multiplexer.plugins.broken = { };
      };
    }
    {
      name = "external-plugin-blank-command";
      service = {
        plugins.multiplexer.plugins.blank.command = "   ";
      };
    }
    {
      name = "external-plugin-conflicting-command";
      service = {
        plugins.multiplexer.plugins.conflict = {
          package = dummyPlugin;
          command = "/usr/bin/other-mux";
        };
      };
    }
    {
      name = "sqlite-backend-with-external-fields";
      service = {
        plugins.storage.backends.sqlite = {
          kind = "sqlite";
          package = dummyPlugin;
        };
      };
    }
    {
      name = "identity-both-secrets";
      service = {
        sessions.identities.conflict = {
          secretEnv = "CONFLICT_SECRET";
          secretFile = "/run/secrets/conflict";
        };
      };
    }
    {
      name = "identity-missing-secret";
      service = {
        sessions.identities.missing = {
          description = "Missing secret source";
        };
      };
    }
    {
      name = "identity-store-secret-file";
      service = {
        sessions.identities.leaked = {
          secretFile = userOverrideFile;
        };
      };
    }
    {
      name = "federation-peer-mode-without-node-id";
      service = {
        federation.mode = "peer";
      };
    }
    {
      name = "federation-relay-mode-without-node-id";
      service = {
        federation.mode = "relay";
      };
    }
    {
      name = "node-id-uppercase-while-disabled";
      service = {
        node.id = "Laptop-1";
        federation.mode = "disabled";
      };
    }
    {
      name = "node-id-leading-hyphen";
      service = {
        node.id = "-leading";
      };
    }
    {
      name = "node-id-trailing-hyphen";
      service = {
        node.id = "trailing-";
      };
    }
    {
      name = "node-id-reserved-broker";
      service = {
        node.id = "_broker";
      };
    }
    {
      name = "node-id-at-sign";
      service = {
        node.id = "bad@node";
      };
    }
    {
      name = "node-id-too-long";
      service = {
        node.id = sixtyFourAs;
      };
    }
    {
      name = "peer-invalid-node-id";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers."Bad-Peer" = {
            url = "http://10.0.0.2:7337";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-equals-local-node-id";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop1 = {
            url = "http://127.0.0.1:7337";
            secretEnv = "SELF_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-not-a-url";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "not-a-url";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-ftp-scheme";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "ftp://laptop2:7337";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-missing-host";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-port-only";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://:7337";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-triple-slash";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http:///no-host";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-embedded-credentials";
      mustNotContain = [
        "hunter2-inline"
        "alice:"
      ];
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "https://alice:hunter2-inline@laptop2.example:7337";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-query";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337?foo=bar";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-fragment";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337#frag";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-port-out-of-range";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:99999";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-url-whitespace";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = " http://laptop2:7337 ";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-missing-secret";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
          };
        };
      };
    }
    {
      name = "peer-both-secrets";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretEnv = "PEER_SECRET";
            secretFile = "/run/agentelegraph-secrets/laptop2.secret";
          };
        };
      };
    }
    {
      name = "peer-bad-secret-env";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretEnv = "PEER=BAD";
          };
        };
      };
    }
    {
      name = "peer-blank-secret-file";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretFile = "   ";
          };
        };
      };
    }
    {
      name = "peer-store-secret-file";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretFile = userOverrideFile;
          };
        };
      };
    }
    {
      name = "peer-relay-for-nodes-without-trusted-relay";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretEnv = "PEER_SECRET";
            trustedRelay = false;
            relayForNodes = [ "laptop3" ];
          };
        };
      };
    }
    {
      name = "peer-relay-for-nodes-invalid-id";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.relay = {
            url = "http://relay:7337";
            secretEnv = "RELAY_SECRET";
            trustedRelay = true;
            relayForNodes = [
              "laptop2"
              "Bad_Node"
            ];
          };
        };
      };
    }
    {
      name = "peer-via-unknown";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            secretEnv = "PEER_SECRET";
            via = "ghost-relay";
          };
        };
      };
    }
    {
      name = "peer-via-self";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.relay = {
            url = "http://relay:7337";
            secretEnv = "RELAY_SECRET";
            trustedRelay = true;
            via = "relay";
          };
        };
      };
    }
    {
      name = "peer-via-untrusted";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers = {
            peer-b = {
              url = "http://10.0.0.2:7337";
              secretEnv = "B_SECRET";
            };
            laptop2 = {
              url = "http://10.0.0.3:7337";
              secretEnv = "L_SECRET";
              via = "peer-b";
            };
          };
        };
      };
    }
    {
      name = "peer-via-cycle";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers = {
            relay-a = {
              url = "http://10.0.0.2:7337";
              secretEnv = "A_SECRET";
              trustedRelay = true;
              via = "relay-b";
            };
            relay-b = {
              url = "http://10.0.0.3:7337";
              secretEnv = "B_SECRET";
              trustedRelay = true;
              via = "relay-a";
            };
          };
        };
      };
    }
    {
      name = "default-relay-unknown";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          defaultRelay = "missing-relay";
        };
      };
    }
    {
      name = "default-relay-equals-local-node";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          defaultRelay = "laptop1";
        };
      };
    }
    {
      name = "default-relay-untrusted";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          defaultRelay = "laptop2";
          peers.laptop2 = {
            url = "http://10.0.0.2:7337";
            secretEnv = "L_SECRET";
          };
        };
      };
    }
    {
      name = "default-relay-non-direct";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          defaultRelay = "relay-a";
          peers = {
            relay-root = {
              url = "http://10.0.0.2:7337";
              secretEnv = "R_SECRET";
              trustedRelay = true;
            };
            relay-a = {
              url = "http://10.0.0.3:7337";
              secretEnv = "A_SECRET";
              trustedRelay = true;
              via = "relay-root";
            };
          };
        };
      };
    }
    {
      name = "federation-max-concurrent-peers-over-max";
      service = {
        federation.maxConcurrentPeers = 257;
      };
    }
    {
      name = "federation-request-timeout-over-max";
      service = {
        federation.requestTimeoutMs = 300001;
      };
    }
    {
      name = "federation-initial-backoff-over-max";
      service = {
        federation.initialBackoffMs = 3600001;
      };
    }
    {
      name = "federation-max-backoff-over-max";
      service = {
        federation.maxBackoffMs = 3600001;
      };
    }
    {
      name = "federation-backoff-inverted";
      service = {
        federation = {
          initialBackoffMs = 5000;
          maxBackoffMs = 1000;
        };
      };
    }
    {
      name = "federation-initial-backoff-exceeds-default-max";
      service = {
        federation.initialBackoffMs = 60000;
      };
    }
    {
      name = "federation-max-backoff-below-default-initial";
      service = {
        federation.maxBackoffMs = 100;
      };
    }
    {
      name = "federation-relay-pull-over-max";
      service = {
        federation.relayPullIntervalSeconds = 86401;
      };
    }
    {
      name = "server-allowed-host-blank";
      service = {
        server.allowedHosts = [ "   " ];
      };
    }
    {
      name = "server-allowed-origin-with-path";
      service = {
        server.allowedOrigins = [ "https://example.internal/path" ];
      };
    }
    {
      name = "server-admin-token-both";
      service = {
        server = {
          adminTokenEnv = "ADMIN_TOKEN";
          adminTokenFile = "/run/agentelegraph-secrets/admin.token";
        };
      };
    }
    {
      name = "server-admin-token-store-file";
      service = {
        server.adminTokenFile = userOverrideFile;
      };
    }
    {
      name = "peer-leaf-url-http-scheme";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "http://laptop2:7422";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-leaf-url-missing-port";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "nats://laptop2";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-leaf-url-embedded-credentials";
      mustNotContain = [
        "hunter2-inline"
        "alice:"
      ];
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "nats://alice:hunter2-inline@laptop2:7422";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-leaf-url-query";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "nats://laptop2:7422?foo=bar";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-leaf-url-fragment";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "nats://laptop2:7422#frag";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "peer-leaf-url-path";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            url = "http://laptop2:7337";
            leafUrl = "nats://laptop2:7422/extra";
            secretEnv = "PEER_SECRET";
          };
        };
      };
    }
    {
      name = "federation-nats-store-dir-in-store";
      service = {
        federation.nats.storeDir = userOverrideFile;
      };
    }
    {
      name = "tailscale-auth-key-both";
      service = {
        tailscale = {
          enabled = true;
          authKeyEnv = "TS_AUTHKEY";
          authKeyFile = "/run/agentelegraph-secrets/ts.key";
        };
      };
    }
    {
      name = "tailscale-auth-key-store-file";
      service = {
        tailscale = {
          enabled = true;
          authKeyFile = userOverrideFile;
        };
      };
    }
    {
      name = "tailscale-state-dir-in-store";
      service = {
        tailscale = {
          enabled = true;
          stateDir = userOverrideFile;
        };
      };
    }
    {
      name = "tailscale-control-url-embedded-credentials";
      mustNotContain = [
        "hunter2-inline"
        "alice:"
      ];
      service = {
        tailscale = {
          enabled = true;
          controlUrl = "https://alice:hunter2-inline@headscale.example.internal";
        };
      };
    }
    {
      name = "tailscale-hostname-blank";
      service = {
        tailscale = {
          enabled = true;
          hostname = "   ";
        };
      };
    }
    {
      name = "tailscale-grant-capability-blank";
      service = {
        tailscale = {
          enabled = true;
          grantCapability = "   ";
        };
      };
    }
    {
      name = "event-log-file-path-in-store";
      service = {
        eventLog = {
          enabled = true;
          sinks.file.path = userOverrideFile;
        };
      };
    }
    {
      name = "event-log-nats-stream-invalid";
      service = {
        eventLog = {
          enabled = true;
          sinks.nats.stream = "bad stream!";
        };
      };
    }
    {
      name = "storage-bbolt-path-in-store";
      service = {
        storage.bboltPath = userOverrideFile;
      };
    }
    {
      name = "storage-bbolt-path-blank";
      service = {
        storage.bboltPath = "   ";
      };
    }
    {
      name = "storage-archive-dir-in-store";
      service = {
        storage.archive.dir = userOverrideFile;
      };
    }
    {
      name = "storage-archive-min-age-invalid";
      service = {
        storage.archive.minAge = "-5h";
      };
    }
    {
      name = "storage-archive-max-age-invalid";
      service = {
        storage.archive.maxAge = "30w";
      };
    }
    {
      name = "storage-archive-sweep-interval-zero";
      service = {
        storage.archive.sweepInterval = "0s";
      };
    }
    {
      name = "storage-archive-target-ratio-out-of-range";
      service = {
        storage.archive.targetRatio = 1.0;
      };
    }
    {
      name = "storage-archive-compact-ratio-out-of-range";
      service = {
        storage.archive.compactMinReclaimRatio = 1.5;
      };
    }
    {
      name = "storage-archive-rule-empty";
      service = {
        storage.archive.rules = [ { } ];
      };
    }
    {
      name = "storage-archive-rule-blank-match-session";
      service = {
        storage.archive.rules = [
          {
            matchSession = "   ";
          }
        ];
      };
    }
    {
      name = "storage-archive-rule-invalid-when-age";
      service = {
        storage.archive.rules = [
          {
            whenAge = "bogus";
          }
        ];
      };
    }
  ];

  assertInvalidCases =
    name: module: stubOption:
    builtins.all (
      case:
      let
        evaluated = evalWith module stubOption [
          {
            services.agentelegraph = {
              enable = true;
            }
            // case.service;
          }
        ];
        failedMessages = map (a: a.message) (builtins.filter (a: !a.assertion) evaluated.config.assertions);
        hasFailure = failedMessages != [ ];
        noSecretLeak = builtins.all (
          forbidden: builtins.all (msg: !(lib.hasInfix forbidden msg)) failedMessages
        ) (case.mustNotContain or [ ]);
      in
      assert lib.assertMsg hasFailure "${name} must fail assertion for invalid case `${case.name}`";
      assert lib.assertMsg noSecretLeak
        "${name} assertion message leaked forbidden token for `${case.name}`";
      true
    ) invalidConfigCases;

  assertInlineSecretsRejected =
    name: module: stubOption:
    let
      inlinePeerSecret = builtins.tryEval (
        builtins.deepSeq
          (evalWith module stubOption [
            {
              services.agentelegraph = {
                enable = true;
                node.id = "laptop1";
                federation = {
                  mode = "peer";
                  peers.laptop2 = {
                    url = "http://laptop2:7337";
                    secret = "inline-forbidden";
                  };
                };
              };
            }
          ]).config.services.agentelegraph.federation.peers.laptop2
          true
      );
      inlineIdentitySecret = builtins.tryEval (
        builtins.deepSeq
          (evalWith module stubOption [
            {
              services.agentelegraph = {
                enable = true;
                sessions.identities.hank = {
                  secret = "inline-forbidden";
                };
              };
            }
          ]).config.services.agentelegraph.sessions.identities.hank
          true
      );
      inlineTailscaleAuthKey = builtins.tryEval (
        builtins.deepSeq
          (evalWith module stubOption [
            {
              services.agentelegraph = {
                enable = true;
                tailscale = {
                  enabled = true;
                  authKey = "inline-forbidden";
                };
              };
            }
          ]).config.services.agentelegraph.tailscale
          true
      );
    in
    assert lib.assertMsg (
      !inlinePeerSecret.success
    ) "${name} must structurally reject inline `secret` option on federation.peers";
    assert lib.assertMsg (
      !inlineIdentitySecret.success
    ) "${name} must structurally reject inline `secret` option on sessions.identities";
    assert lib.assertMsg (
      !inlineTailscaleAuthKey.success
    ) "${name} must structurally reject inline `authKey` option on tailscale";
    true;

  evalLaunchdModuleCheck =
    name: module: stubOption: getPackages: getProgramArguments:
    let
      baseEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            port = 7337;
            logLevel = "debug";
          };
        }
      ];

      fullEval = evalWith module stubOption [
        {
          services.agentelegraph = fullStructuredServiceConfig;
        }
      ];

      relayEval = evalWith module stubOption [
        {
          services.agentelegraph = relayServiceConfig;
        }
      ];

      explicitCommandEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            plugins.multiplexer.plugins.custom.command = "custom-mux";
          };
        }
      ];

      goStorageEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            storage = {
              bboltPath = "/var/lib/agentelegraph/broker.bbolt";
              autoMigrateSqlite = true;
              archive = {
                enabled = true;
                dir = "/var/lib/agentelegraph/archive";
                includeInQueries = true;
                minAge = "12h";
                maxAge = "14d";
                maxActiveBytes = 33554432;
                maxActiveMessages = 25000;
                targetRatio = 0.75;
                mode = "any";
                sweepInterval = "30m";
                compactAfterArchive = true;
                compactMinReclaimRatio = 0.2;
                rules = [
                  {
                    matchSession = "ci-*";
                    matchThread = "build-*";
                    whenAge = "3d";
                    whenCount = 5000;
                    whenSizeBytes = 1048576;
                  }
                ];
              };
            };
          };
        }
      ];

      basePackages = getPackages baseEval.config;
      baseArgs = getProgramArguments baseEval.config;
      resolvedPackage = baseEval.config.services.agentelegraph.package;

      fullPackages = getPackages fullEval.config;
      fullArgs = getProgramArguments fullEval.config;
      systemConfigIdx = indexOf "--system-config" fullArgs;
      configIdx = indexOf "--config" fullArgs;
      systemConfigArg = builtins.elemAt fullArgs (systemConfigIdx + 1);
      configArg = builtins.elemAt fullArgs (configIdx + 1);

      relayArgs = getProgramArguments relayEval.config;
      relaySystemConfigIdx = indexOf "--system-config" relayArgs;
      relaySystemConfigArg = builtins.elemAt relayArgs (relaySystemConfigIdx + 1);

      goStorageArgs = getProgramArguments goStorageEval.config;
      goStorageSystemConfigIdx = indexOf "--system-config" goStorageArgs;
      goStorageSystemConfigArg = builtins.elemAt goStorageArgs (goStorageSystemConfigIdx + 1);

      resolvedDemoCommand =
        fullEval.config.services.agentelegraph.plugins.multiplexer.plugins.demo.command;

      serialized = builtins.toJSON baseEval.config.launchd;
    in
    assert lib.assertMsg (builtins.elem resolvedPackage basePackages)
      "${name} must include services.agentelegraph.package in its packages list";
    assert lib.assertMsg (
      baseEval.config.assertions == [ ]
    ) "${name} base evaluation must not emit assertions when optional sections are unconfigured";
    assert lib.assertMsg (
      indexOf "--system-config" baseArgs == null
    ) "${name} must omit --system-config when structured config sections are empty";
    assert lib.assertMsg (
      resolvedDemoCommand == lib.getExe dummyPlugin
    ) "${name} must auto-resolve external plugin command via lib.getExe when package is set";
    assert lib.assertMsg (
      builtins.elem resolvedPackage fullPackages && builtins.elem dummyPlugin fullPackages
    ) "${name} must include both services.agentelegraph.package and declared plugin packages";
    assert lib.assertMsg (builtins.all (a: a.assertion) fullEval.config.assertions)
      "${name} valid full config (including server, node, and peer federation) must satisfy all assertions";
    assert lib.assertMsg (builtins.all (
      a: a.assertion
    ) relayEval.config.assertions) "${name} valid relay federation config must satisfy all assertions";
    assert lib.assertMsg (
      systemConfigIdx != null && configIdx != null && systemConfigIdx < configIdx
    ) "${name} must thread --system-config before --config in ProgramArguments";
    assert lib.assertMsg (builtins.hasContext systemConfigArg)
      "${name} --system-config argument must preserve Nix string context";
    assert lib.assertMsg (builtins.hasContext configArg)
      "${name} --config argument must preserve Nix string context for store paths";
    assert lib.assertMsg (builtins.hasContext relaySystemConfigArg)
      "${name} relay --system-config argument must preserve Nix string context";
    assert lib.assertMsg (builtins.all (a: a.assertion)
      explicitCommandEval.config.assertions
    ) "${name} explicit command without package must satisfy all assertions";
    assert lib.assertMsg (
      getPackages explicitCommandEval.config == [ resolvedPackage ]
    ) "${name} explicit command without package must not add extra packages";
    assert lib.assertMsg (builtins.all (a: a.assertion)
      goStorageEval.config.assertions
    ) "${name} valid storage and storage.archive config must satisfy all assertions";
    assert lib.assertMsg (
      goStorageSystemConfigIdx != null && builtins.hasContext goStorageSystemConfigArg
    ) "${name} storage --system-config argument must preserve Nix string context";
    assert assertInlineSecretsRejected name module stubOption;
    assert assertInvalidCases name module stubOption;
    pkgs.runCommand "check-${name}" { } ''
      printf '%s\n' ${lib.escapeShellArg serialized} > "$out"
      grep --quiet "io.github.nhooey.agentelegraph" "$out"
      grep --quiet -- "--port" "$out"

      grep --quiet "sync_title: false" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "timeout_ms: 2500" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "restart_policy: never" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "kind: external" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "customCamel: true" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "secret_env: HANK_SECRET" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "secret_file: /run/secrets/agnes" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "wake_command:" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "wake_cooldown_seconds: 45" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "wake_timeout_seconds: 180" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "wake_working_dir: ~/repos/app" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "default_ack_timeout_seconds: 90" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "outbound_unread_max_items: 3" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "allowed_hosts:" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "allowed_origins:" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "admin_token_env: BROKER_ADMIN_TOKEN" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "id: laptop-1" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "mode: peer" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "default_relay: relay" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "trusted_relay: true" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "relay_for_nodes:" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "max_concurrent_peers: 4" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "request_timeout_ms: 5000" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "initial_backoff_ms: 250" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "max_backoff_ms: 15000" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "relay_pull_interval_seconds: 15" ${lib.escapeShellArg systemConfigArg}
      grep --quiet "secret_file: /run/agentelegraph-secrets/laptop-2.secret" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "syncTitle" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "timeoutMs" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "restartPolicy" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "secretEnv" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "secretFile" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "wakeCommand" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "allowedHosts" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "defaultRelay" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "trustedRelay" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "relayForNodes" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "_isExternalPlugin" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "^storage:" ${lib.escapeShellArg systemConfigArg}

      grep --quiet "bbolt_path: /var/lib/agentelegraph/broker.bbolt" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "auto_migrate_sqlite: true" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "dir: /var/lib/agentelegraph/archive" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "include_in_queries: true" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "min_age: 12h" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "max_age: 14d" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "max_active_bytes: 33554432" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "max_active_messages: 25000" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "target_ratio: 0.75" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "sweep_interval: 30m" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "compact_after_archive: true" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "compact_min_reclaim_ratio: 0.2" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "match_session: ci-\*" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "match_thread: build-\*" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "when_age: 3d" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "when_count: 5000" ${lib.escapeShellArg goStorageSystemConfigArg}
      grep --quiet "when_size_bytes: 1048576" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "bboltPath" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "autoMigrateSqlite" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "includeInQueries" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "sweepInterval" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "compactAfterArchive" ${lib.escapeShellArg goStorageSystemConfigArg}
      ! grep --quiet "compactMinReclaimRatio" ${lib.escapeShellArg goStorageSystemConfigArg}
      ${lib.optionalString (goPackage != null) ''
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe goPackage} config check \
          --system-config ${lib.escapeShellArg goStorageSystemConfigArg}
      ''}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe resolvedPackage} config check \
        --system-config ${lib.escapeShellArg systemConfigArg}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe resolvedPackage} config check \
        --system-config ${lib.escapeShellArg relaySystemConfigArg}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe resolvedPackage} config check \
        --system-config ${lib.escapeShellArg systemConfigArg} \
        --config ${lib.escapeShellArg configArg}

      merged_yaml="$(
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe resolvedPackage} config show \
          --system-config ${lib.escapeShellArg systemConfigArg} \
          --config ${lib.escapeShellArg configArg}
      )"
      printf '%s\n' "$merged_yaml" | grep --quiet "timeout_ms: 4000"
      printf '%s\n' "$merged_yaml" | grep --quiet "id: laptop-1"
      printf '%s\n' "$merged_yaml" | grep --quiet "default_relay: relay"
      printf '%s\n' "$merged_yaml" | grep --quiet ${lib.escapeShellArg (lib.getExe dummyPlugin)}
    '';

  nixosModuleEval =
    let
      name = "nixos-module";
      commonForHost = import ../../nix/modules/common-options.nix {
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
            dbPath = "/var/lib/agentelegraph/custom.sqlite3";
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
                  url = "https://relay.tailnet.ts.net:7337";
                  leafUrl = "tls://relay.tailnet.ts.net:7423";
                  secretFile = "/run/agentelegraph-secrets/relay.secret";
                  trustedRelay = true;
                  relayForNodes = [ "laptop-2" ];
                };
                laptop-2 = {
                  url = "http://[::1]:7338";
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
              autoMigrateSqlite = true;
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
      lib.hasInfix "--db-path" baseService.serviceConfig.ExecStart
      && lib.hasInfix "/var/lib/agentelegraph/broker.sqlite3" baseService.serviceConfig.ExecStart
    ) "${name} must default --db-path to /var/lib/agentelegraph/broker.sqlite3 when dbPath is null";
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
      && lib.hasInfix "/var/lib/agentelegraph/custom.sqlite3" customService.serviceConfig.ExecStart
      && customUserEval.config.networking.firewall.allowedTCPPorts == [ 7444 ]
    ) "${name} must honor custom user, group, dbPath, and firewall port";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      storeEnvFileEval.config.assertions
    ) "${name} must reject environmentFile paths inside the Nix store";
    assert assertInlineSecretsRejected name resolvedNixosModule nixosStubOptions;
    assert assertInvalidCases name resolvedNixosModule nixosStubOptions;
    pkgs.runCommand "check-${name}" { } ''
      printf '%s\n' ${lib.escapeShellArg fullService.serviceConfig.ExecStart} > "$out"
      grep --quiet -- "--system-config" "$out"
      grep --quiet -- "--config" "$out"
      grep --quiet -- "--db-path" "$out"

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
      ! grep --quiet "leaf_url:" ${lib.escapeShellArg "${fullSystemConfigFile}"}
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
      grep --quiet "auto_migrate_sqlite: true" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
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
      ! grep --quiet "autoMigrateSqlite" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ! grep --quiet "sweepInterval" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ! grep --quiet "compactAfterArchive" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ! grep --quiet "compactMinReclaimRatio" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ! grep --quiet "/nix/store" ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ${lib.optionalString (goPackage != null) ''
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe goPackage} config check \
          --system-config ${lib.escapeShellArg "${goExtendedSystemConfigFile}"}
      ''}
    '';

  nspawnNodesEval =
    let
      guestSystem =
        if pkgs.stdenv.hostPlatform.isLinux then pkgs.stdenv.hostPlatform.system else "aarch64-linux";

      # Pure NixOS system evaluation matching `pkgs.testers.runNixOSTest`'s `containers.<name>` base modules.
      nspawnNodesForGuest = import ../../nix/nspawn/federation-nodes.nix {
        nixosModule = resolvedNixosModule;
      };
      nspawnNatsNodesForGuest = import ../../nix/nspawn/federation-nodes.nix {
        nixosModule = resolvedNixosModule;
        transport = "nats";
      };

      evalNspawnContainer =
        nodeName: nodeModule:
        import (pkgs.path + "/nixos/lib/eval-config.nix") {
          inherit lib;
          system = guestSystem;
          baseModules = (import (pkgs.path + "/nixos/modules/module-list.nix")) ++ [
            (pkgs.path + "/nixos/lib/testing/nixos-test-base.nix")
            (pkgs.path + "/nixos/modules/virtualisation/nspawn-container")
            {
              networking.primaryIPAddress = "192.168.1.10";
              networking.primaryIPv6Address = "2001:db8:1::10";
            }
          ];
          modules = [
            nodeModule
            {
              system.stateVersion = lib.trivial.release;
            }
          ];
        };

      relayNixos = evalNspawnContainer "relay" nspawnNodesForGuest.relay;
      laptop1Nixos = evalNspawnContainer "laptop1" nspawnNodesForGuest.laptop1;
      laptop2Nixos = evalNspawnContainer "laptop2" nspawnNodesForGuest.laptop2;

      relayNatsNixos = evalNspawnContainer "relay" nspawnNatsNodesForGuest.relay;
      laptop1NatsNixos = evalNspawnContainer "laptop1" nspawnNatsNodesForGuest.laptop1;
      laptop2NatsNixos = evalNspawnContainer "laptop2" nspawnNatsNodesForGuest.laptop2;

      assertCommonNodeInvariants =
        nodeName: evalResult: expectedMode:
        let
          svc = evalResult.config.services.agentelegraph;
          unit = evalResult.config.systemd.services.agentelegraph;
          peerSecretFiles = lib.mapAttrsToList (_: peer: toString peer.secretFile) svc.federation.peers;
          identitySecretFiles = lib.mapAttrsToList (_: id: toString id.secretFile) svc.sessions.identities;
          allSecretFiles = peerSecretFiles ++ identitySecretFiles;
        in
        assert lib.assertMsg (builtins.all (a: a.assertion)
          evalResult.config.assertions
        ) "nspawn container `${nodeName}` must satisfy all NixOS module assertions";
        assert lib.assertMsg svc.enable "nspawn container `${nodeName}` must enable services.agentelegraph";
        assert lib.assertMsg (
          svc.node.id == nodeName
        ) "nspawn container `${nodeName}` must set node.id = \"${nodeName}\"";
        assert lib.assertMsg (
          svc.federation.mode == expectedMode
        ) "nspawn container `${nodeName}` must set federation.mode = \"${expectedMode}\"";
        assert lib.assertMsg (builtins.elem 7337 evalResult.config.networking.firewall.allowedTCPPorts)
          "nspawn container `${nodeName}` must open TCP port 7337";
        assert lib.assertMsg (
          builtins.elem nodeName svc.server.allowedHosts
          && builtins.elem "192.168.1.10" svc.server.allowedHosts
          && builtins.elem "2001:db8:1::10" svc.server.allowedHosts
        ) "nspawn container `${nodeName}` must allow its hostname and test IPs in server.allowedHosts";
        assert lib.assertMsg (unit.wantedBy == [ ])
          "nspawn container `${nodeName}` must defer starting agentelegraph until runtime secrets are provisioned";
        assert lib.assertMsg
          (
            unit.serviceConfig.StateDirectory == "agentelegraph"
            && unit.serviceConfig.User == "agentelegraph"
            && unit.serviceConfig.Restart == "on-failure"
            && builtins.hasContext unit.serviceConfig.ExecStart
          )
          "nspawn container `${nodeName}` must wire hardened systemd unit with StateDirectory and ExecStart";
        assert lib.assertMsg
          (
            allSecretFiles != [ ]
            && builtins.all (
              path: lib.hasPrefix "/run/agentelegraph-secrets/" path && !(lib.hasPrefix builtins.storeDir path)
            ) allSecretFiles
          )
          "nspawn container `${nodeName}` must read all secrets from /run/agentelegraph-secrets/ outside the Nix store";
        true;

      # Render host-native YAML for each node so `agentelegraph config check` runs natively on both Darwin and Linux.
      commonForHost = import ../../nix/modules/common-options.nix {
        inherit lib pkgs;
        defaultPackage = expectedPackage;
      };
      hostNodes = import ../../nix/nspawn/federation-nodes.nix {
        nixosModule = resolvedNixosModule;
        package = expectedPackage;
      };
      hostNatsNodes = import ../../nix/nspawn/federation-nodes.nix {
        nixosModule = resolvedNixosModule;
        package = if goPackage != null then goPackage else expectedPackage;
        transport = "nats";
      };
      mkHostNodeSystemConfig =
        nodeModule:
        let
          evaluated = lib.evalModules {
            modules = [
              {
                config._module.args = {
                  inherit pkgs;
                  utils = nixosUtils;
                };
                options = nixosStubOptions // {
                  assertions = assertionOption;
                };
              }
              nodeModule
            ];
          };
        in
        commonForHost.mkSystemConfigFile evaluated.config.services.agentelegraph;

      relayYaml = mkHostNodeSystemConfig hostNodes.relay;
      laptop1Yaml = mkHostNodeSystemConfig hostNodes.laptop1;
      laptop2Yaml = mkHostNodeSystemConfig hostNodes.laptop2;

      relayNatsYaml = mkHostNodeSystemConfig hostNatsNodes.relay;
      laptop1NatsYaml = mkHostNodeSystemConfig hostNatsNodes.laptop1;
      laptop2NatsYaml = mkHostNodeSystemConfig hostNatsNodes.laptop2;
    in
    assert assertCommonNodeInvariants "relay" relayNixos "relay";
    assert assertCommonNodeInvariants "laptop1" laptop1Nixos "peer";
    assert assertCommonNodeInvariants "laptop2" laptop2Nixos "peer";
    assert assertCommonNodeInvariants "relay" relayNatsNixos "relay";
    assert assertCommonNodeInvariants "laptop1" laptop1NatsNixos "peer";
    assert assertCommonNodeInvariants "laptop2" laptop2NatsNixos "peer";
    assert lib.assertMsg
      (
        builtins.elem 7422 relayNatsNixos.config.networking.firewall.allowedTCPPorts
        && builtins.elem 7422 laptop1NatsNixos.config.networking.firewall.allowedTCPPorts
        && builtins.elem 7422 laptop2NatsNixos.config.networking.firewall.allowedTCPPorts
        && !relayNatsNixos.config.services.agentelegraph.tailscale.enabled
        && !laptop1NatsNixos.config.services.agentelegraph.tailscale.enabled
        && !laptop2NatsNixos.config.services.agentelegraph.tailscale.enabled
        && !(builtins.elem "AF_NETLINK" relayNatsNixos.config.systemd.services.agentelegraph.serviceConfig.RestrictAddressFamilies)
      )
      "NATS-mode nspawn containers must open TCP port 7422 and keep tailscale disabled without AF_NETLINK";
    assert lib.assertMsg (
      builtins.attrNames relayNixos.config.services.agentelegraph.federation.peers == [
        "laptop1"
        "laptop2"
      ]
    ) "relay container must declare laptop1 and laptop2 peers";
    assert lib.assertMsg (
      laptop1Nixos.config.services.agentelegraph.federation.defaultRelay == "relay"
      && laptop1Nixos.config.services.agentelegraph.federation.peers.relay.trustedRelay
      && laptop1Nixos.config.services.agentelegraph.federation.peers.relay.relayForNodes == [ "laptop2" ]
      && laptop1Nixos.config.services.agentelegraph.federation.peers.laptop2.via == "relay"
    ) "laptop1 container must route laptop2 via trusted relay";
    assert lib.assertMsg (
      laptop2Nixos.config.services.agentelegraph.federation.defaultRelay == "relay"
      && laptop2Nixos.config.services.agentelegraph.federation.peers.relay.trustedRelay
      && laptop2Nixos.config.services.agentelegraph.federation.peers.relay.relayForNodes == [ "laptop1" ]
      && laptop2Nixos.config.services.agentelegraph.federation.peers.laptop1.via == "relay"
      && laptop2Nixos.config.services.agentelegraph.policy.enforce
      && builtins.length laptop2Nixos.config.services.agentelegraph.policy.grants == 2
      && builtins.hasAttr "agnes" laptop2Nixos.config.services.agentelegraph.sessions.identities
      && laptop2Nixos.config.services.agentelegraph.sessions.identities.agnes.wakeCommand != [ ]
    ) "laptop2 container must configure relay routing, enforced policy grants, and agnes wake identity";
    pkgs.runCommand "check-nspawn-nodes-eval" { } ''
      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe expectedPackage} config check \
        --system-config ${lib.escapeShellArg "${relayYaml}"}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe expectedPackage} config check \
        --system-config ${lib.escapeShellArg "${laptop1Yaml}"}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe expectedPackage} config check \
        --system-config ${lib.escapeShellArg "${laptop2Yaml}"}

      grep --quiet "mode: relay" ${lib.escapeShellArg "${relayYaml}"}
      grep --quiet "default_relay: relay" ${lib.escapeShellArg "${laptop1Yaml}"}
      grep --quiet "default_relay: relay" ${lib.escapeShellArg "${laptop2Yaml}"}
      grep --quiet "enforce: true" ${lib.escapeShellArg "${laptop2Yaml}"}
      grep --quiet "wake_command:" ${lib.escapeShellArg "${laptop2Yaml}"}
      grep --quiet "/var/lib/agentelegraph/agnes-woke" ${lib.escapeShellArg "${laptop2Yaml}"}
      ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${relayYaml}"}
      ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${laptop1Yaml}"}
      ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${laptop2Yaml}"}
      ${lib.optionalString (goPackage != null) ''
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe goPackage} config check \
          --system-config ${lib.escapeShellArg "${relayNatsYaml}"}

        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe goPackage} config check \
          --system-config ${lib.escapeShellArg "${laptop1NatsYaml}"}

        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe goPackage} config check \
          --system-config ${lib.escapeShellArg "${laptop2NatsYaml}"}

        grep --quiet "leaf_port: 7422" ${lib.escapeShellArg "${relayNatsYaml}"}
        grep --quiet "leaf_url: nats://relay:7422" ${lib.escapeShellArg "${laptop1NatsYaml}"}
        grep --quiet "leaf_url: nats://relay:7422" ${lib.escapeShellArg "${laptop2NatsYaml}"}
      ''}

      printf 'relay\nlaptop1\nlaptop2\n' > "$out"
    '';
in
{
  home-manager-module-eval =
    evalLaunchdModuleCheck "home-manager-module" homeManagerModule homeManagerStubOptions
      (cfg: cfg.home.packages)
      (cfg: cfg.launchd.agents.agentelegraph.config.ProgramArguments);

  darwin-module-eval = evalLaunchdModuleCheck "darwin-module" darwinModule darwinStubOptions (
    cfg: cfg.environment.systemPackages
  ) (cfg: cfg.launchd.user.agents.agentelegraph.serviceConfig.ProgramArguments);

  nixos-module-eval = nixosModuleEval;
  nspawn-nodes-eval = nspawnNodesEval;
}
