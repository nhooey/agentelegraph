{
  pkgs,
  lib,
}:
let
  buildFileset = lib.fileset.unions [
    ../go.mod
    ../go.sum
    ../assets.go
    ../cmd
    ../internal
    ../config/defaults.yaml
    ../config/schema.yaml
    ../schemas
    ../skills/agentelegraph/SKILL.md
    (lib.fileset.difference ../plugins ../plugins/opencode/agentelegraph.test.ts)
    ../nix/modules/launchd-agent.plist.in
  ];

  buildSrc = lib.fileset.toSource {
    root = ./..;
    fileset = buildFileset;
  };

  checkSrc = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      buildFileset
      ../.golangci.yml
      ../plugins
      ../tests/conformance
      ../tests/fixtures/launch
    ];
  };

  version = "0.7.0";
  vendorHash = "sha256-hz45eOIxoxXdhAL8DylQaijoIYSOrd/TLNkw42/PtYs=";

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
        vendorHash
        tags
        ;
      src = buildSrc;
      subPackages = [ subPackage ];
      env.CGO_ENABLED = 0;
      flags = [ "-trimpath" ];
      ldflags = [
        "-s"
        "-w"
        "-X=github.com/nhooey/agentelegraph/internal/version.Version=${version}"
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

  checkAgyWorkaroundsApp = pkgs.writeShellApplication {
    name = "check-agy-workarounds";
    runtimeInputs = [
      checkAgyWorkarounds
      pkgs.git
      pkgs.tmux
    ];
    text = ''
      exec check-agy-workarounds "$@"
    '';
  };
in
{
  inherit
    buildSrc
    checkSrc
    tsOmitTags
    version
    package
    slimPackage
    muxE2e
    liveTest
    checkAgyWorkarounds
    checkAgyWorkaroundsApp
    ;
}
