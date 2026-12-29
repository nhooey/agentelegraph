package tailnet

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/nhooey/agentelegraph/internal/protocol"
)

var (
	// ErrUnauthorized indicates that Tailscale WhoIs peer identification failed or was unavailable.
	ErrUnauthorized = errors.New("tailnet peer identity verification failed")

	// ErrCapabilityDenied indicates that the authenticated tailnet peer lacks the required Tailscale Grants capability.
	ErrCapabilityDenied = errors.New("tailnet peer lacks required Tailscale Grants capability")
)

type peerIdentityContextKey struct{}

// ContextWithPeerIdentity returns a child context carrying id.
func ContextWithPeerIdentity(ctx context.Context, id *PeerIdentity) context.Context {
	return context.WithValue(ctx, peerIdentityContextKey{}, id)
}

// PeerIdentityFromContext extracts the authenticated PeerIdentity attached by HTTPAuthMiddleware.
func PeerIdentityFromContext(ctx context.Context) (*PeerIdentity, bool) {
	id, ok := ctx.Value(peerIdentityContextKey{}).(*PeerIdentity)
	return id, ok && id != nil
}

// Authorize inspects remoteAddr using lookup and enforces requiredCap (when non-empty)
// against the peer's Tailscale Grants PeerCapMap. All lookup errors, nil identities,
// missing remote addresses, and missing capabilities fail closed.
func Authorize(
	ctx context.Context,
	lookup WhoIsLookup,
	remoteAddr string,
	requiredCap string,
) (*PeerIdentity, error) {
	if lookup == nil {
		return nil, fmt.Errorf("%w: WhoIs lookup provider is nil", ErrUnauthorized)
	}
	trimmedAddr := strings.TrimSpace(remoteAddr)
	if trimmedAddr == "" {
		return nil, fmt.Errorf("%w: empty remote address", ErrUnauthorized)
	}
	id, err := lookup.WhoIs(ctx, trimmedAddr)
	if err != nil {
		return nil, fmt.Errorf("%w: %w", ErrUnauthorized, err)
	}
	if id == nil {
		return nil, fmt.Errorf("%w: empty WhoIs identity", ErrUnauthorized)
	}
	trimmedCap := strings.TrimSpace(requiredCap)
	if trimmedCap != "" && !id.HasCapability(trimmedCap) {
		return nil, fmt.Errorf("%w: missing capability %q", ErrCapabilityDenied, trimmedCap)
	}
	return id, nil
}

// HTTPAuthMiddleware wraps next with fail-closed Tailscale WhoIs peer inspection and
// optional Tailscale Grants (PeerCapMap) capability enforcement.
func HTTPAuthMiddleware(lookup WhoIsLookup, grantCapability string, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		id, err := Authorize(r.Context(), lookup, r.RemoteAddr, grantCapability)
		if err != nil {
			status := http.StatusUnauthorized
			msg := "tailnet peer authentication failed"
			if errors.Is(err, ErrCapabilityDenied) {
				status = http.StatusForbidden
				msg = "tailnet peer lacks required capability grant"
			}
			writeJSONError(w, status, msg)
			return
		}
		next.ServeHTTP(w, r.WithContext(ContextWithPeerIdentity(r.Context(), id)))
	})
}

func writeJSONError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	data, err := json.Marshal(protocol.NewApiErrorResponse(message))
	if err != nil {
		_, _ = w.Write([]byte(`{"error":"tailnet authorization error"}`))
		return
	}
	_, _ = w.Write(data)
}
