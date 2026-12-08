{
  pkgs,
  homeManagerModule,
  darwinModule,
}:
let
  evalModuleCheck =
    name: module: stubOption: getPackages:
    let
      evaluated = pkgs.lib.evalModules {
        modules = [
          {
            config._module.args.pkgs = pkgs;
            options = stubOption;
          }
          module
          {
            services.agentelegraph = {
              enable = true;
              port = 7337;
              logLevel = "debug";
            };
          }
        ];
      };
      serialized = builtins.toJSON evaluated.config.launchd;
      packages = getPackages evaluated.config;
      expectedPackage = evaluated.config.services.agentelegraph.package;
    in
    assert pkgs.lib.assertMsg (builtins.elem expectedPackage packages)
      "${name} must include services.agentelegraph.package in its packages list";
    pkgs.runCommand "check-${name}" { } ''
      printf '%s\n' ${pkgs.lib.escapeShellArg serialized} > "$out"
      grep --quiet "io.github.nhooey.agentelegraph" "$out"
      grep --quiet -- "--port" "$out"
    '';
in
{
  home-manager-module-eval = evalModuleCheck "home-manager-module" homeManagerModule {
    home.packages = pkgs.lib.mkOption {
      type = pkgs.lib.types.listOf pkgs.lib.types.package;
      default = [ ];
    };
    launchd.agents = pkgs.lib.mkOption {
      type = pkgs.lib.types.attrsOf pkgs.lib.types.anything;
      default = { };
    };
  } (cfg: cfg.home.packages);

  darwin-module-eval = evalModuleCheck "darwin-module" darwinModule {
    environment.systemPackages = pkgs.lib.mkOption {
      type = pkgs.lib.types.listOf pkgs.lib.types.package;
      default = [ ];
    };
    launchd.user.agents = pkgs.lib.mkOption {
      type = pkgs.lib.types.attrsOf pkgs.lib.types.anything;
      default = { };
    };
  } (cfg: cfg.environment.systemPackages);
}
