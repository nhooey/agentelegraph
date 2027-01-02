{
  pkgs,
  harness,
}:
let
  inherit (pkgs) lib;
  inherit (harness)
    assertionOption
    nixosUtils
    nixosStubOptions
    expectedPackage
    resolvedNixosModule
    ;

  guestSystem =
    if pkgs.stdenv.hostPlatform.isLinux then pkgs.stdenv.hostPlatform.system else "aarch64-linux";

  # Pure NixOS system evaluation matching `pkgs.testers.runNixOSTest`'s `containers.<name>` base modules.
  nspawnNodesForGuest = import ../../../nix/nspawn/federation-nodes.nix {
    nixosModule = resolvedNixosModule;
  };

  evalNspawnContainer =
    nodeModule:
    import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit lib;
      system = guestSystem;
      baseModules = (import (pkgs.path + "/nixos/modules/module-list.nix")) ++ [
        (pkgs.path + "/nixos/lib/testing/nixos-test-base.nix")
        (pkgs.path + "/nixos/modules/virtualisation/nspawn-container")
        {
          networking.primaryIPAddress = "192.168.1.10";
          networking.primaryIPv6Address = "2001:db8:1::10";
        }
      ];
      modules = [
        nodeModule
        {
          system.stateVersion = lib.trivial.release;
        }
      ];
    };

  relayNixos = evalNspawnContainer nspawnNodesForGuest.relay;
  laptop1Nixos = evalNspawnContainer nspawnNodesForGuest.laptop1;
  laptop2Nixos = evalNspawnContainer nspawnNodesForGuest.laptop2;

  assertCommonNodeInvariants =
    nodeName: evalResult: expectedMode:
    let
      svc = evalResult.config.services.agentelegraph;
      unit = evalResult.config.systemd.services.agentelegraph;
      peerSecretFiles = lib.mapAttrsToList (_: peer: toString peer.secretFile) svc.federation.peers;
      identitySecretFiles = lib.mapAttrsToList (_: id: toString id.secretFile) svc.sessions.identities;
      allSecretFiles = peerSecretFiles ++ identitySecretFiles;
    in
    assert lib.assertMsg (builtins.all (a: a.assertion)
      evalResult.config.assertions
    ) "nspawn container `${nodeName}` must satisfy all NixOS module assertions";
    assert lib.assertMsg svc.enable "nspawn container `${nodeName}` must enable services.agentelegraph";
    assert lib.assertMsg (
      svc.node.id == nodeName
    ) "nspawn container `${nodeName}` must set node.id = \"${nodeName}\"";
    assert lib.assertMsg (
      svc.federation.mode == expectedMode
    ) "nspawn container `${nodeName}` must set federation.mode = \"${expectedMode}\"";
    assert lib.assertMsg (builtins.elem 7337 evalResult.config.networking.firewall.allowedTCPPorts)
      "nspawn container `${nodeName}` must open TCP port 7337";
    assert lib.assertMsg (
      builtins.elem nodeName svc.server.allowedHosts
      && builtins.elem "192.168.1.10" svc.server.allowedHosts
      && builtins.elem "2001:db8:1::10" svc.server.allowedHosts
    ) "nspawn container `${nodeName}` must allow its hostname and test IPs in server.allowedHosts";
    assert lib.assertMsg (unit.wantedBy == [ ])
      "nspawn container `${nodeName}` must defer starting agentelegraph until runtime secrets are provisioned";
    assert lib.assertMsg
      (
        unit.serviceConfig.StateDirectory == "agentelegraph"
        && unit.serviceConfig.User == "agentelegraph"
        && unit.serviceConfig.Restart == "on-failure"
        && lib.hasInfix "--system-config" unit.serviceConfig.ExecStart
        && !(lib.hasInfix "--host" unit.serviceConfig.ExecStart)
        && !(lib.hasInfix "--port" unit.serviceConfig.ExecStart)
        && !(lib.hasInfix "--log-level" unit.serviceConfig.ExecStart)
        && builtins.hasContext unit.serviceConfig.ExecStart
        && builtins.hasContext "${evalResult.config.environment.etc."agentelegraph/config.yaml".source}"
      )
      "nspawn container `${nodeName}` must wire hardened systemd unit, /etc/agentelegraph/config.yaml, and ExecStart without redundant CLI flags";
    assert lib.assertMsg
      (
        allSecretFiles != [ ]
        && builtins.all (
          path: lib.hasPrefix "/run/agentelegraph-secrets/" path && !(lib.hasPrefix builtins.storeDir path)
        ) allSecretFiles
      )
      "nspawn container `${nodeName}` must read all secrets from /run/agentelegraph-secrets/ outside the Nix store";
    true;

  # Render host-native YAML for each node so `agentelegraph config check` runs natively on both Darwin and Linux.
  commonForHost = import ../../../nix/modules/common-options.nix {
    inherit lib pkgs;
    defaultPackage = expectedPackage;
  };
  hostNodes = import ../../../nix/nspawn/federation-nodes.nix {
    nixosModule = resolvedNixosModule;
    package = expectedPackage;
  };
  mkHostNodeSystemConfig =
    nodeModule:
    let
      evaluated = lib.evalModules {
        modules = [
          {
            config._module.args = {
              inherit pkgs;
              utils = nixosUtils;
            };
            options = nixosStubOptions // {
              assertions = assertionOption;
            };
          }
          nodeModule
        ];
      };
    in
    commonForHost.mkSystemConfigFile evaluated.config.services.agentelegraph;

  relayYaml = mkHostNodeSystemConfig hostNodes.relay;
  laptop1Yaml = mkHostNodeSystemConfig hostNodes.laptop1;
  laptop2Yaml = mkHostNodeSystemConfig hostNodes.laptop2;
