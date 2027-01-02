{
  pkgs,
  darwinModule,
  nixosModule,
}:
let
  inherit (pkgs) lib;

  yamlFormat = pkgs.formats.yaml { };

  userOverrideFile = yamlFormat.generate "agentelegraph-user-override.yaml" {
    logging.level = "warn";
    multiplexer.fallback = "none";
    display.rule_max_width = 100;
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

  evalWithPkgs =
    targetPkgs: module: stubOption: extraModules:
    lib.evalModules {
      modules = [
        {
          config._module.args = {
            pkgs = targetPkgs;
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

  evalWith = evalWithPkgs pkgs;

  darwinPkgsStub = pkgs // {
    stdenv = pkgs.stdenv // {
      hostPlatform = pkgs.stdenv.hostPlatform // {
        isDarwin = true;
        isLinux = false;
      };
    };
  };

  linuxPkgsStub = pkgs // {
    stdenv = pkgs.stdenv // {
      hostPlatform = pkgs.stdenv.hostPlatform // {
        isDarwin = false;
        isLinux = true;
      };
    };
  };

  homeManagerStubOptions = {
    home = {
      packages = lib.mkOption {
        type = lib.types.listOf lib.types.package;
        default = [ ];
      };
      sessionVariables = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = { };
      };
    };
    xdg = {
      configHome = lib.mkOption {
        type = lib.types.str;
        default = "/home/test/.config";
      };
      configFile = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
    };
    launchd.agents = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
    systemd.user.services = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
  };

  darwinStubOptions = {
    environment = {
      systemPackages = lib.mkOption {
        type = lib.types.listOf lib.types.package;
        default = [ ];
      };
      etc = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
    };
    launchd.user.agents = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
  };

  nixosStubOptions = {
    environment = {
      systemPackages = lib.mkOption {
        type = lib.types.listOf lib.types.package;
        default = [ ];
      };
      etc = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
    };
    networking = {
      hostName = lib.mkOption {
        type = lib.types.str;
        default = "test-host";
      };
      firewall.allowedTCPPorts = lib.mkOption {
        type = lib.types.listOf lib.types.port;
        default = [ ];
      };
    };
    users = {
      users = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      groups = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
    };
    systemd = {
      services = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      tmpfiles.rules = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
      };
    };
  };

  expectedPackage =
    (evalWith darwinModule darwinStubOptions [
      { services.agentelegraph.enable = true; }
    ]).config.services.agentelegraph.package;

  resolvedNixosModule = nixosModule;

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
      peers = {
        relay = {
          leafUrl = "tls://relay.tailnet.ts.net:7422";
          secretEnv = "RELAY_PEER_SECRET";
          trustedRelay = true;
          relayForNodes = [
            "laptop-2"
            "workstation-a"
          ];
        };
        laptop-2 = {
          leafUrl = "nats://[::1]:7422";
          secretFile = "/run/agentelegraph-secrets/laptop-2.secret";
          via = "relay";
        };
        workstation-a = {
          leafUrl = "nats://workstation.example.internal:7422";
          secretEnv = "WORKSTATION_SECRET";
        };
      };
    };
    multiplexer = {
      syncTitle = false;
      fallback = "osc2";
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
        camelBot = {
          secretEnv = "CAMEL_BOT_SECRET";
          roles = [ "worker" ];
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
          leafUrl = "nats://10.99.0.11:7422";
          secretFile = "/run/agentelegraph-secrets/laptop-1.secret";
        };
        laptop-2 = {
          leafUrl = "nats://10.99.0.12:7422";
          secretFile = "/run/agentelegraph-secrets/laptop-2.secret";
        };
      };
    };
  };
in
{
  inherit
    yamlFormat
    userOverrideFile
    assertionOption
    indexOf
    nixosUtils
    evalWithPkgs
    evalWith
    darwinPkgsStub
    linuxPkgsStub
    homeManagerStubOptions
    darwinStubOptions
    nixosStubOptions
    expectedPackage
    resolvedNixosModule
    fullStructuredServiceConfig
    relayServiceConfig
    ;
}
