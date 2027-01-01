{
  pkgs,
  darwinModule,
  nixosModule ? null,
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
      import ../../../nix/modules/nixos.nix (_system: expectedPackage);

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
in
{
  inherit
    yamlFormat
    dummyPlugin
    userOverrideFile
    assertionOption
    indexOf
    nixosUtils
    evalWith
    homeManagerStubOptions
    darwinStubOptions
    nixosStubOptions
    expectedPackage
    resolvedNixosModule
    fullStructuredServiceConfig
    relayServiceConfig
    ;
}
