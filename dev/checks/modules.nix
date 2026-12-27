{
  pkgs,
  homeManagerModule,
  darwinModule,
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

  evalWith =
    module: stubOption: extraModules:
    lib.evalModules {
      modules = [
        {
          config._module.args.pkgs = pkgs;
          options = stubOption // {
            assertions = assertionOption;
          };
        }
        module
      ]
      ++ extraModules;
    };

  evalModuleCheck =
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

      pluginEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            port = 7337;
            logLevel = "debug";
            configFile = userOverrideFile;
            plugins.multiplexer = {
              syncTitle = false;
              order = [
                "demo"
                "cmux"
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

      missingCommandEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            plugins.multiplexer.plugins.broken = { };
          };
        }
      ];

      blankCommandEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            plugins.multiplexer.plugins.blank.command = "   ";
          };
        }
      ];

      conflictingCommandEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            plugins.multiplexer.plugins.conflict = {
              package = dummyPlugin;
              command = "/usr/bin/other-mux";
            };
          };
        }
      ];

      invalidSqliteEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            plugins.storage.backends.sqlite = {
              kind = "sqlite";
              package = dummyPlugin;
            };
          };
        }
      ];

      bothIdentitySecretsEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            sessions.identities.conflict = {
              secretEnv = "CONFLICT_SECRET";
              secretFile = "/run/secrets/conflict";
            };
          };
        }
      ];

      missingIdentitySecretEval = evalWith module stubOption [
        {
          services.agentelegraph = {
            enable = true;
            sessions.identities.missing = {
              description = "Missing secret source";
            };
          };
        }
      ];

      basePackages = getPackages baseEval.config;
      baseArgs = getProgramArguments baseEval.config;
      expectedPackage = baseEval.config.services.agentelegraph.package;

      pluginPackages = getPackages pluginEval.config;
      pluginArgs = getProgramArguments pluginEval.config;
      systemConfigIdx = indexOf "--system-config" pluginArgs;
      configIdx = indexOf "--config" pluginArgs;
      systemConfigArg = builtins.elemAt pluginArgs (systemConfigIdx + 1);
      configArg = builtins.elemAt pluginArgs (configIdx + 1);
      resolvedDemoCommand =
        pluginEval.config.services.agentelegraph.plugins.multiplexer.plugins.demo.command;

      serialized = builtins.toJSON baseEval.config.launchd;
    in
    assert lib.assertMsg (builtins.elem expectedPackage basePackages)
      "${name} must include services.agentelegraph.package in its packages list";
    assert lib.assertMsg (
      baseEval.config.assertions == [ ]
    ) "${name} base evaluation must not emit assertions when no plugins or identities are configured";
    assert lib.assertMsg (
      indexOf "--system-config" baseArgs == null
    ) "${name} must omit --system-config when structured config sections are empty";
    assert lib.assertMsg (
      resolvedDemoCommand == lib.getExe dummyPlugin
    ) "${name} must auto-resolve external plugin command via lib.getExe when package is set";
    assert lib.assertMsg (
      builtins.elem expectedPackage pluginPackages && builtins.elem dummyPlugin pluginPackages
    ) "${name} must include both services.agentelegraph.package and declared plugin packages";
    assert lib.assertMsg (builtins.all (a: a.assertion) pluginEval.config.assertions)
      "${name} valid plugin, identity, messages, policy, and display config must satisfy all assertions";
    assert lib.assertMsg (
      systemConfigIdx != null && configIdx != null && systemConfigIdx < configIdx
    ) "${name} must thread --system-config before --config in ProgramArguments";
    assert lib.assertMsg (builtins.hasContext systemConfigArg)
      "${name} --system-config argument must preserve Nix string context";
    assert lib.assertMsg (builtins.hasContext configArg)
      "${name} --config argument must preserve Nix string context for store paths";
    assert lib.assertMsg (builtins.all (a: a.assertion)
      explicitCommandEval.config.assertions
    ) "${name} explicit command without package must satisfy all assertions";
    assert lib.assertMsg (
      getPackages explicitCommandEval.config == [ expectedPackage ]
    ) "${name} explicit command without package must not add extra packages";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      missingCommandEval.config.assertions
    ) "${name} must fail assertion when an external plugin sets neither package nor command";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      blankCommandEval.config.assertions
    ) "${name} must fail assertion when an external plugin sets a blank command";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      conflictingCommandEval.config.assertions
    ) "${name} must fail assertion when an external plugin sets conflicting package and command";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      invalidSqliteEval.config.assertions
    ) "${name} must fail assertion when a non-external backend sets external plugin fields";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      bothIdentitySecretsEval.config.assertions
    ) "${name} must fail assertion when a static identity sets both secretEnv and secretFile";
    assert lib.assertMsg (builtins.any (a: !a.assertion)
      missingIdentitySecretEval.config.assertions
    ) "${name} must fail assertion when a static identity sets neither secretEnv nor secretFile";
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
      ! grep --quiet "syncTitle" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "timeoutMs" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "restartPolicy" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "secretEnv" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "secretFile" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "wakeCommand" ${lib.escapeShellArg systemConfigArg}
      ! grep --quiet "_isExternalPlugin" ${lib.escapeShellArg systemConfigArg}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe expectedPackage} config check \
        --system-config ${lib.escapeShellArg systemConfigArg}

      HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
        ${lib.getExe expectedPackage} config check \
        --system-config ${lib.escapeShellArg systemConfigArg} \
        --config ${lib.escapeShellArg configArg}

      merged_yaml="$(
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${lib.getExe expectedPackage} config show \
          --system-config ${lib.escapeShellArg systemConfigArg} \
          --config ${lib.escapeShellArg configArg}
      )"
      printf '%s\n' "$merged_yaml" | grep --quiet "timeout_ms: 4000"
      printf '%s\n' "$merged_yaml" | grep --quiet ${lib.escapeShellArg (lib.getExe dummyPlugin)}
    '';
in
{
  home-manager-module-eval = evalModuleCheck "home-manager-module" homeManagerModule {
    home.packages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
    };
    launchd.agents = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
    };
  } (cfg: cfg.home.packages) (cfg: cfg.launchd.agents.agentelegraph.config.ProgramArguments);

  darwin-module-eval =
    evalModuleCheck "darwin-module" darwinModule
      {
        environment.systemPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [ ];
        };
        launchd.user.agents = lib.mkOption {
          type = lib.types.attrsOf lib.types.anything;
          default = { };
        };
      }
      (cfg: cfg.environment.systemPackages)
      (cfg: cfg.launchd.user.agents.agentelegraph.serviceConfig.ProgramArguments);
}