in
assert assertCommonNodeInvariants "relay" relayNixos "relay";
assert assertCommonNodeInvariants "laptop1" laptop1Nixos "peer";
assert assertCommonNodeInvariants "laptop2" laptop2Nixos "peer";
assert lib.assertMsg (
  builtins.elem 7422 relayNixos.config.networking.firewall.allowedTCPPorts
  && builtins.elem 7422 laptop1Nixos.config.networking.firewall.allowedTCPPorts
  && builtins.elem 7422 laptop2Nixos.config.networking.firewall.allowedTCPPorts
  && !relayNixos.config.services.agentelegraph.tailscale.enabled
  && !laptop1Nixos.config.services.agentelegraph.tailscale.enabled
  && !laptop2Nixos.config.services.agentelegraph.tailscale.enabled
  && !(builtins.elem "AF_NETLINK" relayNixos.config.systemd.services.agentelegraph.serviceConfig.RestrictAddressFamilies)
) "nspawn containers must open TCP port 7422 and keep tailscale disabled without AF_NETLINK";
assert lib.assertMsg (
  builtins.attrNames relayNixos.config.services.agentelegraph.federation.peers == [
    "laptop1"
    "laptop2"
  ]
) "relay container must declare laptop1 and laptop2 peers";
assert lib.assertMsg (
  laptop1Nixos.config.services.agentelegraph.federation.defaultRelay == "relay"
  && laptop1Nixos.config.services.agentelegraph.federation.peers.relay.trustedRelay
  && laptop1Nixos.config.services.agentelegraph.federation.peers.relay.relayForNodes == [ "laptop2" ]
  && laptop1Nixos.config.services.agentelegraph.federation.peers.laptop2.via == "relay"
) "laptop1 container must route laptop2 via trusted relay";
assert lib.assertMsg (
  laptop2Nixos.config.services.agentelegraph.federation.defaultRelay == "relay"
  && laptop2Nixos.config.services.agentelegraph.federation.peers.relay.trustedRelay
  && laptop2Nixos.config.services.agentelegraph.federation.peers.relay.relayForNodes == [ "laptop1" ]
  && laptop2Nixos.config.services.agentelegraph.federation.peers.laptop1.via == "relay"
  && laptop2Nixos.config.services.agentelegraph.policy.enforce
  && builtins.length laptop2Nixos.config.services.agentelegraph.policy.grants == 2
  && builtins.hasAttr "agnes" laptop2Nixos.config.services.agentelegraph.sessions.identities
  && laptop2Nixos.config.services.agentelegraph.sessions.identities.agnes.wakeCommand != [ ]
) "laptop2 container must configure relay routing, enforced policy grants, and agnes wake identity";
pkgs.runCommand "check-nspawn-nodes-eval" { } ''
  grep --quiet -E "host: ['\"]?::['\"]?" ${lib.escapeShellArg "${relayYaml}"}
  grep --quiet "port: 7337" ${lib.escapeShellArg "${relayYaml}"}
  grep --quiet "level: debug" ${lib.escapeShellArg "${relayYaml}"}
  grep --quiet "mode: relay" ${lib.escapeShellArg "${relayYaml}"}
  grep --quiet "default_relay: relay" ${lib.escapeShellArg "${laptop1Yaml}"}
  grep --quiet "default_relay: relay" ${lib.escapeShellArg "${laptop2Yaml}"}
  grep --quiet "enforce: true" ${lib.escapeShellArg "${laptop2Yaml}"}
  grep --quiet "wake_command:" ${lib.escapeShellArg "${laptop2Yaml}"}
  grep --quiet "/var/lib/agentelegraph/agnes-woke" ${lib.escapeShellArg "${laptop2Yaml}"}
  grep --quiet "leaf_port: 7422" ${lib.escapeShellArg "${relayYaml}"}
  grep --quiet "leaf_url: nats://relay:7422" ${lib.escapeShellArg "${laptop1Yaml}"}
  grep --quiet "leaf_url: nats://relay:7422" ${lib.escapeShellArg "${laptop2Yaml}"}
  ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${relayYaml}"}
  ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${laptop1Yaml}"}
  ! grep --quiet "secret_file: /nix/store" ${lib.escapeShellArg "${laptop2Yaml}"}

  printf 'relay\nlaptop1\nlaptop2\n' > "$out"
''
