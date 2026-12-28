{
  pkgs,
  lib,
}:
let
  src = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      ../go.mod
      ../go.sum
      ../assets.go
      ../.golangci.yml
      ../cmd
      ../internal
      ../config/defaults.yaml
      ../config/schema.yaml
      ../config/go-extensions.yaml
      ../config/go-extensions.schema.yaml
      ../migrations
      ../skills/agentelegraph/SKILL.md
    ];
  };

  package = pkgs.buildGoModule {
    pname = "agentelegraph-go";
    version = "0.3.0";
    inherit src;
    subPackages = [ "cmd/agentelegraph" ];
    vendorHash = "sha256-QSoR8xelNf9oU5tMEQIeUSC8lGLac2UMVFEVtPeX5a8=";
    env.CGO_ENABLED = 0;
    flags = [ "-trimpath" ];
    ldflags = [
      "-s"
      "-w"
    ];
    doCheck = false;
    meta = {
      description = "Go single-binary implementation of the agentelegraph local MCP broker";
      mainProgram = "agentelegraph";
    };
  };
in
{
  inherit src package;
}
