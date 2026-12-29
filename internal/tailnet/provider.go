// Package tailnet isolates opt-in embedded tailscale.com/tsnet networking behind
// a build-tagged TailnetProvider seam, fail-closed WhoIs/PeerCapMap authorization,
// and bounded 127.0.0.1:0 loopback TCP splice bridges for embedded NATS Leaf Nodes.
package tailnet

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/config"
)

// ErrTsnetDisabled is returned when tailscale.enabled is true in a binary compiled
// with `-tags notsnet`.
var ErrTsnetDisabled = errors.New("embedded tsnet support is disabled in this build (compiled with -tags notsnet); rebuild without -tags notsnet or set tailscale.enabled: false")

// PeerIdentity is the transport-independent projection of a Tailscale LocalClient.WhoIs lookup.
type PeerIdentity struct {
	NodeName   string
	DNSName    string
	LoginName  string
	RemoteAddr string
	Tags       []string
	CapMap     map[string][]json.RawMessage
}

// HasCapability reports whether the peer holds capName in its Tailscale Grants PeerCapMap.
// Matches tailcfg.PeerCapMap.HasCapability semantics: presence of the key (even with a nil
// or empty slice of values) grants the capability.
func (p PeerIdentity) HasCapability(capName string) bool {
	if capName == "" || len(p.CapMap) == 0 {
		return false
	}
	_, ok := p.CapMap[capName]
	return ok
}

// WhoIsLookup resolves a tailnet peer's identity and Grants capabilities from a remote address.
type WhoIsLookup interface {
	WhoIs(ctx context.Context, remoteAddr string) (*PeerIdentity, error)
}

// TailnetProvider abstracts an embedded userspace Tailscale node (tsnet.Server) so
// core server and bridge logic remain testable and compilable with `-tags notsnet`.
type TailnetProvider interface {
	WhoIsLookup
	Up(ctx context.Context) error
	Listen(network, addr string) (net.Listener, error)
	ListenTLS(network, addr string) (net.Listener, error)
	Dial(ctx context.Context, network, addr string) (net.Conn, error)
	CertDomains() []string
	Close() error
}

// ProviderOptions configures NewProvider.
type ProviderOptions struct {
	Config   config.TailscaleConfig
	HomeDir  string
	Logger   *slog.Logger
	ReadEnv  func(string) (string, bool)
	ReadFile func(string) (string, error)
}

type resolvedProviderOptions struct {
	Hostname   string
	StateDir   string
	AuthKey    string
	Ephemeral  bool
	ControlURL string
	Logger     *slog.Logger
}

// NewProvider initializes a TailnetProvider when opts.Config.Enabled is true.
// When opts.Config.Enabled is false, NewProvider returns (nil, nil) immediately
// with zero Tailscale initialization, zero state directory creation, and zero network contact.
func NewProvider(opts ProviderOptions) (TailnetProvider, error) {
	if !opts.Config.Enabled {
		return nil, nil
	}

	logger := opts.Logger
	if logger == nil {
		logger = slog.Default()
	}

	homeDir := opts.HomeDir
	if homeDir == "" {
		homeDir, _ = os.UserHomeDir()
	}

	authKey, err := ResolveAuthKeyWith(opts.Config, homeDir, opts.ReadEnv, opts.ReadFile)
	if err != nil {
		return nil, err
	}

	controlURL := ""
	if opts.Config.ControlURL != nil {
		controlURL = strings.TrimSpace(*opts.Config.ControlURL)
	}

	resolved := resolvedProviderOptions{
		Hostname:   strings.TrimSpace(opts.Config.Hostname),
		StateDir:   config.ExpandTildePath(strings.TrimSpace(opts.Config.StateDir), homeDir),
		AuthKey:    authKey,
		Ephemeral:  opts.Config.Ephemeral,
		ControlURL: controlURL,
		Logger:     logger,
	}

	return newPlatformProvider(resolved)
}

// ResolveAuthKeyWith resolves the optional tailscale auth key from auth_key_env or auth_key_file
// using injectable environment and file readers. Returns empty string when neither is configured.
// Error messages never include raw secret values.
func ResolveAuthKeyWith(
	cfg config.TailscaleConfig,
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (string, error) {
	src, err := cfg.AuthKeySource()
	if err != nil {
		return "", fmt.Errorf("invalid tailscale auth key source: %w", err)
	}
	if src == nil {
		return "", nil
	}
	if readEnv == nil {
		readEnv = os.LookupEnv
	}
	if readFile == nil {
		readFile = func(path string) (string, error) {
			data, readErr := os.ReadFile(path)
			if readErr != nil {
				return "", readErr
			}
			return string(data), nil
		}
	}
	secret, err := src.ResolveWith(homeDir, readEnv, readFile)
	if err != nil {
		return "", fmt.Errorf("resolve tailscale auth key: %w", err)
	}
	return secret.Expose(), nil
}
