{
  pkgs,
  homeManagerModule,
  darwinModule,
  nixosModule,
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
    inherit pkgs harness;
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
  home-manager-module-eval = evalLaunchdModuleCheck {
    name = "home-manager-module";
    module = homeManagerModule;
    stubOption = harness.homeManagerStubOptions;
    isHomeManager = true;
    getPackages = cfg: cfg.home.packages;
    getProgramArguments = cfg: cfg.launchd.agents.agentelegraph.config.ProgramArguments;
    getSystemConfigSource = cfg: (cfg.xdg.configFile."agentelegraph/system.yaml" or { }).source or null;
  };

  darwin-module-eval = evalLaunchdModuleCheck {
    name = "darwin-module";
    module = darwinModule;
    stubOption = harness.darwinStubOptions;
    isHomeManager = false;
    getPackages = cfg: cfg.environment.systemPackages;
    getProgramArguments = cfg: cfg.launchd.user.agents.agentelegraph.serviceConfig.ProgramArguments;
    getSystemConfigSource =
      cfg: (cfg.environment.etc."agentelegraph/config.yaml" or { }).source or null;
  };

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
