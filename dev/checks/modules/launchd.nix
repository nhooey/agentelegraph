{
  pkgs,
  harness,
  invalidChecks,
}:
let
  inherit (pkgs) lib;
  inherit (harness)
    dummyPlugin
    indexOf
    evalWith
    fullStructuredServiceConfig
    relayServiceConfig
    ;
  inherit (invalidChecks)
    assertInvalidCases
    assertInlineSecretsRejected
    ;
in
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
  ! grep --quiet "includeInQueries" ${lib.escapeShellArg goStorageSystemConfigArg}
  ! grep --quiet "sweepInterval" ${lib.escapeShellArg goStorageSystemConfigArg}
  ! grep --quiet "compactAfterArchive" ${lib.escapeShellArg goStorageSystemConfigArg}
  ! grep --quiet "compactMinReclaimRatio" ${lib.escapeShellArg goStorageSystemConfigArg}
  HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
    ${lib.getExe resolvedPackage} config check \
    --system-config ${lib.escapeShellArg goStorageSystemConfigArg}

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
''
