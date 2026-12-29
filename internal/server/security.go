// Package server implements the local Streamable HTTP MCP server, stdlib net/http
// REST management router, fail-closed Host/Origin security middleware, SQLite/bbolt-backed
// McpSessionManager, and RunDaemon bootstrap lifecycle.
package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/netip"
	"os"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

// MaxHTTPBodyBytes is the maximum allowed HTTP request body size across all routes, including /mcp (512 KiB).
const MaxHTTPBodyBytes int64 = 512 * 1024

// AdminTokenErrorCode classifies errors resolving server.admin_token_env / server.admin_token_file.
type AdminTokenErrorCode string

const (
	AdminTokenErrConflictingSources AdminTokenErrorCode = "conflicting_sources"
	AdminTokenErrInvalidSource      AdminTokenErrorCode = "invalid_source"
	AdminTokenErrMissingEnvVar      AdminTokenErrorCode = "missing_env_var"
	AdminTokenErrFileIO             AdminTokenErrorCode = "file_io"
	AdminTokenErrInvalidToken       AdminTokenErrorCode = "invalid_token"
)

// AdminTokenError is returned when resolving the optional operator admin token fails.
// Error messages never include raw token values.
type AdminTokenError struct {
	Code       AdminTokenErrorCode
	EnvVar     string
	Path       string
	SourceDesc string
	Cause      error
}

func (e *AdminTokenError) Error() string {
	switch e.Code {
	case AdminTokenErrConflictingSources:
		return "server must specify at most one of `admin_token_env` or `admin_token_file`"
	case AdminTokenErrInvalidSource:
		return fmt.Sprintf("invalid server admin token source: %v", e.Cause)
	case AdminTokenErrMissingEnvVar:
		return fmt.Sprintf("server.admin_token_env references missing environment variable %q", e.EnvVar)
	case AdminTokenErrFileIO:
		return fmt.Sprintf("server.admin_token_file failed to read %s: %v", e.Path, e.Cause)
	case AdminTokenErrInvalidToken:
		return fmt.Sprintf("server admin token resolved from %s is invalid: %v", e.SourceDesc, e.Cause)
	default:
		return fmt.Sprintf("server admin token resolution failed: %v", e.Cause)
	}
}

func (e *AdminTokenError) Unwrap() error {
	return e.Cause
}

// ResolveAdminTokenWith resolves the optional operator admin token configured on cfg using
// injectable environment and file readers.
func ResolveAdminTokenWith(
	cfg config.ServerConfig,
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (*core.SessionSecret, error) {
	src, err := cfg.AdminTokenSource()
	if err != nil {
		var sve *config.SecretSourceValidationError
		if errors.As(err, &sve) && sve.Code == config.SecretErrConflicting {
			return nil, &AdminTokenError{Code: AdminTokenErrConflictingSources, Cause: err}
		}
		return nil, &AdminTokenError{Code: AdminTokenErrInvalidSource, Cause: err}
	}
	if src == nil {
		return nil, nil
	}
	secret, err := src.ResolveWith(homeDir, readEnv, readFile)
	if err != nil {
		var sre *config.SecretResolveError
		if errors.As(err, &sre) {
			switch sre.Code {
			case config.SecretResolveMissingEnvVar:
				return nil, &AdminTokenError{Code: AdminTokenErrMissingEnvVar, EnvVar: sre.EnvVar, Cause: err}
			case config.SecretResolveFileIO:
				return nil, &AdminTokenError{Code: AdminTokenErrFileIO, Path: sre.Path, Cause: sre.Cause}
			case config.SecretResolveInvalidSecret:
				return nil, &AdminTokenError{Code: AdminTokenErrInvalidToken, SourceDesc: sre.SourceDesc, Cause: sre.Cause}
			}
		}
		return nil, &AdminTokenError{Code: AdminTokenErrInvalidToken, Cause: err}
	}
	return &secret, nil
}

// ResolveAdminToken resolves the optional operator admin token configured on cfg from the
// live process environment and filesystem.
func ResolveAdminToken(cfg config.ServerConfig, homeDir string) (*core.SessionSecret, error) {
	return ResolveAdminTokenWith(
		cfg,
		homeDir,
		os.LookupEnv,
		func(path string) (string, error) {
			data, err := os.ReadFile(path)
			if err != nil {
				return "", err
			}
			return string(data), nil
		},
	)
}

func appendUniqueHost(hosts []string, candidate string) []string {
	trimmed := strings.TrimSpace(candidate)
	if trimmed == "" {
		return hosts
	}
	for _, existing := range hosts {
		if strings.EqualFold(existing, trimmed) {
			return hosts
		}
	}
	return append(hosts, trimmed)
}

// BuildAllowedHosts computes the effective HTTP Host allow-list from loopback hosts,
// cfg.Host, and configured cfg.AllowedHosts, normalizing IPv6 literals to include bracketed forms.
func BuildAllowedHosts(cfg config.ServerConfig) []string {
	hosts := make([]string, 0, 6+len(cfg.AllowedHosts))
	for _, loopback := range []string{"localhost", "127.0.0.1", "::1", "[::1]"} {
		hosts = appendUniqueHost(hosts, loopback)
	}
	configuredHost := strings.TrimSpace(cfg.Host)
	if configuredHost != "" {
		hosts = appendUniqueHost(hosts, configuredHost)
		if addr, err := netip.ParseAddr(configuredHost); err == nil && addr.Is6() {
			hosts = appendUniqueHost(hosts, "["+addr.String()+"]")
		}
	}
	for _, extra := range cfg.AllowedHosts {
		trimmed := strings.TrimSpace(extra)
		hosts = appendUniqueHost(hosts, trimmed)
		if addr, err := netip.ParseAddr(trimmed); err == nil && addr.Is6() {
			hosts = appendUniqueHost(hosts, "["+addr.String()+"]")
		}
	}
	return hosts
}

// SplitHostAndPort splits a Host header value or URI authority into (bareHost, optionalPort, ok).
// Handles IPv6 bracketed forms like `[::1]:7337` and `[::1]` as well as unbracketed IPv6 literals
// from config, failing closed (ok=false) on trailing garbage or invalid ports.
func SplitHostAndPort(raw string) (string, *uint16, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil, false
	}
	if afterOpen, ok := strings.CutPrefix(trimmed, "["); ok {
		closeIdx := strings.IndexByte(afterOpen, ']')
		if closeIdx <= 0 {
			return "", nil, false
		}
		host := afterOpen[:closeIdx]
		rest := afterOpen[closeIdx+1:]
		if rest == "" {
			return host, nil, true
		}
		portStr, ok := strings.CutPrefix(rest, ":")
		if !ok || portStr == "" || !allASCIIDigits(portStr) {
			return "", nil, false
		}
		p, err := strconv.ParseUint(portStr, 10, 16)
		if err != nil {
			return "", nil, false
		}
		port := uint16(p)
		return host, &port, true
	}
	if strings.ContainsAny(trimmed, "[]") {
		return "", nil, false
	}
	colonCount := strings.Count(trimmed, ":")
	switch colonCount {
	case 0:
		return trimmed, nil, true
	case 1:
		host, portStr, ok := strings.Cut(trimmed, ":")
		if !ok || host == "" || portStr == "" || !allASCIIDigits(portStr) {
			return "", nil, false
		}
		p, err := strconv.ParseUint(portStr, 10, 16)
		if err != nil {
			return "", nil, false
		}
		port := uint16(p)
		return host, &port, true
	default:
		// Unbracketed IPv6 literal (e.g. `::1` in config without port).
		addr, err := netip.ParseAddr(trimmed)
		if err != nil || !addr.Is6() {
			return "", nil, false
		}
		return trimmed, nil, true
	}
}

