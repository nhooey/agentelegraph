{
  description = "agentelegraph dev-shell skill set — an isolated sub-flake invoked at runtime by the root dev shell, never a root input, so skill sources live only in this flake's lock.";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    systems.url = "github:nix-systems/default";

    # The builder library; it carries no skill inputs.
    agent-skills-nix = {
      url = "github:nhooey/agent-skills-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # Skill sources. They follow `nixpkgs` but not `agent-skills-nix`, so
    # each keeps its own compatible builder.
    #
    # agent-skills-nixpkgs' family combinations, through their own subdir
    # flake; this repository takes the `applications` family's set.
    agent-skills-nixpkgs-combinations = {
      url = "github:nhooey/agent-skills-nixpkgs?dir=sources/combinations";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # Functional Rust style and conventions.
    rust-skills = {
      url = "github:nhooey/rust-skills";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        systems.follows = "systems";
      };
    };

    # Nix language packaging guidance for Rust and launchd packaging work.
    nix-skills = {
      url = "github:nhooey/nix-skills";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      agent-skills-nix,
      ...
    }@inputs:
    agent-skills-nix.lib.mkDevshellSkillsFlake {
      inherit nixpkgs;
      systems = import inputs.systems;
      name = "agentelegraph-skills";
      sources = [
        # The base set, shipped defaults, and changelog skill.
        { source = inputs.agent-skills-nixpkgs-combinations.combinations.applications; }
        # Rust style and functional architecture guidance.
        { source = inputs.rust-skills; }
        # Language packaging guidance for Rust binaries and Nix packages.
        {
          source = inputs.nix-skills;
          skills = [ "nix-language-packaging" ];
        }
      ];
    };
}
