// Package version holds the single build-time stamped version string for agentelegraph.
package version

// Version is stamped at link time via
// `-ldflags "-X=github.com/nhooey/agentelegraph/internal/version.Version=<version>"`.
// Unstamped development builds default to "dev".
var Version = "dev"
