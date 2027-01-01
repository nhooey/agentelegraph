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

  mkChaosLib =
    ps:
    ps.toPythonModule (
      pkgs.runCommand "agentelegraph-federation-chaos-lib" { } ''
        mkdir -p "$out/${ps.python.sitePackages}/federation_chaos_lib"
        cp ${../../tests/nspawn/federation_chaos_lib}/*.py "$out/${ps.python.sitePackages}/federation_chaos_lib/"
        touch "$out/${ps.python.sitePackages}/federation_chaos_lib/py.typed"
      ''
    );

  baseTest = pkgs.testers.runNixOSTest {
    name = "agentelegraph-federation-nspawn";

    # Bound stalled fault-injection runs well below the 1-hour NixOS test default.
    globalTimeout = 600;

    extraPythonPackages = ps: [ (mkChaosLib ps) ];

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
