package core

import (
	"encoding/json"
	"maps"
	"math"
	"strings"
)

const (
	// DefaultSessionEpoch is the initial ownership epoch assigned to a newly created session.
	DefaultSessionEpoch uint64 = 1

	// MaxConversationIDBytes is the maximum UTF-8 byte length for a normalized conversation_id.
	MaxConversationIDBytes = 256

	// MaxSessionMetadataEntries is the maximum number of entries in session metadata.
	MaxSessionMetadataEntries = 16

	// MaxSessionMetadataKeyBytes is the maximum UTF-8 byte length for a session metadata key.
	MaxSessionMetadataKeyBytes = 64

	// MaxSessionMetadataValueBytes is the maximum UTF-8 byte length for a session metadata value.
	MaxSessionMetadataValueBytes = 512
)

// ValidateLocalSessionId rejects broker-reserved names and, when federation is enabled,
// rejects '@' in local session IDs.
func ValidateLocalSessionId(sessionID SessionId, federationEnabled bool) error {
	if sessionID.String() == BrokerSystemSessionID {
		return newDomainError(
			ErrCodeInvalidSessionID,
			"invalid session_id: session ID %q is reserved for broker system notifications",
			BrokerSystemSessionID,
		)
	}
	if federationEnabled && strings.Contains(sessionID.String(), "@") {
		return newDomainError(
			ErrCodeInvalidSessionID,
			"invalid session_id: local session ID must not contain '@' when federation is enabled (use bare names locally; 'session@node' addresses remote peers)",
		)
	}
	return nil
}

// ValidateConversationId trims an optional conversation_id, collapses blank to nil, and validates bounds.
func ValidateConversationId(raw *string) (*string, error) {
	if raw == nil {
		return nil, nil
	}
	trimmed := strings.TrimSpace(*raw)
	if trimmed == "" {
		return nil, nil
	}
	if len(trimmed) > MaxConversationIDBytes {
		return nil, newDomainError(ErrCodeInvalidConversationID, "invalid conversation_id: conversation_id exceeds %d bytes", MaxConversationIDBytes)
	}
	if containsControl(trimmed) {
		return nil, newDomainError(ErrCodeInvalidConversationID, "invalid conversation_id: conversation_id must not contain control characters")
	}
	return &trimmed, nil
}

// ValidateSessionMetadata validates session metadata bounds and returns a fresh cloned map.
func ValidateSessionMetadata(raw map[string]string) (map[string]string, error) {
	if len(raw) > MaxSessionMetadataEntries {
		return nil, newDomainError(
			ErrCodeInvalidSessionMetadata,
			"invalid session metadata: session metadata has %d entries, exceeding maximum of %d",
			len(raw),
			MaxSessionMetadataEntries,
		)
	}
	out := make(map[string]string, len(raw))
	for k, v := range raw {
		trimmedKey := strings.TrimSpace(k)
		if trimmedKey == "" {
			return nil, newDomainError(ErrCodeInvalidSessionMetadata, "invalid session metadata: session metadata key must not be empty")
		}
		if trimmedKey != k {
			return nil, newDomainError(
				ErrCodeInvalidSessionMetadata,
				"invalid session metadata: session metadata key %q must not have leading or trailing whitespace",
				trimmedKey,
			)
		}
		if containsControl(k) {
			return nil, newDomainError(ErrCodeInvalidSessionMetadata, "invalid session metadata: session metadata key must not contain control characters")
		}
		if len(k) > MaxSessionMetadataKeyBytes {
			return nil, newDomainError(
				ErrCodeInvalidSessionMetadata,
				"invalid session metadata: session metadata key %q exceeds %d bytes",
				k,
				MaxSessionMetadataKeyBytes,
			)
		}
		if len(v) > MaxSessionMetadataValueBytes {
			return nil, newDomainError(
				ErrCodeInvalidSessionMetadata,
				"invalid session metadata: session metadata value for key %q exceeds %d bytes",
				k,
				MaxSessionMetadataValueBytes,
			)
		}
		if containsControl(v) {
			return nil, newDomainError(
				ErrCodeInvalidSessionMetadata,
				"invalid session metadata: session metadata value for key %q must not contain control characters",
				k,
			)
		}
		out[k] = v
	}
	return out, nil
}

