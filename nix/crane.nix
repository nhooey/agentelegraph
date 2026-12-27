{
  pkgs,
  lib,
  craneLib,
  cli-plugins,
}:
let
  cargoVendorDir = craneLib.vendorCargoDeps {
    cargoLock = ../Cargo.lock;
    outputHashes = {
      "git+https://github.com/nhooey/cli-plugins.git?rev=39f5b37e0c4533a5a97b4aad6ed7f86daff03742#39f5b37e0c4533a5a97b4aad6ed7f86daff03742" =
        "sha256-Sivz2VTArwXKxPMZOwLSWyk9D4VuXJCguRMvGfqVRdM=";
    };
  };

  testRuntimeInputs = [
    pkgs.bash
    pkgs.coreutils
    pkgs.curl
    pkgs.git
    pkgs.jq
    pkgs.sqlite
    pkgs.tmux
  ]
  ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];
  craneBuild = cli-plugins.lib.mkCraneChecks {
    inherit pkgs lib craneLib;
    root = ../.;
    pname = "agentelegraph";
    extraFilesets = [
      ../README.md
      ../clippy.toml
      ../config
      ../deny.toml
      ../docs/cli-and-mcp.md
      ../docs/harnesses.md
      ../docs/multi-bot-workflows.md
      ../docs/networking.md
      ../migrations
      ../nix/modules/launchd-agent.plist.in
      ../plugins
      ../skills/agentelegraph/SKILL.md
      ../tests/fixtures
      (lib.fileset.fileFilter (file: file.hasExt "snap") ../src)
      (lib.fileset.fileFilter (file: file.hasExt "snap") ../tests)
    ];
    cargoExtraArgs = "--no-default-features";
    nativeBuildInputs = [ pkgs.pkg-config ];
    buildInputs = [ pkgs.sqlite ];
    extraCommonArgs = {
      inherit cargoVendorDir;
    };
    extraPackageArgs = {
      cargoExtraArgs = "-p agentelegraph --no-default-features";
      meta.mainProgram = "agentelegraph";
      postInstall = ''
        install -D --mode=u=rw,go=r config/defaults.yaml "$out/share/agentelegraph/defaults.yaml"
        install -D --mode=u=rw,go=r config/schema.yaml "$out/share/agentelegraph/schema.yaml"
        install -D --mode=u=rw,go=r nix/modules/launchd-agent.plist.in "$out/share/agentelegraph/launchd-agent.plist.in"
      '';
    };
    clippyArgs = "--workspace --all-targets -- --deny warnings";
    nextestArgs = "--workspace --no-fail-fast --retries 2";
    releaseTestProfile = false;
    extraNextestArgs = {
      preBuild = ''
        export PATH="$PATH:${lib.makeBinPath testRuntimeInputs}"
      '';
    };
    includeBuildCheck = false;
  };

  checkAgyWorkarounds = craneLib.buildPackage (
    craneBuild.commonArgs
    // {
      pname = "check-agy-workarounds";
      cargoArtifacts = craneBuild.releaseCargoArtifacts;
      cargoExtraArgs = "-p agentelegraph-workarounds-antigravity --bin check-agy-workarounds";
      doCheck = false;
      meta.mainProgram = "check-agy-workarounds";
    }
  );
in
craneBuild
// {
  inherit checkAgyWorkarounds;
}
