{
  pkgs,
  harness,
  invalidChecks,
}:
let
  inherit (pkgs) lib;
  inherit (harness)
    indexOf
    evalWithPkgs
    darwinPkgsStub
    linuxPkgsStub
    fullStructuredServiceConfig
    relayServiceConfig
    ;
  inherit (invalidChecks)
    assertInvalidCases
    assertInlineSecretsRejected
    mkInvalidConfigCheckScript
    ;

  redundantCliFlags = [
    "--host"
    "--port"
    "--mcp-path"
    "--ttl-seconds"
    "--log-level"
  ];
in
{
  name,
  module,
  stubOption,
  isHomeManager,
  getPackages,
  getProgramArguments,
  getSystemConfigSource,
}:
let
  evalDarwin = evalWithPkgs darwinPkgsStub module stubOption;
  evalLinux = evalWithPkgs linuxPkgsStub module stubOption;

  minimalEval = evalDarwin [
    {
      services.agentelegraph.enable = true;
    }
  ];

  baseServiceConfig = {
    enable = true;
    host = "127.0.0.1";
    port = 7337;
    mcpPath = "/mcp";
    ttlSeconds = 1800;
    logLevel = "debug";
    configFile = "/run/agentelegraph/user.yaml";
  };

  baseEval = evalDarwin [
    {
      services.agentelegraph = baseServiceConfig;
    }
  ];

  fullEval = evalDarwin [
    {
      services.agentelegraph = fullStructuredServiceConfig;
    }
  ];

  relayEval = evalDarwin [
    {
      services.agentelegraph = relayServiceConfig;
    }
  ];

  goStorageEval = evalDarwin [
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

  minimalPackages = getPackages minimalEval.config;
  minimalArgs = getProgramArguments minimalEval.config;
  minimalSystemConfigSource = getSystemConfigSource minimalEval.config;

  basePackages = getPackages baseEval.config;
  baseArgs = getProgramArguments baseEval.config;
  baseSystemConfigIdx = indexOf "--system-config" baseArgs;
  baseSystemConfigArg = builtins.elemAt baseArgs (baseSystemConfigIdx + 1);
  baseConfigIdx = indexOf "--config" baseArgs;
  baseConfigArg = builtins.elemAt baseArgs (baseConfigIdx + 1);
  baseSystemConfigSource = getSystemConfigSource baseEval.config;
  resolvedPackage = baseEval.config.services.agentelegraph.package;

  fullPackages = getPackages fullEval.config;
  fullArgs = getProgramArguments fullEval.config;
  systemConfigIdx = indexOf "--system-config" fullArgs;
  configIdx = indexOf "--config" fullArgs;
  systemConfigArg = builtins.elemAt fullArgs (systemConfigIdx + 1);
  configArg = builtins.elemAt fullArgs (configIdx + 1);
  fullSystemConfigSource = getSystemConfigSource fullEval.config;

  relayArgs = getProgramArguments relayEval.config;
  relaySystemConfigIdx = indexOf "--system-config" relayArgs;
  relaySystemConfigArg = builtins.elemAt relayArgs (relaySystemConfigIdx + 1);

  goStorageArgs = getProgramArguments goStorageEval.config;
  goStorageSystemConfigIdx = indexOf "--system-config" goStorageArgs;
  goStorageSystemConfigArg = builtins.elemAt goStorageArgs (goStorageSystemConfigIdx + 1);

  homeManagerAssertions =
    if !isHomeManager then
      true
    else
      let
        customXdgEval = evalDarwin [
          {
            xdg.configHome = "/custom/xdg";
            services.agentelegraph = baseServiceConfig;
          }
        ];
        linuxMinimalEval = evalLinux [
          {
            services.agentelegraph.enable = true;
          }
        ];
        linuxFullEval = evalLinux [
          {
            services.agentelegraph = fullStructuredServiceConfig;
          }
        ];
        linuxMinimalUnit = linuxMinimalEval.config.systemd.user.services.agentelegraph;
        linuxFullUnit = linuxFullEval.config.systemd.user.services.agentelegraph;
      in
      assert lib.assertMsg
        (
          minimalEval.config.xdg.configFile == { }
          && minimalEval.config.home.sessionVariables == { }
          && minimalEval.config.systemd.user.services == { }
        )
        "${name} minimal Darwin eval must omit xdg.configFile, AGENTELEGRAPH_SYSTEM_CONFIG, and systemd.user.services";
      assert lib.assertMsg (
        !(builtins.hasAttr "agentelegraph/config.yaml" baseEval.config.xdg.configFile)
        && !(builtins.hasAttr "agentelegraph/config.yaml" fullEval.config.xdg.configFile)
      ) "${name} must never clobber user xdg.configFile.\"agentelegraph/config.yaml\"";
      assert lib.assertMsg
        (
          baseEval.config.home.sessionVariables.AGENTELEGRAPH_SYSTEM_CONFIG
          == "/home/test/.config/agentelegraph/system.yaml"
          &&
            customXdgEval.config.home.sessionVariables.AGENTELEGRAPH_SYSTEM_CONFIG
            == "/custom/xdg/agentelegraph/system.yaml"
        )
        "${name} must export AGENTELEGRAPH_SYSTEM_CONFIG pointing at xdg.configHome/agentelegraph/system.yaml";
      assert lib.assertMsg (
        linuxMinimalEval.config.launchd.agents == { } && linuxFullEval.config.launchd.agents == { }
      ) "${name} Linux eval must omit launchd.agents";
      assert lib.assertMsg
        (
          !(lib.hasInfix "--system-config" linuxMinimalUnit.Service.ExecStart)
          && builtins.hasContext linuxMinimalUnit.Service.ExecStart
        )
        "${name} Linux minimal systemd.user.services ExecStart must omit --system-config and keep Nix context";
      assert lib.assertMsg
        (
          linuxFullUnit.Unit.Description == "agentelegraph Streamable HTTP MCP broker"
          && linuxFullUnit.Service.Type == "simple"
          && linuxFullUnit.Service.Restart == "on-failure"
          && linuxFullUnit.Install.WantedBy == [ "default.target" ]
          && lib.hasInfix "--system-config" linuxFullUnit.Service.ExecStart
          && lib.hasInfix "--config" linuxFullUnit.Service.ExecStart
          && builtins.hasContext linuxFullUnit.Service.ExecStart
          && builtins.all (flag: !(lib.hasInfix flag linuxFullUnit.Service.ExecStart)) redundantCliFlags
        )
        "${name} Linux full systemd.user.services must wire ExecStart cleanly without redundant CLI flags";
      true;

  serialized = builtins.toJSON baseEval.config.launchd;
in
assert lib.assertMsg (builtins.elem resolvedPackage minimalPackages)
  "${name} must include services.agentelegraph.package in its packages list";
assert lib.assertMsg (
  minimalEval.config.assertions == [ ]
) "${name} minimal evaluation must not emit assertions when optional sections are unconfigured";
assert lib.assertMsg (
  indexOf "--system-config" minimalArgs == null && minimalSystemConfigSource == null
) "${name} must omit --system-config and shared system config when nothing is configured";
assert lib.assertMsg (
  builtins.elem resolvedPackage basePackages && baseEval.config.assertions == [ ]
) "${name} base top-level options must pass assertions and install package";
assert lib.assertMsg
  (
    baseSystemConfigIdx != null
    && builtins.hasContext baseSystemConfigArg
    && baseSystemConfigSource != null
    && "${baseSystemConfigSource}" == baseSystemConfigArg
    && builtins.hasContext "${baseSystemConfigSource}"
  )
  "${name} base config must serialize top-level options into shared system config with Nix string context";
assert lib.assertMsg (
  baseConfigIdx != null && baseConfigArg == "/run/agentelegraph/user.yaml"
) "${name} configFile must accept runtime string paths";
assert lib.assertMsg (
  builtins.all (flag: indexOf flag baseArgs == null) redundantCliFlags
  && builtins.all (flag: indexOf flag fullArgs == null) redundantCliFlags
) "${name} must omit redundant --host/--port/--mcp-path/--ttl-seconds/--log-level CLI flags";
assert lib.assertMsg (
  fullPackages == [ resolvedPackage ]
) "${name} must include services.agentelegraph.package in its packages list";
assert lib.assertMsg (builtins.all (a: a.assertion) fullEval.config.assertions)
  "${name} valid full config (including server, node, and peer federation) must satisfy all assertions";
assert lib.assertMsg (builtins.all (
  a: a.assertion
) relayEval.config.assertions) "${name} valid relay federation config must satisfy all assertions";
assert lib.assertMsg (
  systemConfigIdx != null
  && configIdx != null
  && systemConfigIdx < configIdx
  && fullSystemConfigSource != null
  && "${fullSystemConfigSource}" == systemConfigArg
) "${name} must thread --system-config before --config and match shared system config source";
assert lib.assertMsg (builtins.hasContext systemConfigArg)
  "${name} --system-config argument must preserve Nix string context";
assert lib.assertMsg (builtins.hasContext configArg)
  "${name} --config argument must preserve Nix string context for store paths";
assert lib.assertMsg (builtins.hasContext relaySystemConfigArg)
  "${name} relay --system-config argument must preserve Nix string context";
assert lib.assertMsg (builtins.all (a: a.assertion)
  goStorageEval.config.assertions
) "${name} valid storage and storage.archive config must satisfy all assertions";
assert lib.assertMsg (
  goStorageSystemConfigIdx != null && builtins.hasContext goStorageSystemConfigArg
) "${name} storage --system-config argument must preserve Nix string context";
assert homeManagerAssertions;
assert assertInlineSecretsRejected name module stubOption;
assert assertInvalidCases name module stubOption;
pkgs.runCommand "check-${name}" { } ''
  printf '%s\n' ${lib.escapeShellArg serialized} > "$out"
  grep --quiet "io.github.nhooey.agentelegraph" "$out"
  grep --quiet -- "--system-config" "$out"
  ! grep --quiet -- "--port" "$out"
  ! grep --quiet -- "--log-level" "$out"

  grep --quiet "host: 127.0.0.1" ${lib.escapeShellArg baseSystemConfigArg}
  grep --quiet "port: 7337" ${lib.escapeShellArg baseSystemConfigArg}
  grep --quiet "mcp_path: /mcp" ${lib.escapeShellArg baseSystemConfigArg}
  grep --quiet "ttl_seconds: 1800" ${lib.escapeShellArg baseSystemConfigArg}
  grep --quiet "level: debug" ${lib.escapeShellArg baseSystemConfigArg}

  grep --quiet "port: 7337" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "level: debug" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "sync_title: false" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "fallback: osc2" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "leaf_url: tls://relay.tailnet.ts.net:7422" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "secret_env: HANK_SECRET" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "secret_file: /run/secrets/agnes" ${lib.escapeShellArg systemConfigArg}
  grep --quiet "camelBot:" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "camel_bot:" ${lib.escapeShellArg systemConfigArg}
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
  ! grep --quiet "^plugins:" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "syncTitle" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "leafUrl" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "secretEnv" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "secretFile" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "wakeCommand" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "allowedHosts" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "defaultRelay" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "trustedRelay" ${lib.escapeShellArg systemConfigArg}
  ! grep --quiet "relayForNodes" ${lib.escapeShellArg systemConfigArg}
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

  grep --quiet "mode: relay" ${lib.escapeShellArg relaySystemConfigArg}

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
  printf '%s\n' "$merged_yaml" | grep --quiet "level: warn"
  printf '%s\n' "$merged_yaml" | grep --quiet "fallback: none"
  printf '%s\n' "$merged_yaml" | grep --quiet "rule_max_width: 100"
  printf '%s\n' "$merged_yaml" | grep --quiet "id: laptop-1"
  printf '%s\n' "$merged_yaml" | grep --quiet "default_relay: relay"

  mkdir -p "$TMPDIR/xdg-env/agentelegraph"
  cp ${lib.escapeShellArg configArg} "$TMPDIR/xdg-env/agentelegraph/config.yaml"
  env_merged_yaml="$(
    HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg-env" \
      AGENTELEGRAPH_SYSTEM_CONFIG=${lib.escapeShellArg systemConfigArg} \
      ${lib.getExe resolvedPackage} config show
  )"
  printf '%s\n' "$env_merged_yaml" | grep --quiet "level: warn"
  printf '%s\n' "$env_merged_yaml" | grep --quiet "id: laptop-1"
  printf '%s\n' "$env_merged_yaml" | grep --quiet "default_relay: relay"

  ${mkInvalidConfigCheckScript name module stubOption}
''