// ResolveSessionAttributes resolves persisted (conversation_id, metadata) during register.
func ResolveSessionAttributes(
	created bool,
	existingConversationID *string,
	existingMetadata map[string]string,
	incomingConversationID *string,
	incomingMetadata map[string]string,
) (*string, map[string]string, error) {
	if created {
		return cloneStringPtr(incomingConversationID), cloneStringMap(incomingMetadata), nil
	}
	convID := cloneStringPtr(incomingConversationID)
	if convID == nil {
		convID = cloneStringPtr(existingConversationID)
	}
	if len(existingMetadata) == 0 {
		return convID, cloneStringMap(incomingMetadata), nil
	}
	if len(incomingMetadata) == 0 {
		return convID, cloneStringMap(existingMetadata), nil
	}
	merged := cloneStringMap(existingMetadata)
	maps.Copy(merged, incomingMetadata)
	validated, err := ValidateSessionMetadata(merged)
	if err != nil {
		return nil, nil, err
	}
	return convID, validated, nil
}

// ClientVendor represents a validated canonical vendor label.
type ClientVendor struct {
	label string
}

var canonicalVendorAliases = map[string]string{
	"antigravity":     "antigravity",
	"antigravity-cli": "antigravity",
	"agy":             "antigravity",
	"claude":          "claude-code",
	"claude-code":     "claude-code",
	"claude_code":     "claude-code",
	"claudecode":      "claude-code",
	"codex":           "codex",
	"codex-cli":       "codex",
	"grok":            "grok",
	"grok-cli":        "grok",
	"grok-build":      "grok",
	"xai":             "grok",
	"opencode":        "opencode",
	"open-code":       "opencode",
}

// CanonicalVendorAliases returns a copy of the canonical vendor alias map
// mapping lower-case aliases to their canonical ClientVendor labels.
func CanonicalVendorAliases() map[string]string {
	return cloneStringMap(canonicalVendorAliases)
}

// ParseClientVendor parses and canonicalizes a client vendor label.
func ParseClientVendor(raw string) (ClientVendor, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ClientVendor{}, newDomainError(ErrCodeInvalidVendor, "invalid vendor: client vendor must not be empty")
	}
	if canonical, ok := canonicalVendorAliases[strings.ToLower(trimmed)]; ok {
		return ClientVendor{label: canonical}, nil
	}
	return ClientVendor{label: trimmed}, nil
}

// String returns the canonical vendor label.
func (v ClientVendor) String() string {
	return v.label
}

// MarshalJSON encodes ClientVendor as a JSON string.
func (v ClientVendor) MarshalJSON() ([]byte, error) {
	return json.Marshal(v.label)
}

// UnmarshalJSON decodes and canonicalizes a JSON string as ClientVendor.
func (v *ClientVendor) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParseClientVendor(raw)
	if err != nil {
		return err
	}
	*v = parsed
	return nil
}

// RegisterMode controls how a session handles inbound messages.
type RegisterMode string

const (
	RegisterModeListen   RegisterMode = "listen"
	RegisterModeOnDemand RegisterMode = "on-demand"
	RegisterModeSendOnly RegisterMode = "send-only"
)

// ParseRegisterMode parses a canonical register mode string.
func ParseRegisterMode(raw string) (RegisterMode, error) {
	trimmed := strings.TrimSpace(raw)
	switch RegisterMode(trimmed) {
	case RegisterModeListen, RegisterModeOnDemand, RegisterModeSendOnly:
		return RegisterMode(trimmed), nil
	default:
		return "", newDomainError(ErrCodeInvalidRegisterMode, "invalid register mode: %q", trimmed)
	}
}

// RecipientStatus classifies a recipient's liveness at send time.
type RecipientStatus string

const (
	RecipientStatusListening RecipientStatus = "listening"
	RecipientStatusIdle      RecipientStatus = "idle"
	RecipientStatusStale     RecipientStatus = "stale"
)

// ParseRecipientStatus parses a canonical recipient status label.
func ParseRecipientStatus(raw string) (RecipientStatus, error) {
	trimmed := strings.TrimSpace(raw)
	switch RecipientStatus(trimmed) {
	case RecipientStatusListening, RecipientStatusIdle, RecipientStatusStale:
		return RecipientStatus(trimmed), nil
	default:
		return "", newDomainError(
			ErrCodeInvalidRecipientStatus,
			"invalid recipient status: %q (expected listening, idle, or stale)",
			trimmed,
		)
	}
}

// ClassifyRecipientStatus classifies liveness given active listener presence, lastSeenAt, now, and ttlSeconds.
func ClassifyRecipientStatus(hasActiveListener bool, lastSeenAt, now TimestampMs, ttlSeconds uint64) RecipientStatus {
	if hasActiveListener {
		return RecipientStatusListening
	}
	ttlMs := saturatingSecsToMs(ttlSeconds)
	ageMs := now.Int64() - lastSeenAt.Int64()
	if ageMs > ttlMs {
		return RecipientStatusStale
	}
	return RecipientStatusIdle
}

// AuthorizeRegistration reports whether a caller may refresh/re-bind an existing session.
func AuthorizeRegistration(callerBound bool, storedSecret SessionSecret, providedSecret *SessionSecret) bool {
	if callerBound {
		return true
	}
	return providedSecret != nil && storedSecret.ConstantTimeEqual(*providedSecret)
}

