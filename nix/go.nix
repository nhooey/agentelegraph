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
      ../schemas
      ../skills/agentelegraph/SKILL.md
      ../plugins
      ../tests/conformance
      ../tests/fixtures/launch
      ../nix/modules/launchd-agent.plist.in
    ];
  };

  version = "0.3.0";
  vendorHash = "sha256-EvBg7WjDjc3y+JhRI4XsNByuee2msn7M+pVjUCgaZAs=";

  tsOmitTags = [
    "ts_omit_ssh"
    "ts_omit_taildrop"
    "ts_omit_webclient"
    "ts_omit_aws"
    "ts_omit_kube"
    "ts_omit_bird"
    "ts_omit_capture"
    "ts_omit_drive"
    "ts_omit_tap"
    "ts_omit_portmapper"
    "ts_omit_wakeonlan"
    "ts_omit_syspolicy"
    "ts_omit_desktop_sessions"
  ];

  mkGoPackage =
    {
      pname,
      tags,
      description,
    }:
    pkgs.buildGoModule {
      inherit
        pname
        version
        src
        vendorHash
        tags
        ;
      subPackages = [ "cmd/agentelegraph" ];
      env.CGO_ENABLED = 0;
      flags = [ "-trimpath" ];
      ldflags = [
        "-s"
        "-w"
      ];
      doCheck = false;
      meta = {
        inherit description;
        mainProgram = "agentelegraph";
      };
    };

  package = mkGoPackage {
    pname = "agentelegraph-go";
    tags = tsOmitTags;
    description = "Go single-binary implementation of the agentelegraph local MCP broker";
  };

  slimPackage = mkGoPackage {
    pname = "agentelegraph-slim";
    tags = [ "notsnet" ];
    description = "Slim Go single-binary implementation of the agentelegraph local MCP broker built without embedded tsnet";
  };
in
{
  inherit
    src
    package
    slimPackage
    ;
}
