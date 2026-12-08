{
  pkgs,
  craneLib,
  commonArgs,
  cargoArtifacts,
}:
{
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
}
