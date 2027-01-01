{ lib }:
let
  inherit (lib)
    mkOption
    types
    ;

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
      leafUrl = mkOption {
        type = types.str;
        description = "NATS Leaf Node dial URL (nats://host:port or tls://host:port; no embedded credentials, path, query, or fragment).";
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
in
{
  inherit
    archiveRuleSubmodule
    federationPeerSubmodule
    policyGrantSubmodule
    staticIdentitySubmodule
    ;
}
