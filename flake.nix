{
  description = "Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging across interactive AI coding agent sessions";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    systems.url = "github:nix-systems/default";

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
      flake-parts,
      systems,
      ...
    }:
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

      perSystem =
        { pkgs, ... }:
        {
          treefmt = {
            projectRootFile = "flake.nix";
            programs.nixfmt.enable = true;
          };

          devshells.default = {
            packages = [
              pkgs.git
            ];
          };
        };
    };
}
