{
  pkgs,
  nixosModule,
  agentelegraph,
}:
let
  federationNodes = import ../../nix/nspawn/federation-nodes.nix {
    inherit nixosModule;
    package = agentelegraph;
  };

  baseTest = pkgs.testers.runNixOSTest {
    name = "agentelegraph-federation-nspawn";

    # Bound stalled fault-injection runs well below the 1-hour NixOS test default.
    globalTimeout = 600;

    containers = {
      inherit (federationNodes) relay laptop1 laptop2;
    };

    testScript = builtins.readFile ../../tests/nspawn/federation_chaos.py;
  };
in
baseTest.overrideTestDerivation (
  _final: prev: {
    nativeBuildInputs = (prev.nativeBuildInputs or [ ]) ++ [
      pkgs.iproute2
      pkgs.nftables
    ];
  }
)
