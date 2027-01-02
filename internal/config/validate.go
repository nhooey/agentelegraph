package config

import (
	"errors"
	"fmt"
	"net"
	"net/netip"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/nhooey/agentelegraph/internal/core"
)

var reservedMCPPathPrefixes = []string{
	"healthz",
	"query",
	"sessions",
	"messages",
	"waiters",
	"federation",
}

// ValidateConfig enforces semantic configuration invariants beyond Draft 2020-12 JSON Schema.
func ValidateConfig(cfg AppConfig) error {
	if _, err := netip.ParseAddr(cfg.Server.Host); err != nil {
		return &ConfigError{
			Key:    "server.host",
			Value:  cfg.Server.Host,
			Reason: "must be a valid IPv4 or IPv6 address",
			Cause:  err,
		}
	}
	if cfg.Server.Port == 0 {
		return invalidValue("server.port", "0", "must be in 1..=65535")
	}
	if err := validateMCPPath(cfg.Server.MCPPath); err != nil {
		return err
	}
	if err := validateServerSecurityConfig(cfg.Server); err != nil {
		return err
	}
	if err := validateStorageExtensions(cfg.Storage); err != nil {
		return err
	}
	if err := validateUint64Bounds([]uint64Bound{
		{key: "sessions.ttl_seconds", val: cfg.Sessions.TTLSeconds, min: 1, max: MaxDurationSeconds},
		{key: "sessions.max_wait_seconds", val: cfg.Sessions.MaxWaitSeconds, max: MaxDurationSeconds},
		{key: "messages.default_ack_timeout_seconds", val: cfg.Messages.DefaultAckTimeoutSeconds, min: 1, max: core.MaxAckTimeoutSeconds},
		{key: "messages.default_unread_alert_after_seconds", val: cfg.Messages.DefaultUnreadAlertAfterSeconds, max: MaxDurationSeconds},
		{key: "messages.unread_alert_poll_interval_ms", val: cfg.Messages.UnreadAlertPollIntervalMs, min: MinUnreadAlertPollIntervalMs, max: MaxDurationMillis},
		{key: "display.outbound_unread_min_age_seconds", val: cfg.Display.OutboundUnreadMinAgeSeconds, max: MaxDurationSeconds},
		{key: "display.outbound_unread_max_items", val: uint64(cfg.Display.OutboundUnreadMaxItems), min: 1, max: uint64(MaxInt32Count)},
		{key: "proxy.reconnect_timeout_seconds", val: cfg.Proxy.ReconnectTimeoutSeconds, min: 1, max: MaxDurationSeconds},
		{key: "proxy.initial_backoff_ms", val: cfg.Proxy.InitialBackoffMs, min: 1, max: MaxDurationMillis},
		{key: "proxy.max_backoff_ms", val: cfg.Proxy.MaxBackoffMs, min: 1, max: MaxDurationMillis},
	}); err != nil {
		return err
	}
	if err := validateStaticIdentities(cfg.Sessions.Identities); err != nil {
		return err
	}
	if cfg.Messages.MaxDeliveryAttempts == 0 {
		return invalidValue("messages.max_delivery_attempts", "0", "must be >= 1")
	}
	displayPrefixes := [][2]string{
		{"display.register_prefix", cfg.Display.RegisterPrefix},
		{"display.inbound_prefix", cfg.Display.InboundPrefix},
		{"display.outbound_prefix", cfg.Display.OutboundPrefix},
		{"display.sessions_prefix", cfg.Display.SessionsPrefix},
		{"display.unread_alert_prefix", cfg.Display.UnreadAlertPrefix},
	}
	for _, pair := range displayPrefixes {
		if strings.TrimSpace(pair[1]) == "" {
			return invalidValue(pair[0], pair[1], "must not be empty")
		}
	}
	if (cfg.Display.UnderlineHeaders || cfg.Display.FrameBody) && utf8.RuneCountInString(cfg.Display.UnderlineChar) != 1 {
		return invalidValue(
			"display.underline_char",
			cfg.Display.UnderlineChar,
			"must be a single character when display.underline_headers or display.frame_body is true",
		)
	}
	if cfg.Display.RuleMaxWidth < 20 {
		return invalidValue("display.rule_max_width", fmt.Sprintf("%d", cfg.Display.RuleMaxWidth), "must be >= 20")
	}
	if cfg.Display.RuleFallbackWidth < 20 {
		return invalidValue("display.rule_fallback_width", fmt.Sprintf("%d", cfg.Display.RuleFallbackWidth), "must be >= 20")
	}
	if cfg.Proxy.MaxBackoffMs < cfg.Proxy.InitialBackoffMs {
		return invalidValue(
			"proxy.max_backoff_ms",
			fmt.Sprintf("%d", cfg.Proxy.MaxBackoffMs),
			"must be >= proxy.initial_backoff_ms",
		)
	}
	if err := validateMultiplexerConfig(cfg.Multiplexer); err != nil {
		return err
	}
	if err := validatePolicyConfig(cfg.Policy); err != nil {
		return err
	}
	if err := validateFederationConfig(cfg.Node, cfg.Federation); err != nil {
		return err
	}
	if err := validateEventLogConfig(cfg.EventLog); err != nil {
		return err
	}
	return validateTailscaleConfig(cfg.Tailscale)
}

