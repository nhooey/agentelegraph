package cli

import (
	"fmt"
	"net"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/pflag"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// ServeOverrides holds top-level and `serve` / `config` configuration override flags.
type ServeOverrides struct {
	SystemConfig   string
	Config         string
	Host           string
	Port           uint16
	PortSet        bool
	MCPPath        string
	StorageBackend string
	DBPath         string
	TTLSeconds     uint64
	TTLSet         bool
	LogLevel       string
	flags          *pflag.FlagSet
}

// AddFlags binds ServeOverrides onto fs.
func (s *ServeOverrides) AddFlags(fs *pflag.FlagSet) {
	s.flags = fs
	fs.StringVar(&s.SystemConfig, "system-config", "", "Path to an optional system YAML config file")
	fs.StringVar(&s.Config, "config", "", "Path to a sparse user YAML config file")
	fs.StringVar(&s.Host, "host", "", "Loopback host address to bind (overrides server.host)")
	fs.Uint16Var(&s.Port, "port", 0, "TCP port to bind (overrides server.port)")
	fs.StringVar(&s.MCPPath, "mcp-path", "", "HTTP mount path for the Streamable HTTP MCP endpoint")
	fs.StringVar(&s.StorageBackend, "storage-backend", "", "Storage backend alias to activate")
	fs.StringVar(&s.DBPath, "db-path", "", "SQLite database path or \":memory:\"")
	fs.Uint64Var(&s.TTLSeconds, "ttl-seconds", 0, "Session TTL in seconds")
	fs.StringVar(&s.LogLevel, "log-level", "", "Log level filter (overrides logging.level)")
}

func (s *ServeOverrides) flagChanged(name string) bool {
	return s.flags != nil && s.flags.Changed(name)
}

// ProvidedFlags returns the CLI flag names of any non-default top-level serve overrides supplied.
func (s *ServeOverrides) ProvidedFlags() []string {
	var provided []string
	for _, name := range []string{
		"system-config",
		"config",
		"host",
		"port",
		"mcp-path",
		"storage-backend",
		"db-path",
		"ttl-seconds",
		"log-level",
	} {
		if s.flagChanged(name) {
			provided = append(provided, "--"+name)
		}
	}
	return provided
}

// ToFlagOverrides converts ServeOverrides into config.FlagOverrides.
func (s *ServeOverrides) ToFlagOverrides() config.FlagOverrides {
	var out config.FlagOverrides
	if s.flagChanged("system-config") || s.SystemConfig != "" {
		v := s.SystemConfig
		out.SystemConfig = &v
	}
	if s.flagChanged("host") || s.Host != "" {
		v := s.Host
		out.Host = &v
	}
	if s.flagChanged("port") || s.PortSet {
		v := s.Port
		out.Port = &v
	}
	if s.flagChanged("mcp-path") || s.MCPPath != "" {
		v := s.MCPPath
		out.MCPPath = &v
	}
	if s.flagChanged("storage-backend") || s.StorageBackend != "" {
		v := s.StorageBackend
		out.StorageBackend = &v
	}
	if s.flagChanged("db-path") || s.DBPath != "" {
		v := s.DBPath
		out.DBPath = &v
	}
	if s.flagChanged("ttl-seconds") || s.TTLSet {
		v := s.TTLSeconds
		out.TTLSeconds = &v
	}
	if s.flagChanged("log-level") || s.LogLevel != "" {
		v := s.LogLevel
		out.LogLevel = &v
	}
	return out
}

// BrokerEndpointArgs holds shared broker endpoint flags (`--system-config`, `--config`, `--host`, `--port`).
type BrokerEndpointArgs struct {
	SystemConfig string
	Config       string
	Host         string
	Port         uint16
	flags        *pflag.FlagSet
}

// AddFlags binds BrokerEndpointArgs onto fs.
func (b *BrokerEndpointArgs) AddFlags(fs *pflag.FlagSet) {
	b.flags = fs
	fs.StringVar(&b.SystemConfig, "system-config", "", "Path to an optional system YAML config file")
	fs.StringVar(&b.Config, "config", "", "Path to a sparse user YAML config file")
	fs.StringVar(&b.Host, "host", "", "Loopback host address of the running broker (overrides server.host)")
	fs.Uint16Var(&b.Port, "port", 0, "TCP port of the running broker (overrides server.port)")
}

// ToFlagOverrides converts BrokerEndpointArgs into config.FlagOverrides.
func (b *BrokerEndpointArgs) ToFlagOverrides() config.FlagOverrides {
	var out config.FlagOverrides
	if b.SystemConfig != "" {
		v := b.SystemConfig
		out.SystemConfig = &v
	}
	if b.Host != "" {
		v := b.Host
		out.Host = &v
	}
	if b.flags != nil && b.flags.Changed("port") {
		v := b.Port
		out.Port = &v
	}
	return out
}

// ConfigPathPtr returns a pointer to Config if non-empty.
func (b *BrokerEndpointArgs) ConfigPathPtr() *string {
	if strings.TrimSpace(b.Config) == "" {
		return nil
	}
	p := b.Config
	return &p
}

// BrokerURLArgs extends BrokerEndpointArgs with `--mcp-path`.
type BrokerURLArgs struct {
	BrokerEndpointArgs
	MCPPath string
}

// AddFlags binds BrokerURLArgs onto fs.
func (b *BrokerURLArgs) AddFlags(fs *pflag.FlagSet) {
	b.BrokerEndpointArgs.AddFlags(fs)
	fs.StringVar(&b.MCPPath, "mcp-path", "", "Streamable HTTP MCP path (overrides server.mcp_path)")
}

// ToFlagOverrides converts BrokerURLArgs into config.FlagOverrides.
func (b *BrokerURLArgs) ToFlagOverrides() config.FlagOverrides {
	out := b.BrokerEndpointArgs.ToFlagOverrides()
	if b.MCPPath != "" {
		v := b.MCPPath
		out.MCPPath = &v
	}
	return out
}

// MessageFilterArgs holds shared message/query filter flags flattened across `query`, `unread`, and `messages`.
type MessageFilterArgs struct {
	To             string
	Thread         string
	Status         []string
	SenderStatus   []string
	AckState       []string
	AckExpired     bool
	AckExpiredSet  bool
	MinAge         string
	MaxAge         string
	CreatedAfter   string
	CreatedBefore  string
	Sort           string
	Limit          int
	LimitSet       bool
	NoBody         bool
	IncludeArchive bool
	NoArchive      bool
	flags          *pflag.FlagSet
}

// AddFlags binds MessageFilterArgs onto fs.
func (m *MessageFilterArgs) AddFlags(fs *pflag.FlagSet) {
	m.flags = fs
	fs.StringVar(&m.To, "to", "", "Filter messages/threads by recipient session ID or `*`/`?` glob")
	fs.StringVar(&m.Thread, "thread", "", "Filter messages/threads by thread subject or `*`/`?` glob")
	fs.StringSliceVar(&m.Status, "status", nil, "Filter by live liveness status (listening, idle, stale)")
	fs.StringSliceVar(&m.SenderStatus, "sender-status", nil, "Filter messages/threads by sender live liveness status")
	fs.StringSliceVar(&m.AckState, "ack-state", nil, "Filter messages/threads by acknowledgment state (unacked, accepted, started, finished, failed)")
	fs.BoolVar(&m.AckExpired, "ack-expired", false, "Filter messages/threads by whether their require_ack lease has expired")
	fs.StringVar(&m.MinAge, "min-age", "", "Minimum message age (seconds or human duration, e.g. 30s, 5m, 1h)")
	fs.StringVar(&m.MaxAge, "max-age", "", "Maximum message age (seconds or human duration, e.g. 30s, 5m, 1h)")
	fs.StringVar(&m.CreatedAfter, "created-after", "", "Inclusive lower bound on message creation timestamp (RFC 3339 or Unix ms)")
	fs.StringVar(&m.CreatedBefore, "created-before", "", "Inclusive upper bound on message creation timestamp (RFC 3339 or Unix ms)")
	fs.StringVar(&m.Sort, "sort", "", "Explicit deterministic sort order for returned rows")
	fs.IntVar(&m.Limit, "limit", 0, "Maximum number of rows returned (1..=1000, default 100)")
	fs.BoolVar(&m.NoBody, "no-body", false, "Omit message bodies on messages views so queries run metadata-only")
	fs.BoolVar(&m.IncludeArchive, "include-archive", false, "Include sealed monthly archive partitions in query results")
	fs.BoolVar(&m.NoArchive, "no-archive", false, "Exclude sealed monthly archive partitions from query results")
}

// EffectiveIncludeArchive resolves the tri-state --include-archive / --no-archive override.
// Returns nil when neither flag was passed so the broker's storage.archive.include_in_queries default applies.
func (m *MessageFilterArgs) EffectiveIncludeArchive(fs *pflag.FlagSet) (*bool, error) {
	if fs == nil {
		return nil, nil
	}
	incChanged := fs.Changed("include-archive")
	noChanged := fs.Changed("no-archive")
	if incChanged && noChanged {
		return nil, fmt.Errorf("--include-archive and --no-archive cannot be combined")
	}
	if incChanged {
		v := m.IncludeArchive
		return &v, nil
	}
	if noChanged && m.NoArchive {
		v := false
		return &v, nil
	}
	return nil, nil
}

// QueryAuthArgs holds shared caller credential and JSON flags flattened across `query` and `unread`.
type QueryAuthArgs struct {
	SessionID     string
	SessionSecret string
	JSON          bool
}

// AddFlags binds QueryAuthArgs onto fs (with `--secret` alias for `--session-secret`).
func (a *QueryAuthArgs) AddFlags(fs *pflag.FlagSet) {
	fs.StringVar(&a.SessionID, "session-id", "", "Caller session ID for authenticated reads and caller awareness")
	fs.StringVar(&a.SessionSecret, "session-secret", "", "Caller session_secret for authenticated reads and caller awareness")
	fs.StringVar(&a.SessionSecret, "secret", "", "Alias for --session-secret")
	_ = fs.MarkHidden("secret")
	fs.BoolVar(&a.JSON, "json", false, "Output pretty-formatted JSON from the broker")
}

// ParseDurationSeconds parses a plain whole-second integer ("30") or Go/human duration ("30s", "5m", "1h30m") into seconds.
func ParseDurationSeconds(raw, flagName string) (uint64, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return 0, fmt.Errorf("invalid %s: duration cannot be empty", flagName)
	}
	if n, err := strconv.ParseUint(trimmed, 10, 64); err == nil {
		return n, nil
	}
	// Support space-separated segments like "1h 30m" by collapsing spaces.
	compact := strings.ReplaceAll(trimmed, " ", "")
	d, err := time.ParseDuration(compact)
	if err != nil {
		return 0, fmt.Errorf("invalid %s %q: %w (expected seconds or duration like 30s, 5m, 1h)", flagName, raw, err)
	}
	if d < 0 || d%time.Second != 0 {
		return 0, fmt.Errorf("invalid %s %q: duration must be non-negative whole seconds", flagName, raw)
	}
	return uint64(d / time.Second), nil
}

