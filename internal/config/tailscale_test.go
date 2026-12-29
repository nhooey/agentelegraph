package config

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func loadTailscaleFixture(t *testing.T, name string) *NamedYAML {
	t.Helper()
	path := filepath.Join("testdata", "tailscale", name)
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read fixture %s: %v", path, err)
	}
	return &NamedYAML{
		Label: path,
		YAML:  string(data),
	}
}

func TestTailscaleConfigDefaultsAndValidation(t *testing.T) {
	t.Parallel()

	t.Run("shipped defaults disable tailscale", func(t *testing.T) {
		eff, err := LoadShippedDefaults()
		if err != nil {
			t.Fatalf("LoadShippedDefaults failed: %v", err)
		}
		ts := eff.Config.Tailscale
		if ts.Enabled {
			t.Fatal("expected tailscale.enabled to default to false")
		}
		if ts.Hostname != "agentelegraph" {
			t.Fatalf("got hostname %q, want agentelegraph", ts.Hostname)
		}
		if ts.StateDir != "~/.local/share/agentelegraph/tsnet" {
			t.Fatalf("got state_dir %q", ts.StateDir)
		}
		if ts.AuthKeyEnv != nil || ts.AuthKeyFile != nil {
			t.Fatal("expected auth_key_env and auth_key_file to default to nil")
		}
		if ts.Ephemeral || ts.ServeHTTP || ts.ServeTLS {
			t.Fatal("expected ephemeral/serve_http/serve_tls to default to false")
		}
		if ts.ControlURL != nil || ts.GrantCapability != nil {
			t.Fatal("expected control_url and grant_capability to default to nil")
		}
	})

	t.Run("valid tailscale overlay with auth_key_env and grant_capability", func(t *testing.T) {
		eff, err := LoadConfig(loadTailscaleFixture(t, "valid-overlay.yaml"), nil, FlagOverrides{})
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		src, err := eff.Config.Tailscale.AuthKeySource()
		if err != nil || src == nil || src.Kind() != SecretSourceEnv {
			t.Fatalf("unexpected AuthKeySource: src=%v err=%v", src, err)
		}
	})

	t.Run("inline auth_key rejected by schema", func(t *testing.T) {
		_, err := LoadConfig(loadTailscaleFixture(t, "inline-auth-key.yaml"), nil, FlagOverrides{})
		if err == nil {
			t.Fatal("expected inline tailscale.auth_key to be rejected")
		}
	})

	t.Run("mutually exclusive auth_key_env and auth_key_file rejected", func(t *testing.T) {
		_, err := LoadConfig(loadTailscaleFixture(t, "conflicting-auth-key.yaml"), nil, FlagOverrides{})
		if err == nil || !strings.Contains(err.Error(), "auth_key_env") {
			t.Fatalf("expected conflicting auth_key_env/auth_key_file error, got %v", err)
		}
	})

	t.Run("control_url with embedded credentials rejected", func(t *testing.T) {
		_, err := LoadConfig(loadTailscaleFixture(t, "control-url-credentials.yaml"), nil, FlagOverrides{})
		if err == nil || strings.Contains(err.Error(), "supersecret123") {
			t.Fatalf("expected redacted control_url error, got %v", err)
		}
	})

	t.Run("grant_capability with whitespace rejected", func(t *testing.T) {
		_, err := LoadConfig(loadTailscaleFixture(t, "invalid-grant-capability.yaml"), nil, FlagOverrides{})
		if err == nil || !strings.Contains(err.Error(), "grant_capability") {
			t.Fatalf("expected grant_capability validation error, got %v", err)
		}
	})
}
