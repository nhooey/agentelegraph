{
  pkgs,
  craneLib,
  withArtifacts,
}:
let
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
in
{
  agentelegraph-clippy = craneLib.cargoClippy (
    withArtifacts
    // {
      cargoClippyExtraArgs = "--all-targets -- --deny warnings";
    }
  );

  agentelegraph-tests = craneLib.cargoNextest (
    withArtifacts
    // {
      cargoNextestExtraArgs = "--no-fail-fast --retries 2";
      preBuild = ''
        export PATH="$PATH:${pkgs.lib.makeBinPath testRuntimeInputs}"
      '';
    }
  );
}
