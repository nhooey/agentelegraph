{ pkgs }:
let
  inherit (pkgs) lib;
  opencodeSrc = lib.fileset.toSource {
    root = ../..;
    fileset = ../../plugins/opencode;
  };
in
{
  opencode-plugin-test = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-opencode-plugin-test";
    src = opencodeSrc;
    nativeBuildInputs = [ pkgs.nodejs ];
    dontConfigure = true;
    dontInstall = true;
    buildPhase = ''
      export HOME="$TMPDIR/home"
      export XDG_CONFIG_HOME="$TMPDIR/xdg-config"
      export XDG_STATE_HOME="$TMPDIR/xdg-state"
      export AGENTELEGRAPH_SYSTEM_CONFIG="$TMPDIR/nonexistent-system.yaml"
      mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"
      node --test plugins/opencode/agentelegraph.test.ts
      touch "$out"
    '';
  };
}