func validateMCPPath(mcpPath string) error {
	if !strings.HasPrefix(mcpPath, "/") || len(mcpPath) < 2 {
		return invalidValue("server.mcp_path", mcpPath, `must start with "/" and be non-empty`)
	}
	if strings.HasSuffix(mcpPath, "/") {
		return invalidValue("server.mcp_path", mcpPath, `must not end with "/"`)
	}
	segments := strings.Split(mcpPath[1:], "/")
	for _, seg := range segments {
		if seg == "" {
			return invalidValue("server.mcp_path", mcpPath, "must not contain empty path segments")
		}
		if seg == "." || seg == ".." {
			return invalidValue("server.mcp_path", mcpPath, "must not contain relative dot path segments")
		}
		for i := 0; i < len(seg); i++ {
			b := seg[i]
			ok := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '-' || b == '_' || b == '.'
			if !ok {
				return invalidValue("server.mcp_path", mcpPath, "path segments must contain only ASCII alphanumeric characters, '-', '_', or '.'")
			}
		}
	}
	first := segments[0]
	for _, reserved := range reservedMCPPathPrefixes {
		if strings.EqualFold(reserved, first) {
			return invalidValue("server.mcp_path", mcpPath, fmt.Sprintf(`must not conflict with reserved broker route prefix "/%s"`, first))
		}
	}
	return nil
}

func validateServerSecurityConfig(server ServerConfig) error {
	for idx, host := range server.AllowedHosts {
		if err := validateNonEmptyToken(fmt.Sprintf("server.allowed_hosts[%d]", idx), host); err != nil {
			return err
		}
	}
	for idx, origin := range server.AllowedOrigins {
		key := fmt.Sprintf("server.allowed_origins[%d]", idx)
		if err := validateNonEmptyToken(key, origin); err != nil {
			return err
		}
		rest, hasHTTP := strings.CutPrefix(origin, "http://")
		if !hasHTTP {
			var hasHTTPS bool
			rest, hasHTTPS = strings.CutPrefix(origin, "https://")
			if !hasHTTPS {
				return invalidValue(key, origin, "must be an http:// or https:// origin without a path, query, or fragment")
			}
		}
		if rest == "" || strings.ContainsAny(rest, "/?#") {
			return invalidValue(key, origin, "must be an http:// or https:// origin without a path, query, or fragment")
		}
	}
	return validateSecretSourcePair(
		"server",
		"admin_token_env + admin_token_file",
		"admin_token_env",
		"admin_token_file",
		false,
		server.AdminTokenEnv,
		server.AdminTokenFile,
	)
}

type secretErrTarget int

