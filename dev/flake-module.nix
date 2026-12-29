{
  inputs,
  self,
  ...
}:
{
  imports = [
    inputs.devshell.flakeModule
    inputs.treefmt-nix.flakeModule
    inputs.nix-dev-modules.flakeModules.default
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
      goBuild = import ../nix/go.nix {
        inherit pkgs lib;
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
      nixDevModules = {
        analysisShell = {
          enable = true;
          name = "agentelegraph-analysis";
          languages = [ "rust" ];
          extraPackages = [
            pkgs.cargo
            pkgs.rustc
          ];
        };

        treefmtPresets = {
          enable = true;
          markdown = false;
          rust = true;
          shfmtIndent = 0;
        };
      };

      checks = import ./checks {
        inherit
          pkgs
          craneLib
          craneBuild
          goBuild
          agentelegraph
          muxE2eApp
          checkAgyWorkaroundsApp
          ;
        homeManagerModule = self.homeManagerModules.agentelegraph;
        darwinModule = self.darwinModules.agentelegraph;
        harnessPermissions = self.lib.harnessPermissions;
        pluginPackages = self.packages.${system};
      };

      # Opt-in Linux-only sandboxed container chaos suite kept out of `checks` so
      # stock Linux hosts without `uid-range`/`devnet` daemon features still pass
      # `nix flake check` cleanly.
      legacyPackages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        tests = {
          federation-nspawn = import ./tests/federation-nspawn.nix {
            inherit pkgs agentelegraph;
            nixosModule = self.nixosModules.agentelegraph;
            transport = "http";
          };
          federation-nspawn-go = import ./tests/federation-nspawn.nix {
            inherit pkgs;
            agentelegraph = self.packages.${system}.agentelegraph-go;
            nixosModule = self.nixosModules.agentelegraph;
            transport = "nats";
          };
        };
      };

      devshells.default = {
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
          pkgs.go
          pkgs.golangci-lint
          pkgs.gopls
          pkgs.govulncheck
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
    };
}
