{
  pkgs,
  goBuild,
  agentelegraph,
}:
{
  agentelegraph-go = goBuild.package;

  go-test = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-go-test";
    src = goBuild.src;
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
    src = goBuild.src;
    nativeBuildInputs = [ pkgs.go ];
    dontConfigure = true;
    dontInstall = true;
    buildPhase = ''
      export HOME="$TMPDIR"
      export GOCACHE="$TMPDIR/go-build"
      export GOPATH="$TMPDIR/gopath"
      cp -r "${goBuild.package.goModules}" vendor
      chmod -R u+w vendor
      echo "=== Conformance pass 1/2: Rust binary ==="
      AGENTELEGRAPH_BIN="${pkgs.lib.getExe agentelegraph}" \
        CGO_ENABLED=1 go test -race -mod=vendor -count=1 -v ./tests/conformance/...
      echo "=== Conformance pass 2/2: Go binary (with Rust oracle) ==="
      AGENTELEGRAPH_BIN="${pkgs.lib.getExe goBuild.package}" \
        AGENTELEGRAPH_ORACLE_BIN="${pkgs.lib.getExe agentelegraph}" \
        CGO_ENABLED=1 go test -race -mod=vendor -count=1 -v ./tests/conformance/...
      touch "$out"
    '';
  };

  go-lint = pkgs.stdenv.mkDerivation {
    name = "agentelegraph-go-lint";
    src = goBuild.src;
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