const (
	secretTargetParent secretErrTarget = iota
	secretTargetEnv
	secretTargetFile
)

var secretErrTargets = map[SecretSourceValidationCode]secretErrTarget{
	SecretErrEmptyEnvVar:       secretTargetEnv,
	SecretErrNulInEnvVar:       secretTargetEnv,
	SecretErrInvalidEnvVarName: secretTargetEnv,
	SecretErrEmptyFilePath:     secretTargetFile,
	SecretErrNulInFilePath:     secretTargetFile,
}

func validateSecretSourcePair(parentKey, parentValue, envField, fileField string, required bool, envVar, filePath *string) error {
	var err error
	if required {
		_, err = SecretSourceFromRequiredPair(envVar, filePath)
	} else {
		_, err = SecretSourceFromOptionalPair(envVar, filePath)
	}
	if err == nil {
		return nil
	}
	var verr *SecretSourceValidationError
	if !errors.As(err, &verr) {
		return invalidValue(parentKey, parentValue, err.Error())
	}
	switch secretErrTargets[verr.Code] {
	case secretTargetEnv:
		return invalidValue(parentKey+"."+envField, verr.Value, verr.Message)
	case secretTargetFile:
		return invalidValue(parentKey+"."+fileField, verr.Value, verr.Message)
	default:
		switch verr.Code {
		case SecretErrMissing:
			return invalidValue(parentKey, parentValue, fmt.Sprintf("must specify exactly one of `%s` or `%s`", envField, fileField))
		case SecretErrConflicting:
			quant := "at most"
			if required {
				quant = "only"
			}
			return invalidValue(parentKey, parentValue, fmt.Sprintf("must specify %s one of `%s` or `%s`, not both", quant, envField, fileField))
		default:
			return invalidValue(parentKey, parentValue, verr.Message)
		}
	}
}

func validateStaticIdentities(identities map[string]StaticIdentityConfig) error {
	keys := sortedKeys(identities)
	for _, rawID := range keys {
		identity := identities[rawID]
		prefix := "sessions.identities." + rawID
		parsed, err := core.ParseSessionId(rawID)
		if err != nil {
			return invalidValue(prefix, rawID, err.Error())
		}
		if parsed.String() != rawID {
			return invalidValue(prefix, rawID, "session_id key must not have leading or trailing whitespace")
		}
		if parsed.String() == core.BrokerSystemSessionID {
			return invalidValue(prefix, rawID, fmt.Sprintf("session ID %q is reserved for broker system notifications", core.BrokerSystemSessionID))
		}
		if err := validateSecretSourcePair(prefix, rawID, "secret_env", "secret_file", true, identity.SecretEnv, identity.SecretFile); err != nil {
			return err
		}
		for idx, role := range identity.Roles {
			if err := core.ValidateRoleName(role); err != nil {
				return invalidValue(fmt.Sprintf("%s.roles[%d]", prefix, idx), role, err.Error())
			}
		}
		if err := validateIdentityWakeFields(prefix, identity); err != nil {
			return err
		}
	}
	return nil
}

func validateIdentityWakeFields(prefix string, identity StaticIdentityConfig) error {
	if len(identity.WakeCommand) > 0 && strings.TrimSpace(identity.WakeCommand[0]) == "" {
		return invalidValue(prefix+".wake_command[0]", identity.WakeCommand[0], "must not be empty or whitespace-only")
	}
	for idx, arg := range identity.WakeCommand {
		if strings.ContainsRune(arg, 0) {
			return invalidValue(fmt.Sprintf("%s.wake_command[%d]", prefix, idx), strings.ReplaceAll(arg, "\x00", `\0`), "must not contain NUL bytes")
		}
	}
	if err := validateUint64Bounds([]uint64Bound{
		{key: prefix + ".wake_cooldown_seconds", val: identity.EffectiveWakeCooldownSeconds(), min: 1, max: MaxWakeCooldownSeconds},
		{key: prefix + ".wake_timeout_seconds", val: identity.EffectiveWakeTimeoutSeconds(), min: 1, max: MaxWakeTimeoutSeconds},
	}); err != nil {
		return err
	}
	if identity.WakeWorkingDir != nil {
		if err := validateNonEmptyPath(prefix+".wake_working_dir", *identity.WakeWorkingDir); err != nil {
			return err
		}
	}
	return nil
}

