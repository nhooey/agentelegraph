{
  description = "Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging across interactive AI coding agent sessions";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    systems.url = "github:nix-systems/default";

    crane.url = "github:ipetkov/crane";

    # The builder library, not a skill: it provides the
    # `flakeModules.devshellSkills` module that wires the dev-shell skill set
    # in below. Skill sources live only in `skills-devshell/`'s lock, invoked
    # at runtime by the dev shell so this root flake carries zero skill
    # source inputs.
    agent-skills-nix = {
      url = "github:nhooey/agent-skills-nix";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        treefmt-nix.follows = "treefmt-nix";
      };
    };

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{
      crane,
      flake-parts,
      self,
      systems,
      ...
    }:
    let
      packageForSystem = system: self.packages.${system}.agentelegraph;
      homeManagerModule = import ./nix/home-manager-module.nix packageForSystem;
      darwinModule = import ./nix/darwin-module.nix packageForSystem;
    in
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = import systems;

      imports = [
        inputs.agent-skills-nix.flakeModules.devshellSkills
        inputs.treefmt-nix.flakeModule
      ];

      # numtide/devshell installs its launcher as $DEVSHELL_DIR/bin/<name>,
      # so the name must not shadow `agentelegraph`.
      agent-skills-nix.devshellSkills = {
        name = "agentelegraph-dev";
      };

      flake = {
        homeManagerModules = {
          agentelegraph = homeManagerModule;
          default = homeManagerModule;
        };

        darwinModules = {
          agentelegraph = darwinModule;
          default = darwinModule;
        };
      };

      perSystem =
        {
          pkgs,
          system,
          ...
        }:
        let
          craneLib = crane.mkLib pkgs;
          pkgsUnfree = import inputs.nixpkgs {
            inherit system;
            config.allowUnfree = true;
          };
          extraAssetFilter =
            path: type:
            (pkgs.lib.hasSuffix ".sql" path)
            || (pkgs.lib.hasSuffix "defaults.toml" path)
            || (pkgs.lib.hasSuffix "launchd-agent.plist.in" path)
            || (craneLib.filterCargoSources path type);
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = extraAssetFilter;
          };

          commonArgs = {
            inherit src;
            strictDeps = true;
          };

          cargoArtifacts = craneLib.buildDepsOnly commonArgs;

          agentelegraph = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              meta.mainProgram = "agentelegraph";
              postInstall = ''
                install -D -m u=rw,go=r config/defaults.toml "$out/share/agentelegraph/defaults.toml"
                install -D -m u=rw,go=r nix/launchd-agent.plist.in "$out/share/agentelegraph/launchd-agent.plist.in"
              '';
            }
          );

          integrationTestApp = pkgs.writeShellApplication {
            name = "agentelegraph-integration-test";
            runtimeInputs = [
              agentelegraph
              pkgs.git
              pkgsUnfree.claude-code
              pkgsUnfree.antigravity-cli
              pkgs.codex
              pkgs.opencode
            ];
            text = ''
              exec agentelegraph-live-test "$@"
            '';
          };

          evalModuleCheck =
            name: module: stubOption:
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
            in
            pkgs.runCommand "check-${name}" { } ''
              printf '%s\n' ${pkgs.lib.escapeShellArg serialized} > "$out"
              grep -q "io.github.nhooey.agentelegraph" "$out"
              grep -q -- "--port" "$out"
            '';
        in
        {
          treefmt = {
            projectRootFile = "flake.nix";
            programs = {
              nixfmt.enable = true;
              rustfmt.enable = true;
            };
          };

          packages = {
            inherit agentelegraph;
            default = agentelegraph;
          };

          apps.integration-test = {
            type = "app";
            program = pkgs.lib.getExe integrationTestApp;
            meta.description = "Run a live ring-relay MCP integration test across Nix-packaged claude, agy, codex, and opencode CLIs";
          };

          checks = {
            inherit agentelegraph;

            agentelegraph-clippy = craneLib.cargoClippy (
              commonArgs
              // {
                inherit cargoArtifacts;
                cargoClippyExtraArgs = "--all-targets -- --deny warnings";
              }
            );

            agentelegraph-tests = craneLib.cargoTest (
              commonArgs
              // {
                inherit cargoArtifacts;
              }
            );

            home-manager-module-eval = evalModuleCheck "home-manager-module" homeManagerModule {
              launchd.agents = pkgs.lib.mkOption {
                type = pkgs.lib.types.attrsOf pkgs.lib.types.anything;
                default = { };
              };
            };

            darwin-module-eval = evalModuleCheck "darwin-module" darwinModule {
              launchd.user.agents = pkgs.lib.mkOption {
                type = pkgs.lib.types.attrsOf pkgs.lib.types.anything;
                default = { };
              };
            };
          };

          devshells.default = {
            packages = [
              pkgs.cargo
              pkgs.clippy
              pkgs.git
              pkgs.rust-analyzer
              pkgs.rustc
              pkgs.rustfmt
              pkgs.sqlite
            ];
          };
        };
    };
}
