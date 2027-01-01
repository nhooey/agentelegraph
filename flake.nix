{
  description = "Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging across interactive AI coding agent sessions";

  inputs = {
    # Tracks nixos-unstable for current Go and AI agent CLI toolchains.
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
      };
    };
  };

  outputs =
    inputs@{
      self,
      flake-parts,
      systems,
      ...
    }:
    let
      packageForSystem = system: self.packages.${system}.agentelegraph;
      homeManagerModule = import ./nix/modules/home-manager.nix packageForSystem;
      darwinModule = import ./nix/modules/darwin.nix packageForSystem;
      nixosModule = import ./nix/modules/nixos.nix packageForSystem;
      harnessPermissions = import ./nix/harness-permissions.nix;
    in
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = import systems;

      imports = [
        inputs.flake-parts.flakeModules.partitions
        inputs.agent-plugins-nix.flakeModules.claudePlugin
        inputs.agent-plugins-nix.flakeModules.antigravityPlugin
        inputs.agent-plugins-nix.flakeModules.codexPlugin
        inputs.agent-plugins-nix.flakeModules.openCodePlugin
      ];

      partitionedAttrs = {
        checks = "dev";
        devShells = "dev";
        formatter = "dev";
        legacyPackages = "dev";
      };

      partitions.dev = {
        extraInputsFlake = ./dev;
        module = {
          imports = [ ./dev/flake-module.nix ];
        };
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

        nixosModules = {
          agentelegraph = nixosModule;
          default = nixosModule;
        };
      };

      perSystem =
        {
          lib,
          pkgs,
          system,
          ...
        }:
        let
          goBuild = import ./nix/go.nix {
            inherit pkgs lib;
          };

          agentelegraph = goBuild.package;
          agentelegraph-slim = goBuild.slimPackage;

          agentelegraphBin = pkgs.lib.getExe agentelegraph;

          grokPlugin = pkgs.runCommand "grok-plugin-agentelegraph-0.7.0" { } ''
            mkdir -p "$out/skills/agentelegraph"
            cp ${./plugins/grok/plugin.json} "$out/plugin.json"
            cp ${./plugins/grok/mcp.json} "$out/mcp.json"
            cp ${./plugins/grok/hooks.json} "$out/hooks.json"
            install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} "$out/skills/agentelegraph/SKILL.md"
            substituteInPlace "$out/mcp.json" --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
            substituteInPlace "$out/hooks.json" --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
          '';

          muxE2eApp = pkgs.writeShellApplication {
            name = "agentelegraph-mux-e2e";
            runtimeInputs = [
              agentelegraph
              goBuild.muxE2e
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
              goBuild.checkAgyWorkarounds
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
              goBuild.liveTest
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

          agent-plugins = {
            claudePlugin = {
              enable = true;
              src = ./plugins/claude;
              include = [
                ".claude-plugin/plugin.json"
                ".mcp.json"
                "hooks"
                "skills"
              ];
              postPatch = ''
                substituteInPlace .mcp.json --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
                substituteInPlace hooks/hooks.json --replace-fail '"agentelegraph hook' '"${agentelegraphBin} hook'
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            antigravityPlugin = {
              enable = true;
              src = ./plugins/antigravity;
              postPatch = ''
                substituteInPlace mcp_config.json --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
                substituteInPlace hooks.json --replace-fail '"agentelegraph hook' '"${agentelegraphBin} hook'
                install -D --mode=u=rw,go=r ${./plugins/antigravity/sidecars/agentelegraph-push/sidecar.json} sidecars/agentelegraph-push/sidecar.json
                substituteInPlace sidecars/agentelegraph-push/sidecar.json --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            codexPlugin = {
              enable = true;
              src = ./plugins/codex;
              postPatch = ''
                substituteInPlace .mcp.json --replace-fail '"command": "agentelegraph"' '"command": "${agentelegraphBin}"'
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };

            openCodePlugin = {
              enable = true;
              src = ./plugins/opencode/agentelegraph.ts;
              name = "agentelegraph";
              version = "0.7.0";
              postPatch = ''
                cp -r ${./plugins/opencode/agentelegraph} agentelegraph
                chmod -R u+w agentelegraph
                install -D --mode=u=rw,go=r ${./skills/agentelegraph/SKILL.md} skills/agentelegraph/SKILL.md
              '';
            };
          };

          packages = {
            inherit agentelegraph agentelegraph-slim;
            agentelegraph-mux-e2e = muxE2eApp;
            grok-plugin = grokPlugin;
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
              meta.description = "Run declarative multiplexer integration tests for agentelegraph in tmux";
            };
          };
        };
    };
}