func validateMultiplexerConfig(mux MultiplexerConfig) error {
	switch mux.Fallback {
	case MultiplexerFallbackOsc2, MultiplexerFallbackNone:
		return nil
	default:
		return invalidValue("multiplexer.fallback", string(mux.Fallback), `must be "osc2" or "none"`)
	}
}

func validatePolicyConfig(policy core.PolicyConfig) error {
	for idx, grant := range policy.Grants {
		prefix := fmt.Sprintf("policy.grants[%d]", idx)
		if len(grant.From) == 0 {
			return invalidValue(prefix+".from", "[]", "must contain at least one sender selector")
		}
		if len(grant.To) == 0 {
			return invalidValue(prefix+".to", "[]", "must contain at least one recipient selector")
		}
		for i, sel := range grant.From {
			if err := core.ValidatePolicySelector(sel); err != nil {
				return invalidValue(fmt.Sprintf("%s.from[%d]", prefix, i), sel, err.Error())
			}
		}
		for i, sel := range grant.To {
			if err := core.ValidatePolicySelector(sel); err != nil {
				return invalidValue(fmt.Sprintf("%s.to[%d]", prefix, i), sel, err.Error())
			}
		}
	}
	return nil
}

func validateFederationConfig(node NodeConfig, fed FederationConfig) error {
	var localNode *core.NodeId
	if node.ID != nil {
		parsed, err := core.ParseNodeId(*node.ID)
		if err != nil {
			return invalidValue("node.id", *node.ID, err.Error())
		}
		localNode = &parsed
	}
	if (fed.Mode == FederationModePeer || fed.Mode == FederationModeRelay) && localNode == nil {
		return invalidValue("node.id", "null", fmt.Sprintf("must be set to a valid node_id when federation.mode is %q", fed.Mode))
	}

	if err := validateFederationNATSConfig(fed.NATS); err != nil {
		return err
	}

	for _, rawPeerID := range sortedKeys(fed.Peers) {
		peer := fed.Peers[rawPeerID]
		prefix := "federation.peers." + rawPeerID
		peerID, err := core.ParseNodeId(rawPeerID)
		if err != nil {
			return invalidValue(prefix, rawPeerID, err.Error())
		}
		if localNode != nil && *localNode == peerID {
			return invalidValue(prefix, rawPeerID, "peer node_id must not equal local node.id")
		}
		if err := ValidatePeerLeafURL(prefix+".leaf_url", peer.LeafURL); err != nil {
			return err
		}
		if err := validateSecretSourcePair(prefix, rawPeerID, "secret_env", "secret_file", true, peer.SecretEnv, peer.SecretFile); err != nil {
			return err
		}
		if !peer.TrustedRelay && len(peer.RelayForNodes) > 0 {
			return invalidValue(prefix+".relay_for_nodes", strings.Join(peer.RelayForNodes, ", "), "relay_for_nodes is only allowed when trusted_relay is true")
		}
		for idx, originNode := range peer.RelayForNodes {
			if _, err := core.ParseNodeId(originNode); err != nil {
				return invalidValue(fmt.Sprintf("%s.relay_for_nodes[%d]", prefix, idx), originNode, err.Error())
			}
		}
		if peer.Via != nil {
			if err := validateRelayAlias(fed, localNode, rawPeerID, prefix+".via", *peer.Via); err != nil {
				return err
			}
		}
	}

	if fed.DefaultRelay != nil {
		if err := validateRelayAlias(fed, localNode, "", "federation.default_relay", *fed.DefaultRelay); err != nil {
			return err
		}
	}
	return nil
}

