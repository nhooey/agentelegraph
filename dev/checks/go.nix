{
  pkgs,
  goBuild,
  agentelegraph,
}:
{
  go-test = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-go-test";
    src = goBuild.checkSrc;
    nativeBuildInputs = [ pkgs.go ];
    dontConfigure = true;
    dontInstall = true;
    buildPhase = ''
      export HOME="$TMPDIR"
      export GOCACHE="$TMPDIR/go-build"
      export GOPATH="$TMPDIR/gopath"
      cp -r "${goBuild.package.goModules}" vendor
      chmod -R u+w vendor
      CGO_ENABLED=1 go test -race -mod=vendor ./...
      CGO_ENABLED=1 go test -tags notsnet -race -mod=vendor ./internal/tailnet/...
      touch "$out"
    '';
  };

  go-conformance = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-go-conformance";
    src = goBuild.checkSrc;
    nativeBuildInputs = [ pkgs.go ];
    dontConfigure = true;
    dontInstall = true;
    buildPhase = ''
      export HOME="$TMPDIR"
      export GOCACHE="$TMPDIR/go-build"
      export GOPATH="$TMPDIR/gopath"
      cp -r "${goBuild.package.goModules}" vendor
      chmod -R u+w vendor
      AGENTELEGRAPH_BIN="${pkgs.lib.getExe agentelegraph}" \
        CGO_ENABLED=1 go test -race -mod=vendor -count=1 -v ./tests/conformance/...
      touch "$out"
    '';
  };

  go-lint = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-go-lint";
    src = goBuild.checkSrc;
    nativeBuildInputs = [
      pkgs.go
      pkgs.golangci-lint
    ];
    dontConfigure = true;
    dontInstall = true;
    buildPhase = ''
      export HOME="$TMPDIR"
      export GOCACHE="$TMPDIR/go-build"
      export GOPATH="$TMPDIR/gopath"
      export GOLANGCI_LINT_CACHE="$TMPDIR/golangci-lint"
      export GOFLAGS="-mod=vendor"
      cp -r "${goBuild.package.goModules}" vendor
      chmod -R u+w vendor
      golangci-lint run --config .golangci.yml ./...
      touch "$out"
    '';
  };
}
