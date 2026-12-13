{
  description = "Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging across interactive AI coding agent sessions";

  inputs = {
    # Tracks nixos-unstable for current Rust, rmcp, and AI agent CLI toolchains.
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    systems.url = "github:nix-systems/default";

    # Pure Nix plugin builder library for Claude Code, Antigravity, Codex, and OpenCode.
    agent-plugins-nix = {
      url = "github:nhooey/agent-plugins-nix";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        systems.follows = "systems";
        flake-parts.follows = "flake-parts";
        treefmt-nix.follows = "treefmt-nix";
        agent-skills-nix.follows = "agent-skills-nix";
      };
    };

    # The builder library, not a skill: it provides the
    # `flakeModules.devshellSkills` module that wires the dev-shell skill set
    # in below. Skill sources live only in `skills-devshell/`'s lock, invoked
    # at runtime by the dev shell so this root flake carries zero skill
    # source inputs.
    agent-skills-nix = {
      url = "github:nhooey/agent-skills-nix";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        systems.follows = "systems";
        flake-parts.follows = "flake-parts";
        treefmt-nix.follows = "treefmt-nix";
        document-skills.inputs = {
          nixpkgs.follows = "nixpkgs";
          systems.follows = "systems";
          flake-parts.follows = "flake-parts";
          treefmt-nix.follows = "treefmt-nix";
          agent-skills-nix.follows = "agent-skills-nix";
        };
      };
    };

    crane.url = "github:ipetkov/crane";

    cli-plugins = {
      url = "github:nhooey/cli-plugins";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        flake-parts.follows = "flake-parts";
        systems.follows = "systems";
      };
    };

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{
      self,
      flake-parts,
      systems,
      crane,
      ...
    }:
    let
      packageForSystem = system: self.packages.${system}.agentelegraph;
      homeManagerModule = import ./nix/modules/home-manager.nix packageForSystem;
      darwinModule = import ./nix/modules/darwin.nix packageForSystem;
      harnessPermissions = import ./nix/harness-permissions.nix;
    in
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = import systems;

      imports = [
        inputs.agent-plugins-nix.flakeModules.claudePlugin
        inputs.agent-plugins-nix.flakeModules.antigravityPlugin
        inputs.agent-plugins-nix.flakeModules.codexPlugin
        inputs.agent-plugins-nix.flakeModules.openCodePlugin
        inputs.agent-skills-nix.flakeModules.devshellSkills
        inputs.treefmt-nix.flakeModule
      ];

      # numtide/devshell installs its launcher as $DEVSHELL_DIR/bin/<name>,
      # so the name must not shadow `agentelegraph`.
      agent-skills-nix.devshellSkills = {
        name = "agentelegraph-dev";
      };

      flake = {
        lib = {
          inherit harnessPermissions;
        };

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
          config,
          lib,
          pkgs,
          system,
          ...
        }:
        let
          craneLib = crane.mkLib pkgs;
          cargoVendorDir = craneLib.vendorCargoDeps {
            cargoLock = ./Cargo.lock;
            outputHashes = {
              "git+https://github.com/nhooey/cli-plugins.git?rev=b8ffa636dbb56dbc5310b3fee96032c690c52a1d#b8ffa636dbb56dbc5310b3fee96032c690c52a1d" =
                "sha256-g3GO5f+q0nLI31c5geUxG5vpBYRwqPnLTOA+VGWNHpw=";
            };
          };

          testRuntimeInputs = [
            pkgs.bash
            pkgs.coreutils
            pkgs.curl
            pkgs.git
            pkgs.jq
            pkgs.python3
            pkgs.sqlite
            pkgs.tmux
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];

          craneBuild = inputs.cli-plugins.lib.mkCraneChecks {
            inherit pkgs lib craneLib;
            root = ./.;
            pname = "agentelegraph";
            extraFilesets = [
              ./config
              ./migrations
              ./nix/modules/launchd-agent.plist.in
              ./plugins
              ./skills/agentelegraph/SKILL.md
              ./tests/fixtures
            ];
            cargoExtraArgs = "--no-default-features";
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
            extraCommonArgs = {
              inherit cargoVendorDir;
            };
            extraPackageArgs = {
              meta.mainProgram = "agentelegraph";
              postInstall = ''
                install -D --mode=u=rw,go=r config/defaults.yaml "$out/share/agentelegraph/defaults.yaml"
                install -D --mode=u=rw,go=r config/schema.yaml "$out/share/agentelegraph/schema.yaml"
                install -D --mode=u=rw,go=r nix/modules/launchd-agent.plist.in "$out/share/agentelegraph/launchd-agent.plist.in"
              '';
            };
            nextestArgs = "--no-fail-fast --retries 2";
            extraNextestArgs = {
              preBuild = ''
                export PATH="$PATH:${pkgs.lib.makeBinPath testRuntimeInputs}"
              '';
            };
            includeBuildCheck = false;
          };

          agentelegraph = craneBuild.package;

          agentelegraphBin = pkgs.lib.getExe agentelegraph;

          muxE2eApp = pkgs.writeShellApplication {
            name = "agentelegraph-mux-e2e";
            runtimeInputs = [
              agentelegraph
              pkgs.git
              pkgs.tmux
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];
            text = ''
              exec agentelegraph-mux-e2e "$@"
            '';
          };

          checkAgyWorkaroundsApp = pkgs.writeShellApplication {
            name = "check-agy-workarounds";
            runtimeInputs = [
              agentelegraph
              pkgs.git
              pkgs.tmux
            ];
            text = ''
              exec check-agy-workarounds "$@"
            '';
          };

          integrationTestApp = pkgs.writeShellApplication {
            name = "agentelegraph-integration-test";
            runtimeInputs = [
              agentelegraph
              pkgs.git
              pkgs.claude-code
              pkgs.antigravity-cli
              pkgs.codex
              pkgs.opencode
            ];
            text = ''
              exec agentelegraph-live-test "$@"
            '';
          };
        in
        {
          _module.args.pkgs = import inputs.nixpkgs {
            inherit system;
            config.allowUnfreePredicate =
              pkg:
              builtins.elem (lib.getName pkg) [
                "antigravity-cli"
                "claude-code"
              ];
          };

          treefmt = {
            projectRootFile = "flake.nix";
            programs = {
              nixfmt.enable = true;
              rustfmt.enable = true;
              shfmt.enable = true;
            };
          };

          agent-plugins = {
            claudePlugin = {
              enable = true;
              src = ./plugins/harnesses/claude;
              include = [
                ".claude-plugin/plugin.json"
                ".mcp.json"
                "hooks"
                "skills"
              ];
              postPatch = ''
                substituteInPlace hooks/hooks.json --replace-fail '"agentelegraph hook' '"${agentelegraphBin} hook'
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            antigravityPlugin = {
              enable = true;
              src = ./plugins/harnesses/antigravity;
              postPatch = ''
                substituteInPlace hooks.json --replace-fail '"agentelegraph hook' '"${agentelegraphBin} hook'
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            codexPlugin = {
              enable = true;
              src = ./plugins/harnesses/codex;
              postPatch = ''
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            openCodePlugin = {
              enable = true;
              src = ./plugins/harnesses/opencode/agentelegraph.ts;
              name = "agentelegraph";
              version = "0.1.0";
            };
          };

          packages = {
            inherit agentelegraph;
            agentelegraph-mux-e2e = muxE2eApp;
            default = agentelegraph;
          };

          apps = {
            check-agy-workarounds = {
              type = "app";
              program = pkgs.lib.getExe checkAgyWorkaroundsApp;
              meta.description = "Run upstream Antigravity CLI (agy) workaround retirement canaries against a local mock MCP server";
            };
            integration-test = {
              type = "app";
              program = pkgs.lib.getExe integrationTestApp;
              meta.description = "Run a live ring-relay MCP integration test across Nix-packaged claude, agy, codex, and opencode CLIs";
            };
            mux-integration-test = {
              type = "app";
              program = pkgs.lib.getExe muxE2eApp;
              meta.description = "Run declarative multiplexer integration tests for agentelegraph across tmux or cmux";
            };
          };

          checks = import ./nix/checks {
            inherit
              pkgs
              craneBuild
              agentelegraph
              muxE2eApp
              checkAgyWorkaroundsApp
              homeManagerModule
              darwinModule
              harnessPermissions
              ;
            pluginPackages = config.packages;
          };

          devshells.default = {
            commands = [
              # test
              {
                category = "test";
                name = "agentelegraph-mux-e2e";
                help = "Run declarative mux integration tests across tmux or cmux";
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
              pkgs.python3
              pkgs.rust-analyzer
              pkgs.rustc
              pkgs.rustfmt
              pkgs.shellcheck
              pkgs.shfmt
              pkgs.sqlite
              pkgs.tmux
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];
          };
        };
    };
}