func validateEventLogConfig(el EventLogConfig) error {
	switch el.Durability {
	case EventLogDurabilityBestEffort, EventLogDurabilitySyncFile:
	default:
		return invalidValue("event_log.durability", string(el.Durability), `must be "best_effort" or "sync_file"`)
	}
	if err := validateNonEmptyPath("event_log.sinks.file.path", el.Sinks.File.Path); err != nil {
		return err
	}
	stream := el.Sinks.NATS.Stream
	if strings.TrimSpace(stream) == "" {
		return invalidValue("event_log.sinks.nats.stream", stream, "must not be empty")
	}
	for i := 0; i < len(stream); i++ {
		b := stream[i]
		ok := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '-' || b == '_'
		if !ok {
			return invalidValue("event_log.sinks.nats.stream", stream, "must contain only ASCII alphanumeric characters, '-', or '_'")
		}
	}
	return validateUint64Bounds([]uint64Bound{
		{key: "event_log.sinks.file.max_size_mb", val: el.Sinks.File.MaxSizeMB, min: 1, max: MaxFileSinkSizeMB},
		{key: "event_log.sinks.file.max_backups", val: uint64(el.Sinks.File.MaxBackups), max: uint64(MaxInt32Count)},
		{key: "event_log.sinks.file.max_age_days", val: uint64(el.Sinks.File.MaxAgeDays), max: uint64(MaxFileSinkAgeDays)},
		{key: "event_log.sinks.nats.max_age_hours", val: el.Sinks.NATS.MaxAgeHours, min: 1, max: MaxDurationHours},
		{key: "event_log.sinks.nats.max_bytes", val: el.Sinks.NATS.MaxBytes, min: 1, max: MaxNATSStreamBytes},
	})
}

func validateTailscaleConfig(ts TailscaleConfig) error {
	if err := validateNonEmptyToken("tailscale.hostname", ts.Hostname); err != nil {
		return err
	}
	if err := validateNonEmptyPath("tailscale.state_dir", ts.StateDir); err != nil {
		return err
	}
	if err := validateSecretSourcePair(
		"tailscale",
		"auth_key_env + auth_key_file",
		"auth_key_env",
		"auth_key_file",
		false,
		ts.AuthKeyEnv,
		ts.AuthKeyFile,
	); err != nil {
		return err
	}
	if ts.ControlURL != nil {
		if err := validateHTTPURL("tailscale.control_url", *ts.ControlURL); err != nil {
			return err
		}
	}
	if ts.GrantCapability != nil {
		if err := validateNonEmptyToken("tailscale.grant_capability", *ts.GrantCapability); err != nil {
			return err
		}
	}
	return nil
}

func validateRelayAlias(fed FederationConfig, localNode *core.NodeId, ownerPeer, key, alias string) error {
	if strings.TrimSpace(alias) == "" {
		return invalidValue(key, alias, "must not be empty")
	}
	if ownerPeer != "" && ownerPeer == alias {
		return invalidValue(key, alias, "peer cannot route via itself")
	}
	if localNode != nil && localNode.String() == alias {
		return invalidValue(key, alias, "must not reference local node.id")
	}
	target, ok := fed.Peers[alias]
	if !ok {
		return invalidValue(key, alias, unknownAliasReason("federation.peers", sortedKeys(fed.Peers)))
	}
	if !target.TrustedRelay {
		return invalidValue(key, alias, fmt.Sprintf("referenced peer %q must have trusted_relay: true", alias))
	}
	if target.Via != nil {
		return invalidValue(key, alias, fmt.Sprintf("referenced relay peer %q must be directly reachable (cannot declare `via`)", alias))
	}
	if _, err := core.ParseNodeId(alias); err != nil {
		return invalidValue(key, alias, err.Error())
	}
	return nil
}

