//go:build !notsnet

package tailnet

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
)

func TestTsnetBuildTagAvailableAndOfflineInit(t *testing.T) {
	t.Parallel()

	if !Available() {
		t.Fatal("expected Available() == true in default (!notsnet) build")
	}

	stateDir := filepath.Join(t.TempDir(), "tsnet-state")
	provider, err := NewProvider(ProviderOptions{
		Config: config.TailscaleConfig{
			Enabled:  true,
			Hostname: "agentelegraph-test",
			StateDir: stateDir,
		},
	})
	if err != nil {
		t.Fatalf("NewProvider(enabled=true) failed: %v", err)
	}
	if provider == nil {
		t.Fatal("expected non-nil TailnetProvider")
	}
	info, err := os.Stat(stateDir)
	if err != nil {
		t.Fatalf("expected stateDir to be created: %v", err)
	}
	if perm := info.Mode().Perm(); perm != 0o700 {
		t.Fatalf("expected stateDir mode 0700, got %04o", perm)
	}
	if err := provider.Close(); err != nil {
		t.Fatalf("provider.Close() failed: %v", err)
	}
}
