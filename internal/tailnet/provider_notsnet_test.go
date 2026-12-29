//go:build notsnet

package tailnet

import (
	"errors"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
)

func TestNoTsnetBuildTagReturnsClearErrorWhenEnabled(t *testing.T) {
	t.Parallel()

	if Available() {
		t.Fatal("expected Available() == false in -tags notsnet build")
	}

	provider, err := NewProvider(ProviderOptions{
		Config: config.TailscaleConfig{
			Enabled:  true,
			Hostname: "agentelegraph",
			StateDir: t.TempDir(),
		},
	})
	if !errors.Is(err, ErrTsnetDisabled) {
		t.Fatalf("expected ErrTsnetDisabled, got provider=%v err=%v", provider, err)
	}
	if provider != nil {
		t.Fatalf("expected nil provider on error, got %T", provider)
	}
}