func validateHTTPURL(key, raw string) error {
	if strings.TrimSpace(raw) == "" {
		return invalidValue(key, "", "must not be empty")
	}
	if hasWhitespaceOrControl(raw) {
		return invalidValue(key, redactRawURLUserinfo(raw), "must not contain whitespace or control characters")
	}
	parsed, err := url.Parse(raw)
	if err != nil {
		return &ConfigError{
			Key:    key,
			Value:  redactRawURLUserinfo(raw),
			Reason: fmt.Sprintf("must be a valid http:// or https:// URL (%v)", err),
			Cause:  err,
		}
	}
	if parsed.Scheme != "http" && parsed.Scheme != "https" {
		return invalidValue(key, redactParsedURL(raw, parsed), fmt.Sprintf("unsupported URL scheme %q; must use http or https", parsed.Scheme))
	}
	_, rest, ok := strings.Cut(raw, "://")
	if !ok {
		return invalidValue(key, redactParsedURL(raw, parsed), "must be a hierarchical http:// or https:// base URL")
	}
	if strings.HasPrefix(rest, "/") || strings.HasPrefix(rest, `\`) || parsed.Host == "" {
		return invalidValue(key, redactParsedURL(raw, parsed), "must include a non-empty host")
	}
	if parsed.User != nil {
		return invalidValue(key, redactParsedURL(raw, parsed), "must not contain embedded username or password credentials")
	}
	if parsed.RawQuery != "" || strings.Contains(raw, "?") {
		return invalidValue(key, redactParsedURL(raw, parsed), "URL must not include a query string")
	}
	if parsed.Fragment != "" || strings.Contains(raw, "#") {
		return invalidValue(key, redactParsedURL(raw, parsed), "URL must not include a fragment")
	}
	return nil
}

func validateFederationNATSConfig(natsCfg FederationNATSConfig) error {
	if natsCfg.LeafPort == 0 {
		return invalidValue("federation.nats.leaf_port", "0", "must be in 1..=65535")
	}
	if err := validateNonEmptyPath("federation.nats.store_dir", natsCfg.StoreDir); err != nil {
		return err
	}
	return validateUint64Bounds([]uint64Bound{
		{key: "federation.nats.max_bytes", val: natsCfg.MaxBytes, min: 1, max: MaxNATSStreamBytes},
		{key: "federation.nats.dup_window_seconds", val: natsCfg.DupWindowSeconds, min: 1, max: MaxDurationSeconds},
	})
}

// ValidatePeerLeafURL validates a required NATS Leaf Node dial URL (`nats://host:port` or `tls://host:port`).
func ValidatePeerLeafURL(key, raw string) error {
	if strings.TrimSpace(raw) == "" {
		return invalidValue(key, "", "must not be empty")
	}
	if hasWhitespaceOrControl(raw) {
		return invalidValue(key, redactRawURLUserinfo(raw), "must not contain whitespace or control characters")
	}
	parsed, err := url.Parse(raw)
	if err != nil {
		return &ConfigError{
			Key:    key,
			Value:  redactRawURLUserinfo(raw),
			Reason: fmt.Sprintf("must be a valid nats://host:port or tls://host:port URL (%v)", err),
			Cause:  err,
		}
	}
	if parsed.Scheme != "nats" && parsed.Scheme != "tls" {
		return invalidValue(key, redactParsedURL(raw, parsed), fmt.Sprintf("unsupported leaf_url scheme %q; must use nats or tls", parsed.Scheme))
	}
	_, rest, ok := strings.Cut(raw, "://")
	if !ok || strings.HasPrefix(rest, "/") || strings.HasPrefix(rest, `\`) || parsed.Host == "" {
		return invalidValue(key, redactParsedURL(raw, parsed), "must include a non-empty host:port")
	}
	if parsed.User != nil {
		return invalidValue(key, redactParsedURL(raw, parsed), "must not contain embedded username or password credentials (use secret_env or secret_file instead)")
	}
	if parsed.RawQuery != "" || strings.Contains(raw, "?") {
		return invalidValue(key, redactParsedURL(raw, parsed), "leaf_url must not include a query string")
	}
	if parsed.Fragment != "" || strings.Contains(raw, "#") {
		return invalidValue(key, redactParsedURL(raw, parsed), "leaf_url must not include a fragment")
	}
	if parsed.Path != "" {
		return invalidValue(key, redactParsedURL(raw, parsed), "leaf_url must not include a path")
	}
	host, portStr, err := net.SplitHostPort(parsed.Host)
	if err != nil || strings.TrimSpace(host) == "" || portStr == "" {
		return invalidValue(key, redactParsedURL(raw, parsed), "must include an explicit host and port (nats://host:port or tls://host:port)")
	}
	port, err := strconv.ParseUint(portStr, 10, 16)
	if err != nil || port == 0 {
		return invalidValue(key, redactParsedURL(raw, parsed), "port must be in 1..=65535")
	}
	return nil
}

type uint64Bound struct {
	key string
	val uint64
	min uint64
	max uint64
}

func validateUint64Range(key string, val, minVal, maxVal uint64) error {
	if val < minVal {
		return invalidValue(key, strconv.FormatUint(val, 10), fmt.Sprintf("must be >= %d", minVal))
	}
	if maxVal > 0 && val > maxVal {
		return invalidValue(key, strconv.FormatUint(val, 10), fmt.Sprintf("must be <= %d", maxVal))
	}
	return nil
}

func validateUint64Bounds(bounds []uint64Bound) error {
	for _, b := range bounds {
		if err := validateUint64Range(b.key, b.val, b.min, b.max); err != nil {
			return err
		}
	}
	return nil
}

func validateNonEmptyPath(key, val string) error {
	if strings.TrimSpace(val) == "" {
		return invalidValue(key, val, "must not be empty")
	}
	if strings.ContainsRune(val, 0) {
		return invalidValue(key, strings.ReplaceAll(val, "\x00", `\0`), "must not contain NUL bytes")
	}
	return nil
}

func validateNonEmptyToken(key, val string) error {
	trimmed := strings.TrimSpace(val)
	if trimmed == "" {
		return invalidValue(key, val, "must not be empty")
	}
	if trimmed != val {
		return invalidValue(key, val, "must not have leading or trailing whitespace")
	}
	if hasWhitespaceOrControl(val) {
		return invalidValue(key, val, "must not contain whitespace or control characters")
	}
	return nil
}

func redactParsedURL(raw string, u *url.URL) string {
	if u != nil && u.User != nil {
		clone := *u
		if _, hasPass := u.User.Password(); hasPass {
			clone.User = url.UserPassword("redacted", "redacted")
		} else {
			clone.User = url.User("redacted")
		}
		return clone.String()
	}
	return redactRawURLUserinfo(raw)
}

func redactRawURLUserinfo(raw string) string {
	idx := strings.Index(raw, "://")
	if idx < 0 {
		return strings.ReplaceAll(raw, "\x00", `\0`)
	}
	authStart := idx + 3
	rest := raw[authStart:]
	authEnd := strings.IndexAny(rest, `/?#\`)
	if authEnd < 0 {
		authEnd = len(rest)
	}
	auth := rest[:authEnd]
	atIdx := strings.LastIndex(auth, "@")
	if atIdx < 0 {
		return strings.ReplaceAll(raw, "\x00", `\0`)
	}
	redacted := raw[:authStart] + "redacted" + raw[authStart+atIdx:]
	return strings.ReplaceAll(redacted, "\x00", `\0`)
}

func hasWhitespaceOrControl(s string) bool {
	for _, r := range s {
		if unicode.IsSpace(r) || unicode.IsControl(r) {
			return true
		}
	}
	return false
}

func unknownAliasReason(mapPath string, aliases []string) string {
	if len(aliases) == 0 {
		return fmt.Sprintf("unknown alias; no aliases are defined in `%s`", mapPath)
	}
	return fmt.Sprintf("unknown alias; available aliases in `%s`: %s", mapPath, strings.Join(aliases, ", "))
}

func sortedKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	return keys
}