// IsSessionReclaimable reports whether an existing session has no active listener and is
// either cleanly exited or stale past ttlSeconds.
func IsSessionReclaimable(hasActiveListener bool, lastSeenAt TimestampMs, exitedAt *TimestampMs, now TimestampMs, ttlSeconds uint64) bool {
	if hasActiveListener {
		return false
	}
	return exitedAt != nil || ClassifyRecipientStatus(false, lastSeenAt, now, ttlSeconds) == RecipientStatusStale
}

// ExistingSession captures existing persisted session state consulted during register.
type ExistingSession struct {
	Present      bool
	RegisteredAt TimestampMs
	LastSeenAt   TimestampMs
	ExitedAt     *TimestampMs
	Secret       *SessionSecret
	SessionEpoch uint64
}

// StaticIdentityPolicy enforces pre-provisioned permanent identity rules during register.
type StaticIdentityPolicy struct {
	Secret        SessionSecret
	AllowTakeover bool
	DormantSeed   bool
}

// RegistrationDecisionKind classifies the pure registration decision.
type RegistrationDecisionKind string

const (
	RegistrationCreateNew        RegistrationDecisionKind = "create_new"
	RegistrationRefreshExisting  RegistrationDecisionKind = "refresh_existing"
	RegistrationTakeoverExisting RegistrationDecisionKind = "takeover_existing"
	RegistrationReclaimExpired   RegistrationDecisionKind = "reclaim_expired"
)

// RegistrationResolution is the resolved persistence state for a register operation.
type RegistrationResolution struct {
	Decision           RegistrationDecisionKind
	Created            bool
	RegisteredAt       TimestampMs
	SessionSecret      SessionSecret
	SessionEpoch       uint64
	SupersededExisting bool
}

// ResolveRegistration decides whether a register call creates, refreshes, takes over, reclaims,
// or fails with UnauthorizedSession.
func ResolveRegistration(existing ExistingSession, input RegisterInput) (RegistrationResolution, error) {
	if input.StaticIdentity != nil {
		return resolveStaticRegistration(existing, input, *input.StaticIdentity)
	}
	return resolveDynamicRegistration(existing, input)
}

func resolveStaticRegistration(existing ExistingSession, input RegisterInput, policy StaticIdentityPolicy) (RegistrationResolution, error) {
	if input.ProvidedSecret == nil || !policy.Secret.ConstantTimeEqual(*input.ProvidedSecret) {
		return RegistrationResolution{}, unauthorizedSessionError(input.SessionID)
	}
	if !existing.Present {
		epoch := DefaultSessionEpoch
		if policy.DormantSeed {
			epoch = 0
		}
		return RegistrationResolution{
			Decision:      RegistrationCreateNew,
			Created:       true,
			RegisteredAt:  input.Now,
			SessionSecret: policy.Secret,
			SessionEpoch:  epoch,
		}, nil
	}
	if input.CallerAlreadyBound {
		epoch := max(existing.SessionEpoch, DefaultSessionEpoch)
		return RegistrationResolution{
			Decision:      RegistrationRefreshExisting,
			Created:       false,
			RegisteredAt:  existing.RegisteredAt,
			SessionSecret: policy.Secret,
			SessionEpoch:  epoch,
		}, nil
	}
	if policy.AllowTakeover || IsSessionReclaimable(input.HasActiveListener, existing.LastSeenAt, existing.ExitedAt, input.Now, input.SessionTTLSeconds) {
		nextEpoch := saturatingAddUint64(existing.SessionEpoch, 1)
		return RegistrationResolution{
			Decision:           RegistrationTakeoverExisting,
			Created:            false,
			RegisteredAt:       existing.RegisteredAt,
			SessionSecret:      policy.Secret,
			SessionEpoch:       nextEpoch,
			SupersededExisting: existing.SessionEpoch > 0,
		}, nil
	}
	return RegistrationResolution{}, unauthorizedSessionError(input.SessionID)
}

