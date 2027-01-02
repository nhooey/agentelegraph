{
  pkgs,
  harness,
}:
let
  inherit (pkgs) lib;
  inherit (harness)
    expectedPackage
    userOverrideFile
    evalWith
    ;

  commonForHost = import ../../../nix/modules/common-options.nix {
    inherit lib pkgs;
    defaultPackage = expectedPackage;
  };

  # Nix-specific eval-time assertions (store-path leak prevention and option conflicts).
  nixAssertionCases = [
    {
      name = "identity-store-secret-file";
      service.sessions.identities.leaked.secretFile = userOverrideFile;
    }
    {
      name = "server-admin-token-store-file";
      service.server.adminTokenFile = userOverrideFile;
    }
    {
      name = "peer-store-secret-file";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers.laptop2 = {
            leafUrl = "nats://laptop2:7422";
            secretFile = userOverrideFile;
          };
        };
      };
    }
    {
      name = "federation-nats-store-dir-in-store";
      service.federation.nats.storeDir = userOverrideFile;
    }
    {
      name = "tailscale-auth-key-store-file";
      service.tailscale = {
        enabled = true;
        authKeyFile = userOverrideFile;
      };
    }
    {
      name = "tailscale-state-dir-in-store";
      service.tailscale = {
        enabled = true;
        stateDir = userOverrideFile;
      };
    }
    {
      name = "event-log-file-path-in-store";
      service.eventLog = {
        enabled = true;
        sinks.file.path = userOverrideFile;
      };
    }
    {
      name = "storage-bbolt-path-in-store";
      service.storage.bboltPath = userOverrideFile;
    }
    {
      name = "storage-archive-dir-in-store";
      service.storage.archive.dir = userOverrideFile;
    }
    {
      name = "ttl-seconds-conflict";
      service = {
        ttlSeconds = 300;
        sessions.ttlSeconds = 600;
      };
    }
  ];

  # Schema and semantic validation delegated to build-time `agentelegraph config check --system-config`.
  configCheckInvalidCases = [
    {
      name = "identity-both-secrets";
      service.sessions.identities.conflict = {
        secretEnv = "CONFLICT_SECRET";
        secretFile = "/run/secrets/conflict";
      };
    }
    {
      name = "identity-empty-missing-secret";
      service.sessions.identities.missing = { };
    }
    {
      name = "federation-peer-mode-without-node-id";
      service.federation.mode = "peer";
    }
    {
      name = "node-id-uppercase";
      service.node.id = "Laptop-1";
    }
    {
      name = "peer-invalid-node-id";
      service = {
        node.id = "laptop1";
        federation = {
          mode = "peer";
          peers."Bad-Peer" = {
            leafUrl = "nats://10.0.0.2:7422";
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
            leafUrl = "nats://alice:hunter2-inline@laptop2:7422";
            secretEnv = "PEER_SECRET";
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
              leafUrl = "nats://10.0.0.2:7422";
              secretEnv = "B_SECRET";
            };
            laptop2 = {
              leafUrl = "nats://10.0.0.3:7422";
              secretEnv = "L_SECRET";
              via = "peer-b";
            };
          };
        };
      };
    }
    {
      name = "server-allowed-origin-with-path";
      service.server.allowedOrigins = [ "https://example.internal/path" ];
    }
    {
      name = "tailscale-control-url-embedded-credentials";
      mustNotContain = [
        "hunter2-inline"
        "alice:"
      ];
      service.tailscale = {
        enabled = true;
        controlUrl = "https://alice:hunter2-inline@headscale.example.internal";
      };
    }
    {
      name = "event-log-nats-stream-invalid";
      service.eventLog = {
        enabled = true;
        sinks.nats.stream = "bad stream!";
      };
    }
    {
      name = "storage-archive-min-age-invalid";
      service.storage.archive.minAge = "-5h";
    }
    {
      name = "storage-archive-target-ratio-out-of-range";
      service.storage.archive.targetRatio = 1.0;
    }
    {
      name = "storage-archive-rule-empty";
      service.storage.archive.rules = [ { } ];
    }
    {
      name = "policy-grant-empty-from";
      service.policy.grants = [
        {
          from = [ ];
          to = [ "worker" ];
        }
      ];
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
      in
      assert lib.assertMsg (failedMessages != [ ]) "${name} must fail Nix assertion for `${case.name}`";
      true
    ) nixAssertionCases;

  mkInvalidConfigCheckScript =
    name: module: stubOption:
    lib.concatMapStringsSep "\n" (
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
        rawFile = commonForHost.mkRawSystemConfigFile evaluated.config.services.agentelegraph;
        forbiddenChecks = lib.concatMapStringsSep "\n" (forbidden: ''
          if grep --fixed-strings --quiet -- ${lib.escapeShellArg forbidden} "$err_file"; then
            echo "FAIL (${name}): config check output leaked forbidden token for ${case.name}" >&2
            cat "$err_file" >&2
            exit 1
          fi
        '') (case.mustNotContain or [ ]);
      in
      assert lib.assertMsg (builtins.all (a: a.assertion) evaluated.config.assertions)
        "${name} build-time config-check case `${case.name}` should pass Nix assertions and fail in `agentelegraph config check`";
      assert lib.assertMsg (
        rawFile != null
      ) "${name} build-time config-check case `${case.name}` must serialize a non-empty raw YAML";
      ''
        err_file="$TMPDIR/err-${case.name}.log"
        if HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe expectedPackage} config check \
          --system-config ${lib.escapeShellArg "${rawFile}"} >"$err_file" 2>&1; then
          echo "FAIL (${name}): expected config check to reject ${case.name}" >&2
          exit 1
        fi
        ${forbiddenChecks}
      ''
    ) configCheckInvalidCases;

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
                    leafUrl = "nats://laptop2:7422";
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
    nixAssertionCases
    configCheckInvalidCases
    assertInvalidCases
    assertInlineSecretsRejected
    mkInvalidConfigCheckScript
    ;
}
