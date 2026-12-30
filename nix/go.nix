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
      subPackage ? "cmd/agentelegraph",
      mainProgram ? "agentelegraph",
      tags ? [ ],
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
      subPackages = [ subPackage ];
      env.CGO_ENABLED = 0;
      flags = [ "-trimpath" ];
      ldflags = [
        "-s"
        "-w"
      ];
      doCheck = false;
      meta = {
        inherit description mainProgram;
      };
    };

  package = mkGoPackage {
    pname = "agentelegraph";
    tags = tsOmitTags;
    description = "Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging across interactive AI coding agent sessions";
  };

  slimPackage = mkGoPackage {
    pname = "agentelegraph-slim";
    tags = [ "notsnet" ];
    description = "Slim Go single-binary implementation of the agentelegraph local MCP broker built without embedded tsnet";
  };

  muxE2e = mkGoPackage {
    pname = "agentelegraph-mux-e2e";
    subPackage = "cmd/agentelegraph-mux-e2e";
    mainProgram = "agentelegraph-mux-e2e";
    description = "Declarative multiplexer integration test driver for agentelegraph";
  };

  liveTest = mkGoPackage {
    pname = "agentelegraph-live-test";
    subPackage = "cmd/agentelegraph-live-test";
    mainProgram = "agentelegraph-live-test";
    description = "Live multi-harness ring-relay MCP integration test driver for agentelegraph";
  };

  checkAgyWorkarounds = mkGoPackage {
    pname = "check-agy-workarounds";
    subPackage = "cmd/check-agy-workarounds";
    mainProgram = "check-agy-workarounds";
    description = "Upstream Antigravity CLI (agy) workaround retirement canary runner";
  };
in
{
  inherit
    src
    package
    slimPackage
    muxE2e
    liveTest
    checkAgyWorkarounds
    ;
}
