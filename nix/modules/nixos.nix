defaultPackage:
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  inherit (lib)
    hasPrefix
    hasSuffix
    mkDefault
    mkIf
    mkOption
    optional
    removeSuffix
    types
    unique
    ;

  common = import ./common-options.nix {
    inherit lib pkgs;
    defaultPackage = defaultPackage pkgs.stdenv.hostPlatform.system;
  };

  cfg = config.services.agentelegraph;
  stateDir = "/var/lib/agentelegraph";
  systemConfigFile = common.mkSystemConfigFile cfg;
  effectivePort = if cfg.port != null then cfg.port else 7337;
  federationEnabled = cfg.federation.mode != null && cfg.federation.mode != "disabled";
  effectiveLeafPort =
    if cfg.federation.nats.leafPort != null then cfg.federation.nats.leafPort else 7422;

  stripTrailingSlashes =
    p: if p != "/" && hasSuffix "/" p then stripTrailingSlashes (removeSuffix "/" p) else p;

  isOutsideStateDir =
    p:
    hasPrefix "/" p
    && p != "/"
    && p != stateDir
    && !(hasPrefix "${stateDir}/" p)
    && !(hasPrefix builtins.storeDir p);

  customReadWritePaths = unique (
    builtins.filter isOutsideStateDir (
      map
        (
          entry:
          let
            raw = stripTrailingSlashes (toString entry.value);
          in
          if entry.isFile then builtins.dirOf raw else raw
        )
        (
          builtins.filter (entry: entry.value != null) [
            {
              value = cfg.storage.bboltPath;
              isFile = true;
            }
            {
              value = cfg.storage.archive.dir;
              isFile = false;
            }
            {
              value = cfg.federation.nats.storeDir;
              isFile = false;
            }
            {
              value = cfg.tailscale.stateDir;
              isFile = false;
            }
            {
              value = cfg.eventLog.sinks.file.path;
              isFile = true;
            }
          ]
        )
    )
  );
in
{
  key = "agentelegraph-nixos-module";

  options.services.agentelegraph = common.mkOptions // {
    user = mkOption {
      type = types.str;
      default = "agentelegraph";
      description = "User account under which the agentelegraph systemd service runs.";
    };

    group = mkOption {
      type = types.str;
      default = "agentelegraph";
      description = "Group under which the agentelegraph systemd service runs.";
    };

    environmentFile = mkOption {
      type = types.nullOr (types.either types.path types.str);
      default = null;
      description = "Optional systemd EnvironmentFile path supplying runtime secret environment variables (must not reside in the Nix store).";
    };

    openFirewall = mkOption {
      type = types.bool;
      default = false;
      description = "Whether to open services.agentelegraph.port (default 7337) and, when federation is enabled without tailscale.enabled, services.agentelegraph.federation.nats.leafPort (default 7422) in the NixOS firewall.";
    };
  };

  config = mkIf cfg.enable {
    assertions =
      common.mkAssertions cfg
      ++ optional (cfg.environmentFile != null) {
        assertion = !(hasPrefix builtins.storeDir (toString cfg.environmentFile));
        message = "services.agentelegraph.environmentFile must reference a runtime file outside ${builtins.storeDir}.";
      };

    environment = {
      systemPackages = [ cfg.package ];
      etc = mkIf (systemConfigFile != null) {
        "agentelegraph/config.yaml".source = systemConfigFile;
      };
    };

    users.users = mkIf (cfg.user == "agentelegraph") {
      agentelegraph = {
        isSystemUser = true;
        group = cfg.group;
        home = stateDir;
        description = "agentelegraph Streamable HTTP MCP broker";
      };
    };

    users.groups = mkIf (cfg.group == "agentelegraph") {
      agentelegraph = { };
    };

    systemd.services.agentelegraph = {
      description = "agentelegraph Streamable HTTP MCP broker";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      path = [ cfg.package ];
      environment = {
        HOME = stateDir;
      };

      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;
        StateDirectory = "agentelegraph";
        StateDirectoryMode = "0700";
        WorkingDirectory = stateDir;
        ExecStart = utils.escapeSystemdExecArgs (common.mkProgramArguments cfg);
        Restart = "on-failure";
        RestartSec = "1s";
        EnvironmentFile = mkIf (cfg.environmentFile != null) [ (toString cfg.environmentFile) ];

        # Systemd hardening compatible with both NixOS hosts and sandboxed systemd-nspawn containers.
        AmbientCapabilities = "";
        CapabilityBoundingSet = "";
        LockPersonality = true;
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = mkDefault true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectSystem = mkDefault "strict";
        ReadWritePaths = mkIf (customReadWritePaths != [ ]) customReadWritePaths;
        RemoveIPC = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ]
        ++ optional cfg.tailscale.enabled "AF_NETLINK";
        RestrictNamespaces = mkDefault true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
          "~@resources"
        ];
        UMask = "0077";
      };
    };

    networking.firewall = mkIf cfg.openFirewall {
      allowedTCPPorts = unique (
        [ effectivePort ] ++ optional (federationEnabled && !cfg.tailscale.enabled) effectiveLeafPort
      );
    };
  };
}
