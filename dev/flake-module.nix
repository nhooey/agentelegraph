{
  inputs,
  self,
  ...
}:
{
  imports = [
    inputs.devshell.flakeModule
    inputs.treefmt-nix.flakeModule
  ];

  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      craneLib = inputs.crane.mkLib pkgs;
      craneBuild = import ../nix/crane.nix {
        inherit pkgs lib craneLib;
        inherit (inputs) cli-plugins;
      };
      agentelegraph = self.packages.${system}.agentelegraph;
      muxE2eApp = self.packages.${system}.agentelegraph-mux-e2e;
      checkAgyWorkaroundsApp = pkgs.writeShellApplication {
        name = "check-agy-workarounds";
        runtimeInputs = [
          craneBuild.checkAgyWorkarounds
          pkgs.git
          pkgs.tmux
        ];
        text = ''
          exec check-agy-workarounds "$@"
        '';
      };
    in
    {
      treefmt = {
        projectRootFile = "flake.nix";
        programs = {
          nixfmt.enable = true;
          rustfmt.enable = true;
          shfmt.enable = true;
        };
      };

      checks = import ./checks {
        inherit
          pkgs
          craneBuild
          agentelegraph
          muxE2eApp
          checkAgyWorkaroundsApp
          ;
        homeManagerModule = self.homeManagerModules.agentelegraph;
        darwinModule = self.darwinModules.agentelegraph;
        harnessPermissions = self.lib.harnessPermissions;
        pluginPackages = self.packages.${system};
      };

      devshells = {
        default = {
          # numtide/devshell installs its launcher as $DEVSHELL_DIR/bin/<name>,
          # so the name must not shadow `agentelegraph`.
          name = "agentelegraph-dev";
          motd = "Entered agentelegraph-dev (run 'menu' for commands).";
          commands = [
            # test
            {
              category = "test";
              name = "agentelegraph-mux-e2e";
              help = "Run declarative mux integration tests in tmux";
              command = ''exec cargo run --quiet --bin agentelegraph-mux-e2e -- "$@"'';
            }
          ];
          packages = [
            pkgs.bash
            pkgs.cargo
            pkgs.cargo-nextest
            pkgs.clippy
            pkgs.coreutils
            pkgs.curl
            pkgs.git
            pkgs.jq
            pkgs.rust-analyzer
            pkgs.rustc
            pkgs.rustfmt
            pkgs.shellcheck
            pkgs.shfmt
            pkgs.sqlite
            pkgs.tmux
          ]
          ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];
        };

        # Opt-in structural analysis shell kept separate from devshells.default
        # so routine direnv activation stays lean.
        analysis = {
          name = "agentelegraph-analysis";
          motd = "agentelegraph-analysis — run 'menu' to list commands.";
          packages = [
            pkgs.cargo
            pkgs.rustc
          ];
          commands = [
            # analysis
            {
              category = "analysis";
              help = "Search code structurally by AST pattern";
              package = pkgs.ast-grep;
            }
            {
              category = "analysis";
              help = "Detect unused Cargo dependencies";
              package = pkgs.cargo-machete;
            }
            {
              category = "analysis";
              help = "Inspect Rust module trees and dependency graphs";
              package = pkgs.cargo-modules;
            }
            {
              category = "analysis";
              help = "Explore Nix derivation and runtime closures";
              package = pkgs.nix-tree;
            }
          ];
        };
      };
    };
}