// ParseTimestampMs parses an RFC 3339 timestamp or Unix millisecond integer into core.TimestampMs.
func ParseTimestampMs(raw, flagName string) (core.TimestampMs, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return core.TimestampMs{}, fmt.Errorf("invalid %s: timestamp cannot be empty", flagName)
	}
	if ms, err := strconv.ParseInt(trimmed, 10, 64); err == nil {
		ts, domErr := core.NewTimestampMs(ms)
		if domErr != nil {
			return core.TimestampMs{}, fmt.Errorf("invalid %s %q: %w", flagName, raw, domErr)
		}
		return ts, nil
	}
	t, err := time.Parse(time.RFC3339Nano, trimmed)
	if err != nil {
		return core.TimestampMs{}, fmt.Errorf("invalid %s %q: expected RFC 3339 timestamp (e.g. 2026-01-01T00:00:00Z) or Unix milliseconds", flagName, raw)
	}
	ts, domErr := core.NewTimestampMs(t.UnixMilli())
	if domErr != nil {
		return core.TimestampMs{}, fmt.Errorf("invalid %s %q: %w", flagName, raw, domErr)
	}
	return ts, nil
}

// ParseQuerySortArg parses CLI sort tokens (kebab-case or snake_case).
func ParseQuerySortArg(raw string) (query.QuerySort, error) {
	normalized := strings.ReplaceAll(strings.ToLower(strings.TrimSpace(raw)), "-", "_")
	parsed, ok := query.ParseQuerySort(normalized)
	if !ok {
		return "", fmt.Errorf("invalid --sort %q", raw)
	}
	return parsed, nil
}

