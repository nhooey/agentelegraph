{
  pkgs,
  craneLib,
  craneBuild,
}:
{
  agentelegraph-clippy = craneBuild.clippy;
  agentelegraph-tests = craneBuild.nextest;
  agentelegraph-machete =
    pkgs.runCommand "agentelegraph-machete"
      {
        nativeBuildInputs = [ pkgs.cargo-machete ];
      }
      ''
        cargo-machete --skip-target-dir ${craneBuild.src}
        touch "$out"
      '';
  agentelegraph-deny = craneLib.cargoDeny (
    craneBuild.commonArgs
    // {
      cargoExtraArgs = "";
      cargoDenyExtraArgs = "--offline --locked --workspace";
      cargoDenyChecks = "bans licenses";
    }
  );
}
