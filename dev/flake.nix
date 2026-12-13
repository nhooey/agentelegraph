{
  description = "Development-only flake inputs for agentelegraph";

  inputs = {
    # Named with a `dev-` prefix so `flake-parts` `partitions` (`inputs //
    # extraInputs`) does not shadow the root flake's `nixpkgs`, `flake-parts`,
    # or `systems` inside the `dev` partition, while still deduplicating those
    # transitive inputs within `dev/flake.lock`.
    dev-nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    dev-flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "dev-nixpkgs";
    };

    dev-systems.url = "github:nix-systems/default";

    # The builder library, not a skill: it provides the
    # `flakeModules.devshellSkills` module that wires the dev-shell skill set
    # in below. Skill sources live only in `skills-devshell/`'s lock, invoked
    # at runtime by the dev shell so this flake carries zero skill source
    # inputs.
    agent-skills-nix = {
      url = "github:nhooey/agent-skills-nix";
      inputs = {
        nixpkgs.follows = "dev-nixpkgs";
        systems.follows = "dev-systems";
        flake-parts.follows = "dev-flake-parts";
      };
    };

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "dev-nixpkgs";
    };
  };

  outputs = _: { };
}