func resolveDynamicRegistration(existing ExistingSession, input RegisterInput) (RegistrationResolution, error) {
	if !existing.Present {
		return RegistrationResolution{
			Decision:      RegistrationCreateNew,
			Created:       true,
			RegisteredAt:  input.Now,
			SessionSecret: input.GeneratedSecret,
			SessionEpoch:  DefaultSessionEpoch,
		}, nil
	}
	if existing.Secret != nil {
		if AuthorizeRegistration(input.CallerAlreadyBound, *existing.Secret, input.ProvidedSecret) {
			return RegistrationResolution{
				Decision:      RegistrationRefreshExisting,
				Created:       false,
				RegisteredAt:  existing.RegisteredAt,
				SessionSecret: *existing.Secret,
				SessionEpoch:  max(existing.SessionEpoch, DefaultSessionEpoch),
			}, nil
		}
		if IsSessionReclaimable(input.HasActiveListener, existing.LastSeenAt, existing.ExitedAt, input.Now, input.SessionTTLSeconds) {
			return RegistrationResolution{
				Decision:      RegistrationReclaimExpired,
				Created:       true,
				RegisteredAt:  input.Now,
				SessionSecret: input.GeneratedSecret,
				SessionEpoch:  saturatingAddUint64(max(existing.SessionEpoch, DefaultSessionEpoch), 1),
			}, nil
		}
		return RegistrationResolution{}, unauthorizedSessionError(input.SessionID)
	}
	if IsSessionReclaimable(input.HasActiveListener, existing.LastSeenAt, existing.ExitedAt, input.Now, input.SessionTTLSeconds) {
		return RegistrationResolution{
			Decision:      RegistrationReclaimExpired,
			Created:       true,
			RegisteredAt:  input.Now,
			SessionSecret: input.GeneratedSecret,
			SessionEpoch:  saturatingAddUint64(max(existing.SessionEpoch, DefaultSessionEpoch), 1),
		}, nil
	}
	return RegistrationResolution{
		Decision:      RegistrationRefreshExisting,
		Created:       false,
		RegisteredAt:  existing.RegisteredAt,
		SessionSecret: input.GeneratedSecret,
		SessionEpoch:  max(existing.SessionEpoch, DefaultSessionEpoch),
	}, nil
}

func unauthorizedSessionError(sessionID SessionId) *DomainError {
	return &DomainError{
		Code:      ErrCodeUnauthorizedSession,
		SessionID: sessionID,
		Message:   "unauthorized access to session \"" + sessionID.String() + "\": connection is not bound to this session and session_secret did not match",
	}
}

func saturatingAddUint64(a, b uint64) uint64 {
	if a > math.MaxUint64-b {
		return math.MaxUint64
	}
	return a + b
}

// SessionRecord holds registered agent session metadata.
type SessionRecord struct {
	SessionID             SessionId         `json:"session_id"`
	Vendor                ClientVendor      `json:"vendor"`
	Workspace             string            `json:"workspace"`
	Description           *string           `json:"description"`
	ConversationID        *string           `json:"conversation_id,omitempty"`
	Metadata              map[string]string `json:"metadata,omitempty"`
	SupportsClaudeChannel bool              `json:"supports_claude_channel"`
	Mode                  RegisterMode      `json:"mode"`
	RegisteredAt          TimestampMs       `json:"registered_at"`
	LastSeenAt            TimestampMs       `json:"last_seen_at"`
	ExitedAt              *TimestampMs      `json:"exited_at,omitempty"`
	SessionEpoch          uint64            `json:"session_epoch"`
}

// Clone returns a deep copy of SessionRecord.
func (s SessionRecord) Clone() SessionRecord {
	out := s
	out.Description = cloneStringPtr(s.Description)
	out.ConversationID = cloneStringPtr(s.ConversationID)
	out.Metadata = cloneStringMap(s.Metadata)
	out.ExitedAt = cloneTimestampPtr(s.ExitedAt)
	return out
}

// PeerSummary is a summary row returned by ListSessions.
type PeerSummary struct {
	SessionID             SessionId         `json:"session_id"`
	Vendor                ClientVendor      `json:"vendor"`
	Workspace             string            `json:"workspace"`
	Description           *string           `json:"description"`
	ConversationID        *string           `json:"conversation_id,omitempty"`
	Metadata              map[string]string `json:"metadata,omitempty"`
	SupportsClaudeChannel bool              `json:"supports_claude_channel"`
	Mode                  RegisterMode      `json:"mode"`
	RegisteredAt          TimestampMs       `json:"registered_at"`
	LastSeenAt            TimestampMs       `json:"last_seen_at"`
	UnreadCount           int               `json:"unread_count"`
}

// RegisterInput is the pure input to BrokerState.Register.
type RegisterInput struct {
	SessionID             SessionId
	Vendor                ClientVendor
	Workspace             string
	Description           *string
	ConversationID        *string
	Metadata              map[string]string
	SupportsClaudeChannel bool
	Mode                  RegisterMode
	CallerAlreadyBound    bool
	ProvidedSecret        *SessionSecret
	GeneratedSecret       SessionSecret
	HasActiveListener     bool
	SessionTTLSeconds     uint64
	StaticIdentity        *StaticIdentityPolicy
	Now                   TimestampMs
}

func cloneStringPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneTimestampPtr(p *TimestampMs) *TimestampMs {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneUint64Ptr(p *uint64) *uint64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneStringMap(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}
