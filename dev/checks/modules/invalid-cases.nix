{
  lib,
  harness,
}:
let
  inherit (harness)
    dummyPlugin
    userOverrideFile
    evalWith
    ;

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
      name = "bbolt-backend-with-external-fields";
      service = {
        plugins.storage.backends.bbolt = {
          kind = "bbolt";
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
in
{
  inherit
    invalidConfigCases
    assertInvalidCases
    assertInlineSecretsRejected
    ;
}