// ParseSummaryGroupByArg parses CLI group-by tokens (kebab-case or snake_case).
func ParseSummaryGroupByArg(raw string) (query.SummaryGroupBy, error) {
	normalized := strings.ReplaceAll(strings.ToLower(strings.TrimSpace(raw)), "-", "_")
	parsed, ok := query.ParseSummaryGroupBy(normalized)
	if !ok {
		return "", fmt.Errorf("invalid --group-by %q", raw)
	}
	return parsed, nil
}

// ParseDeliveryStateArg parses CLI delivery state tokens (kebab-case or snake_case).
func ParseDeliveryStateArg(raw string) (core.DeliveryState, error) {
	normalized := strings.ReplaceAll(strings.ToLower(strings.TrimSpace(raw)), "-", "_")
	return core.ParseDeliveryState(normalized)
}

func isStdoutTTY() bool {
	info, err := os.Stdout.Stat()
	if err != nil {
		return false
	}
	return info.Mode()&os.ModeCharDevice != 0
}

func inAgentContextFromEnv() bool {
	for _, key := range harness.AgentContextEnvVars {
		if client.ReadNonEmptyEnv(key) != "" {
			return true
		}
	}
	return false
}

func noColorFromEnv() bool {
	_, set := os.LookupEnv("NO_COLOR")
	return set
}

// DetectCLIRenderTarget detects the appropriate RenderTarget for interactive CLI stdout.
func DetectCLIRenderTarget(mode display.PreviewMode) display.RenderTarget {
	return display.DetectRenderTarget(mode, isStdoutTTY(), inAgentContextFromEnv(), noColorFromEnv())
}

// DetectTableColor reports whether aligned terminal tables should emit ANSI color codes.
func DetectTableColor() bool {
	return display.DetectTerminalTableTarget(isStdoutTTY(), noColorFromEnv()).UsesColor()
}

func openBrokerClient(brokerArgs *BrokerEndpointArgs) (config.EffectiveConfig, *client.BrokerClient, error) {
	effective, err := config.LoadFromEnvironment(brokerArgs.ConfigPathPtr(), brokerArgs.ToFlagOverrides())
	if err != nil {
		return config.EffectiveConfig{}, nil, fmt.Errorf("config error: %w", err)
	}
	baseURL := "http://" + net.JoinHostPort(effective.Config.Server.Host, strconv.Itoa(int(effective.Config.Server.Port)))
	return effective, client.FromBaseURL(baseURL, client.DefaultClientTimeout), nil
}