func allASCIIDigits(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return false
		}
	}
	return true
}

// HostIsAllowed reports whether rawHost matches an entry in allowedHosts.
func HostIsAllowed(rawHost string, allowedHosts []string) bool {
	reqHost, reqPort, ok := SplitHostAndPort(rawHost)
	if !ok {
		return false
	}
	for _, allowed := range allowedHosts {
		allowedHost, allowedPort, ok := SplitHostAndPort(allowed)
		if !ok {
			continue
		}
		if !strings.EqualFold(reqHost, allowedHost) {
			continue
		}
		if allowedPort != nil {
			if reqPort != nil && *reqPort == *allowedPort {
				return true
			}
			continue
		}
		return true
	}
	return false
}

// OriginIsAllowed reports whether rawOrigin is empty or matches an entry in allowedOrigins.
func OriginIsAllowed(rawOrigin string, allowedOrigins []string) bool {
	trimmed := strings.TrimSpace(rawOrigin)
	if trimmed == "" {
		return true
	}
	for _, allowed := range allowedOrigins {
		if strings.EqualFold(allowed, trimmed) {
			return true
		}
	}
	return false
}

// SecurityMiddleware enforces fail-closed Host and Origin validation across all routes.
func SecurityMiddleware(allowedHosts, allowedOrigins []string, next http.Handler) http.Handler {
	hostsCopy := make([]string, len(allowedHosts))
	copy(hostsCopy, allowedHosts)
	originsCopy := make([]string, len(allowedOrigins))
	copy(originsCopy, allowedOrigins)

	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hostHeaders := r.Header.Values("Host")
		if len(hostHeaders) > 1 {
			writeAPIError(w, http.StatusForbidden, "duplicate Host headers are not allowed")
			return
		}
		hostValue := r.Host
		if hostValue == "" && len(hostHeaders) == 1 {
			hostValue = hostHeaders[0]
		}
		if hostValue == "" && r.URL != nil {
			hostValue = r.URL.Host
		}
		if hostValue == "" {
			writeAPIError(w, http.StatusForbidden, "missing Host header")
			return
		}
		if !HostIsAllowed(hostValue, hostsCopy) {
			writeAPIError(w, http.StatusForbidden, fmt.Sprintf("disallowed Host: %s", hostValue))
			return
		}

		for _, rawOrigin := range r.Header.Values("Origin") {
			if !OriginIsAllowed(rawOrigin, originsCopy) {
				writeAPIError(w, http.StatusForbidden, fmt.Sprintf("disallowed Origin: %s", strings.TrimSpace(rawOrigin)))
				return
			}
		}

		next.ServeHTTP(w, r)
	})
}

// BodyLimitMiddleware wraps r.Body with http.MaxBytesReader enforcing maxBytes on every request.
func BodyLimitMiddleware(maxBytes int64, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Body != nil && maxBytes > 0 {
			r.Body = http.MaxBytesReader(w, r.Body, maxBytes)
		}
		next.ServeHTTP(w, r)
	})
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	data, err := json.Marshal(payload)
	if err != nil {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = w.Write([]byte(`{"error":"failed to encode response"}`))
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_, _ = w.Write(data)
}

func writeAPIError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, protocol.NewApiErrorResponse(message))
}
