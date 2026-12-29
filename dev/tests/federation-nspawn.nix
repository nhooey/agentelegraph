{
  pkgs,
  nixosModule,
  agentelegraph,
  transport ? "http",
}:
let
  federationNodes = import ../../nix/nspawn/federation-nodes.nix {
    inherit nixosModule transport;
    package = agentelegraph;
  };

  baseTest = pkgs.testers.runNixOSTest {
    name =
      if transport == "http" then
        "agentelegraph-federation-nspawn"
      else
        "agentelegraph-federation-nspawn-${transport}";

    # Bound stalled fault-injection runs well below the 1-hour NixOS test default.
    globalTimeout = 600;

    containers = {
      inherit (federationNodes) relay laptop1 laptop2;
    };

    testScript = ''
      FEDERATION_TRANSPORT = ${builtins.toJSON transport}
    ''
    + builtins.readFile ../../tests/nspawn/federation_chaos.py;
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
