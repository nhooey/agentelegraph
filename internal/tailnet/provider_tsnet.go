//go:build !notsnet

package tailnet

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"sync"

	"tailscale.com/client/local"
	"tailscale.com/tsnet"
)

// Available reports whether embedded tsnet support is compiled into this binary.
func Available() bool {
	return true
}

type tsnetProvider struct {
	srv *tsnet.Server

	mu sync.RWMutex
	lc *local.Client
}

func newPlatformProvider(opts resolvedProviderOptions) (TailnetProvider, error) {
	if opts.StateDir == "" {
		return nil, errors.New("tailscale.state_dir must not be empty when tailscale.enabled is true")
	}
	if err := os.MkdirAll(opts.StateDir, 0o700); err != nil {
		return nil, fmt.Errorf("create tailscale state_dir %q: %w", opts.StateDir, err)
	}
	if err := os.Chmod(opts.StateDir, 0o700); err != nil {
		return nil, fmt.Errorf("chmod 0700 tailscale state_dir %q: %w", opts.StateDir, err)
	}

	logger := opts.Logger
	srv := &tsnet.Server{
		Hostname:   opts.Hostname,
		Dir:        opts.StateDir,
		AuthKey:    opts.AuthKey,
		Ephemeral:  opts.Ephemeral,
		ControlURL: opts.ControlURL,
		UserLogf: func(format string, args ...any) {
			logger.Info(fmt.Sprintf(format, args...), "component", "tsnet")
		},
		Logf: func(format string, args ...any) {
			logger.Debug(fmt.Sprintf(format, args...), "component", "tsnet")
		},
	}

	return &tsnetProvider{srv: srv}, nil
}

func (p *tsnetProvider) Up(ctx context.Context) error {
	if _, err := p.srv.Up(ctx); err != nil {
		return fmt.Errorf("bring up tsnet server: %w", err)
	}
	lc, err := p.srv.LocalClient()
	if err != nil {
		return fmt.Errorf("acquire tsnet LocalClient: %w", err)
	}
	p.mu.Lock()
	p.lc = lc
	p.mu.Unlock()
	return nil
}

func (p *tsnetProvider) Listen(network, addr string) (net.Listener, error) {
	return p.srv.Listen(network, addr)
}

func (p *tsnetProvider) ListenTLS(network, addr string) (net.Listener, error) {
	return p.srv.ListenTLS(network, addr)
}

func (p *tsnetProvider) Dial(ctx context.Context, network, addr string) (net.Conn, error) {
	return p.srv.Dial(ctx, network, addr)
}

func (p *tsnetProvider) WhoIs(ctx context.Context, remoteAddr string) (*PeerIdentity, error) {
	p.mu.RLock()
	lc := p.lc
	p.mu.RUnlock()
	if lc == nil {
		var err error
		lc, err = p.srv.LocalClient()
		if err != nil {
			return nil, fmt.Errorf("tsnet LocalClient unavailable: %w", err)
		}
		p.mu.Lock()
		p.lc = lc
		p.mu.Unlock()
	}

	resp, err := lc.WhoIs(ctx, remoteAddr)
	if err != nil {
		return nil, err
	}
	if resp == nil || resp.Node == nil {
		return nil, errors.New("tsnet WhoIs returned empty node identity")
	}

	id := &PeerIdentity{
		NodeName:   resp.Node.ComputedName,
		DNSName:    resp.Node.Name,
		RemoteAddr: remoteAddr,
	}
	if resp.UserProfile != nil {
		id.LoginName = resp.UserProfile.LoginName
	}
	if len(resp.Node.Tags) > 0 {
		id.Tags = append([]string(nil), resp.Node.Tags...)
	}
	if len(resp.CapMap) > 0 {
		id.CapMap = make(map[string][]json.RawMessage, len(resp.CapMap))
		for capKey, rawVals := range resp.CapMap {
			vals := make([]json.RawMessage, len(rawVals))
			for i, rv := range rawVals {
				vals[i] = json.RawMessage(rv)
			}
			id.CapMap[string(capKey)] = vals
		}
	}
	return id, nil
}

func (p *tsnetProvider) CertDomains() []string {
	return p.srv.CertDomains()
}

func (p *tsnetProvider) Close() error {
	return p.srv.Close()
}
