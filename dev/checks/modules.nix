{
  pkgs,
  homeManagerModule,
  darwinModule,
  nixosModule ? null,
}:
let
  harness = import ./modules/harness.nix {
    inherit
      pkgs
      darwinModule
      nixosModule
      ;
  };

  invalidChecks = import ./modules/invalid-cases.nix {
    inherit (pkgs) lib;
    inherit harness;
  };

  evalLaunchdModuleCheck = import ./modules/launchd.nix {
    inherit
      pkgs
      harness
      invalidChecks
      ;
  };
in
{
  home-manager-module-eval =
    evalLaunchdModuleCheck "home-manager-module" homeManagerModule harness.homeManagerStubOptions
      (cfg: cfg.home.packages)
      (cfg: cfg.launchd.agents.agentelegraph.config.ProgramArguments);

  darwin-module-eval = evalLaunchdModuleCheck "darwin-module" darwinModule harness.darwinStubOptions (
    cfg: cfg.environment.systemPackages
  ) (cfg: cfg.launchd.user.agents.agentelegraph.serviceConfig.ProgramArguments);

  nixos-module-eval = import ./modules/nixos.nix {
    inherit
      pkgs
      harness
      invalidChecks
      ;
  };

  nspawn-nodes-eval = import ./modules/nspawn.nix {
    inherit
      pkgs
      harness
      ;
  };
}
