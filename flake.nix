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
        flake-parts.follows = "flake-parts";
        treefmt-nix.follows = "treefmt-nix";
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
        treefmt-nix.follows = "treefmt-nix";
      };
    };

    crane.url = "github:ipetkov/crane";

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
      homeManagerModule = import ./nix/home-manager-module.nix packageForSystem;
      darwinModule = import ./nix/darwin-module.nix packageForSystem;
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
            || (pkgs.lib.hasSuffix "defaults.yaml" path)
            || (pkgs.lib.hasSuffix "schema.yaml" path)
            || (pkgs.lib.hasSuffix "launchd-agent.plist.in" path)
            || (pkgs.lib.hasSuffix "SKILL.md" path)
            || (pkgs.lib.hasInfix "/plugins/" path)
            || (pkgs.lib.hasInfix "/tools/" path)
            || (pkgs.lib.hasInfix "/tests/fixtures/" path)
            || (craneLib.filterCargoSources path type);
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = extraAssetFilter;
          };

          commonArgs = {
            inherit src;
            strictDeps = true;
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
            cargoExtraArgs = "--no-default-features";
          };

          cargoArtifacts = craneLib.buildDepsOnly (
            commonArgs
            // {
              src = craneLib.cleanCargoSource ./.;
            }
          );

          agentelegraph = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              doCheck = false;
              meta.mainProgram = "agentelegraph";
              postInstall = ''
                install -D --mode=u=rw,go=r config/defaults.yaml "$out/share/agentelegraph/defaults.yaml"
                install -D --mode=u=rw,go=r config/schema.yaml "$out/share/agentelegraph/schema.yaml"
                install -D --mode=u=rw,go=r nix/launchd-agent.plist.in "$out/share/agentelegraph/launchd-agent.plist.in"
              '';
            }
          );

          agentelegraphBin = pkgs.lib.getExe agentelegraph;

          muxE2eAssetsDir = pkgs.runCommand "agentelegraph-mux-e2e-assets" { } ''
            mkdir --parents "$out/plugins" "$out/skills"
            cp --recursive ${./plugins}/. "$out/plugins/"
            cp --recursive ${./skills}/. "$out/skills/"
          '';

          muxE2eApp = pkgs.writeShellApplication {
            name = "agentelegraph-mux-e2e";
            runtimeInputs = [
              agentelegraph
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
            runtimeEnv = {
              AGENTELEGRAPH_MUX_E2E_LIB_DIR = "${./tools/lib}";
              AGENTELEGRAPH_MUX_E2E_ASSETS_DIR = "${muxE2eAssetsDir}";
            };
            text = builtins.readFile ./tools/agentelegraph-mux-e2e;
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

          checks = {
            inherit agentelegraph;
            agentelegraph-mux-e2e = muxE2eApp;
            claude-plugin = config.packages.plugin;
            antigravity-plugin = config.packages.antigravity-plugin;
            codex-plugin = config.packages.codex-plugin;
            opencode-plugin = config.packages.opencode-plugin;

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
                nativeBuildInputs =
                  commonArgs.nativeBuildInputs
                  ++ [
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
              }
            );

            mux-e2e-shellcheck =
              pkgs.runCommand "check-mux-e2e-shellcheck"
                {
                  nativeBuildInputs = [ pkgs.shellcheck ];
                }
                ''
                  shellcheck --severity=warning ${./tools/agentelegraph-mux-e2e} ${./tools/lib/role_launcher.sh} ${./tools/lib/mux_tmux.sh} ${./tools/lib/mux_cmux.sh} ${./tools/lib/state_io.sh} ${./tools/lib/reconcile.sh} ${./tools/lib/verify.sh} ${./tools/lib/teardown.sh} ${./tests/fixtures/launch/launch_path_trap.sh} ${./tests/fixtures/launch/launch_target_ok.sh} ${./tests/fixtures/launch/launch_healthy_ok.sh} ${./tests/fixtures/launch/stalled_broker.sh} ${./tests/fixtures/mux/test_cmux_adapter.sh} ${./tests/fixtures/mux/test_ink_prompt_regexes.sh} ${./tests/fixtures/agy/mock_agy_exit_hang.sh} ${./tests/fixtures/agy/mock_agy_mcp_ready.sh} ${./tests/fixtures/agy/mock_agy_tmux_exit_hang.sh}
                  touch "$out"
                '';

            agy-workaround-canary =
              pkgs.runCommand "check-agy-workaround-canary"
                {
                  nativeBuildInputs = [
                    checkAgyWorkaroundsApp
                    pkgs.jq
                  ];
                }
                ''
                  check-agy-workarounds --help > /dev/null
                  check-agy-workarounds --dry-run --json | jq --exit-status '.dry_run == true and .exit_code == 0 and (.planned_probes | length) == 4' > /dev/null
                  check-agy-workarounds --check exit-hang --dry-run --json | jq --exit-status '.planned_probes[0].name == "exit-hang" and (.planned_probes | length) == 1' > /dev/null
                  check-agy-workarounds --check hook-conversation-service-env --dry-run --json | jq --exit-status '.planned_probes[0].name == "hook-conversation-service-env" and (.planned_probes | length) == 1' > /dev/null
                  check-agy-workarounds --check pre-tool-use-updated-input --dry-run --json | jq --exit-status '.planned_probes[0].name == "pre-tool-use-updated-input" and (.planned_probes | length) == 1' > /dev/null
                  touch "$out"
                '';

            mux-e2e-cli =
              pkgs.runCommand "check-mux-e2e-cli"
                {
                  nativeBuildInputs = [
                    muxE2eApp
                    pkgs.jq
                    pkgs.python3
                  ];
                }
                ''
                  agentelegraph-mux-e2e --help > /dev/null
                  agentelegraph-mux-e2e plan --backend tmux --scenario mock --run-id check-tmux --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "tmux"' > /dev/null
                  agentelegraph-mux-e2e plan --backend cmux --scenario live --agents agy,claude --run-id check-cmux --state-dir "$TMPDIR" --json | jq --exit-status '.summary.total_ops == 8 and .backend == "cmux"' > /dev/null
                  agentelegraph-mux-e2e --dry-run --backend tmux --scenario mock --run-id check-dry --state-dir "$TMPDIR" > /dev/null
                  touch "$out"
                '';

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

            harness-permissions =
              let
                agyAllow = harnessPermissions.antigravity.allow;
                claudeAllow = harnessPermissions.claude.allow;
                allRules = agyAllow ++ claudeAllow;
                hasSessionTitle =
                  (builtins.any (pkgs.lib.hasInfix "session-title") agyAllow)
                  && (builtins.any (pkgs.lib.hasInfix "session-title") claudeAllow);
                hasForbidden = builtins.any (
                  rule: (pkgs.lib.hasInfix "setup" rule) || (pkgs.lib.hasInfix "serve" rule)
                ) allRules;
                serialized = builtins.toJSON harnessPermissions;
              in
              assert pkgs.lib.assertMsg (
                builtins.isList agyAllow && agyAllow != [ ] && builtins.isList claudeAllow && claudeAllow != [ ]
              ) "harnessPermissions must export non-empty antigravity.allow and claude.allow lists";
              assert pkgs.lib.assertMsg hasSessionTitle
                "harnessPermissions must include session-title in both antigravity.allow and claude.allow";
              assert pkgs.lib.assertMsg (!hasForbidden) "harnessPermissions must exclude setup and serve";
              pkgs.runCommand "check-harness-permissions" { } ''
                printf '%s\n' ${pkgs.lib.escapeShellArg serialized} > "$out"
                grep --quiet "session-title" "$out"
                ! grep --quiet --extended-regexp "setup|serve" "$out"
              '';
          };

          devshells.default = {
            commands = [
              # test
              {
                category = "test";
                name = "agentelegraph-mux-e2e";
                help = "Run declarative mux integration tests across tmux or cmux";
                command = ''exec "$PRJ_ROOT/tools/agentelegraph-mux-e2e" "$@"'';
              }
            ];
            packages = [
              pkgs.bash
              pkgs.cargo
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
