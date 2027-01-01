{
  lib,
  defaultPackage,
  submodules,
}:
let
  inherit (lib)
    mkEnableOption
    mkOption
    types
    ;

  inherit (submodules)
    archiveRuleSubmodule
    federationPeerSubmodule
    mkExternalPluginSubmodule
    policyGrantSubmodule
    staticIdentitySubmodule
    ;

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
                    "bbolt"
                    "external"
                  ];
                  default = "external";
                  description = "Storage backend kind (bbolt or external).";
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
in
{
  inherit mkOptions;
}
