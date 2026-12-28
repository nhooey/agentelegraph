package core

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"math"
	"strings"
	"unicode"

	"github.com/google/uuid"
)

const (
	// MaxSessionIDLen is the maximum UTF-8 byte length of a SessionId.
	MaxSessionIDLen = 128

	// MaxNodeIDLen is the maximum ASCII byte length of a DNS-label NodeId.
	MaxNodeIDLen = 63

	// MaxSessionSecretLen is the maximum UTF-8 byte length of a SessionSecret.
	MaxSessionSecretLen = 256

	// MaxIdempotencyKeyLen is the maximum UTF-8 byte length of an IdempotencyKey.
	MaxIdempotencyKeyLen = 128

	// MaxEnvelopeTimestampMs is the maximum Unix millisecond timestamp representable in 48-bit UUIDv7 (2^48 - 1).
	MaxEnvelopeTimestampMs int64 = (1 << 48) - 1

	// MaxMessageBodyBytes is the maximum UTF-8 byte length for a message body (256 KiB).
	MaxMessageBodyBytes = 256 * 1024

	// MaxMessageMetadataEntries is the maximum number of entries in message metadata.
	MaxMessageMetadataEntries = 32

	// MaxMessageMetadataKeyBytes is the maximum UTF-8 byte length for a message metadata key.
	MaxMessageMetadataKeyBytes = 64

	// MaxMessageMetadataValueBytes is the maximum UTF-8 byte length for a message metadata value.
	MaxMessageMetadataValueBytes = 1024

	// MaxMessageMetadataTotalBytes is the maximum combined UTF-8 byte length of all message metadata keys and values (16 KiB).
	MaxMessageMetadataTotalBytes = 16 * 1024

	// ReservedMessageMetadataPrefix is reserved exclusively for broker-originated synthetic notifications.
	ReservedMessageMetadataPrefix = "agentelegraph."
)

// ReservedMessageMetadataKeys are envelope field names forbidden in user-supplied message metadata.
var ReservedMessageMetadataKeys = map[string]struct{}{
	"from_session":  {},
	"to_session":    {},
	"message_id":    {},
	"thread_id":     {},
	"created_at_ms": {},
}

// NormalizeOptionalText trims an optional string pointer and collapses blank values to nil.
func NormalizeOptionalText(raw *string) *string {
	if raw == nil {
		return nil
	}
	trimmed := strings.TrimSpace(*raw)
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

func containsControl(s string) bool {
	for _, r := range s {
		if unicode.IsControl(r) {
			return true
		}
	}
	return false
}

func containsWhitespace(s string) bool {
	for _, r := range s {
		if unicode.IsSpace(r) {
			return true
		}
	}
	return false
}

// TimestampMs represents non-negative milliseconds since the Unix epoch.
type TimestampMs struct {
	ms int64
}

// NewTimestampMs constructs a validated non-negative TimestampMs.
func NewTimestampMs(ms int64) (TimestampMs, error) {
	if ms < 0 {
		return TimestampMs{}, newDomainError(ErrCodeInvalidTimestamp, "invalid timestamp_ms: %d", ms)
	}
	return TimestampMs{ms: ms}, nil
}

// Int64 returns the underlying millisecond value.
func (t TimestampMs) Int64() int64 {
	return t.ms
}

// SaturatingSubSecs subtracts secs*1000 ms, clamping at 0.
func (t TimestampMs) SaturatingSubSecs(secs uint64) TimestampMs {
	delta := saturatingSecsToMs(secs)
	if delta >= t.ms {
		return TimestampMs{ms: 0}
	}
	return TimestampMs{ms: t.ms - delta}
}

// SaturatingAddSecs adds secs*1000 ms, clamping at math.MaxInt64.
func (t TimestampMs) SaturatingAddSecs(secs uint64) TimestampMs {
	delta := saturatingSecsToMs(secs)
	if t.ms > math.MaxInt64-delta {
		return TimestampMs{ms: math.MaxInt64}
	}
	return TimestampMs{ms: t.ms + delta}
}

// SaturatingAddMs adds ms milliseconds, clamping at math.MaxInt64.
func (t TimestampMs) SaturatingAddMs(ms uint64) TimestampMs {
	var delta int64
	if ms > math.MaxInt64 {
		delta = math.MaxInt64
	} else {
		delta = int64(ms)
	}
	if t.ms > math.MaxInt64-delta {
		return TimestampMs{ms: math.MaxInt64}
	}
	return TimestampMs{ms: t.ms + delta}
}

// MarshalJSON encodes TimestampMs as a JSON integer.
func (t TimestampMs) MarshalJSON() ([]byte, error) {
	return json.Marshal(t.ms)
}

// UnmarshalJSON decodes and validates a JSON integer as TimestampMs.
func (t *TimestampMs) UnmarshalJSON(data []byte) error {
	var raw int64
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := NewTimestampMs(raw)
	if err != nil {
		return err
	}
	*t = parsed
	return nil
}

func saturatingSecsToMs(secs uint64) int64 {
	const maxSecs = uint64(math.MaxInt64) / 1000
	if secs >= maxSecs {
		return math.MaxInt64
	}
	return int64(secs * 1000)
}

// ElapsedMsSince returns max(0, later - earlier) in milliseconds.
func ElapsedMsSince(later, earlier TimestampMs) uint64 {
	if later.ms <= earlier.ms {
		return 0
	}
	return uint64(later.ms - earlier.ms)
}

// SessionId is a validated non-empty identifier for an interactive agent session.
type SessionId struct {
	value string
}

// ParseSessionId parses and validates a SessionId.
func ParseSessionId(raw string) (SessionId, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return SessionId{}, newDomainError(ErrCodeInvalidSessionID, "invalid session_id: session ID must not be empty")
	}
	if len(trimmed) > MaxSessionIDLen {
		return SessionId{}, newDomainError(ErrCodeInvalidSessionID, "invalid session_id: session ID exceeds %d bytes", MaxSessionIDLen)
	}
	if containsControl(trimmed) {
		return SessionId{}, newDomainError(ErrCodeInvalidSessionID, "invalid session_id: session ID must not contain control characters")
	}
	return SessionId{value: trimmed}, nil
}

// String returns the validated session identifier.
func (s SessionId) String() string {
	return s.value
}

// IsZero reports whether the SessionId is uninitialized.
func (s SessionId) IsZero() bool {
	return s.value == ""
}

// MarshalJSON encodes SessionId as a JSON string.
func (s SessionId) MarshalJSON() ([]byte, error) {
	return json.Marshal(s.value)
}

// UnmarshalJSON decodes and validates a JSON string as SessionId.
func (s *SessionId) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParseSessionId(raw)
	if err != nil {
		return err
	}
	*s = parsed
	return nil
}

// NodeId is a validated DNS-label-compatible lowercase ASCII identifier for a federated daemon node.
type NodeId struct {
	value string
}

// ParseNodeId parses and validates a DNS-label lowercase ASCII NodeId (1..=63 bytes, [a-z0-9-],
// starting and ending with [a-z0-9], not equal to "_broker").
func ParseNodeId(raw string) (NodeId, error) {
	if raw == "" {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id must not be empty")
	}
	if raw == BrokerSystemSessionID {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id %q is reserved", BrokerSystemSessionID)
	}
	if len(raw) > MaxNodeIDLen {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id exceeds %d bytes", MaxNodeIDLen)
	}
	if containsControl(raw) {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id must not contain control characters")
	}
	if containsWhitespace(raw) {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id must not contain whitespace")
	}
	for i := 0; i < len(raw); i++ {
		b := raw[i]
		if !isLowerASCIIAlnum(b) && b != '-' {
			return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id must contain only lowercase ASCII letters, digits, and hyphens [a-z0-9-]")
		}
	}
	if !isLowerASCIIAlnum(raw[0]) || !isLowerASCIIAlnum(raw[len(raw)-1]) {
		return NodeId{}, newDomainError(ErrCodeInvalidNodeID, "invalid node_id: node_id must start and end with [a-z0-9] (leading/trailing '-' is invalid)")
	}
	return NodeId{value: raw}, nil
}

func isLowerASCIIAlnum(b byte) bool {
	return (b >= 'a' && b <= 'z') || (b >= '0' && b <= '9')
}

// String returns the validated node identifier.
func (n NodeId) String() string {
	return n.value
}

// IsZero reports whether the NodeId is uninitialized.
func (n NodeId) IsZero() bool {
	return n.value == ""
}

// MarshalJSON encodes NodeId as a JSON string.
func (n NodeId) MarshalJSON() ([]byte, error) {
	return json.Marshal(n.value)
}

// UnmarshalJSON decodes and validates a JSON string as NodeId.
func (n *NodeId) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParseNodeId(raw)
	if err != nil {
		return err
	}
	*n = parsed
	return nil
}

// PeerAddress distinguishes bare local sessions ("session") from host-qualified remote
// sessions ("session@node").
type PeerAddress struct {
	session SessionId
	node    *NodeId
}

// LocalPeerAddress constructs a local PeerAddress.
func LocalPeerAddress(session SessionId) PeerAddress {
	return PeerAddress{session: session}
}

// RemotePeerAddress constructs a remote PeerAddress.
func RemotePeerAddress(session SessionId, node NodeId) PeerAddress {
	n := node
	return PeerAddress{session: session, node: &n}
}

// ParsePeerAddress parses "session" as local or "session@node" as remote.
func ParsePeerAddress(raw string) (PeerAddress, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address must not be empty")
	}
	if containsControl(raw) {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address must not contain control characters")
	}
	sessionPart, nodePart, hasAt := strings.Cut(trimmed, "@")
	if !hasAt {
		session, err := ParseSessionId(trimmed)
		if err != nil {
			return PeerAddress{}, err
		}
		return LocalPeerAddress(session), nil
	}
	if strings.Contains(nodePart, "@") {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address must contain at most one '@'")
	}
	if sessionPart == "" {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address session before '@' must not be empty")
	}
	if strings.TrimSpace(sessionPart) != sessionPart {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address session must not have whitespace before '@'")
	}
	if nodePart == "" {
		return PeerAddress{}, newDomainError(ErrCodeInvalidPeerAddress, "invalid peer address: peer address node after '@' must not be empty")
	}
	session, err := ParseSessionId(sessionPart)
	if err != nil {
		return PeerAddress{}, err
	}
	node, err := ParseNodeId(nodePart)
	if err != nil {
		return PeerAddress{}, err
	}
	return RemotePeerAddress(session, node), nil
}

// Session returns the target session identifier regardless of locality.
func (p PeerAddress) Session() SessionId {
	return p.session
}

// Node returns the remote NodeId or nil for local addresses.
func (p PeerAddress) Node() *NodeId {
	if p.node == nil {
		return nil
	}
	n := *p.node
	return &n
}

// IsLocal reports whether this address targets a local session.
func (p PeerAddress) IsLocal() bool {
	return p.node == nil
}

// IsRemote reports whether this address targets a remote node.
func (p PeerAddress) IsRemote() bool {
	return p.node != nil
}

// NormalizeForLocalNode converts "session@<localNode>" to a local address while leaving
// bare local addresses and other remote nodes unchanged.
func (p PeerAddress) NormalizeForLocalNode(localNode *NodeId) PeerAddress {
	if p.node != nil && localNode != nil && *p.node == *localNode {
		return LocalPeerAddress(p.session)
	}
	return p
}

// String formats the address as "session" or "session@node".
func (p PeerAddress) String() string {
	if p.node == nil {
		return p.session.String()
	}
	return p.session.String() + "@" + p.node.String()
}

// MarshalJSON encodes PeerAddress as a JSON string.
func (p PeerAddress) MarshalJSON() ([]byte, error) {
	return json.Marshal(p.String())
}

// UnmarshalJSON decodes and validates a JSON string as PeerAddress.
func (p *PeerAddress) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParsePeerAddress(raw)
	if err != nil {
		return err
	}
	*p = parsed
	return nil
}

// QualifiedSessionId formats and validates the canonical host-qualified "<session>@<node>" SessionId.
func QualifiedSessionId(session SessionId, node NodeId) (SessionId, error) {
	if strings.Contains(session.String(), "@") {
		return SessionId{}, newDomainError(ErrCodeInvalidSessionID, "invalid session_id: bare session ID must not contain '@' before host qualification")
	}
	return ParseSessionId(session.String() + "@" + node.String())
}

// EnvelopeId is a validated globally unique RFC 9562 UUID (canonical lowercase hyphenated form).
type EnvelopeId struct {
	id        uuid.UUID
	canonical string
}

// ParseEnvelopeId parses a canonical 36-character hyphenated RFC 9562 UUID, rejecting nil UUIDs.
func ParseEnvelopeId(raw string) (EnvelopeId, error) {
	if len(raw) != 36 {
		return EnvelopeId{}, newDomainError(ErrCodeInvalidEnvelopeID, "invalid envelope_id: envelope_id must be a canonical 36-character hyphenated UUID")
	}
	parsed, err := uuid.Parse(raw)
	if err != nil {
		return EnvelopeId{}, newDomainError(ErrCodeInvalidEnvelopeID, "invalid envelope_id: invalid UUID: %v", err)
	}
	if parsed == uuid.Nil {
		return EnvelopeId{}, newDomainError(ErrCodeInvalidEnvelopeID, "invalid envelope_id: envelope_id must not be the nil UUID")
	}
	return envelopeIdFromUUID(parsed), nil
}

// GenerateEnvelopeIdAt constructs an RFC 9562 UUIDv7 at the caller-supplied timestamp using
// CSPRNG entropy for the 74 random payload bits (never reading the wall clock).
func GenerateEnvelopeIdAt(timestamp TimestampMs) (EnvelopeId, error) {
	var randomBytes [10]byte
	if _, err := rand.Read(randomBytes[:]); err != nil {
		return EnvelopeId{}, newDomainError(ErrCodeInvalidEnvelopeID, "invalid envelope_id: failed to generate random bytes: %v", err)
	}
	return EnvelopeIdFromTimestampAndRandom(timestamp, randomBytes)
}

// EnvelopeIdFromTimestampAndRandom deterministically constructs an RFC 9562 UUIDv7 from
// timestamp and 10 caller-supplied payload bytes.
func EnvelopeIdFromTimestampAndRandom(timestamp TimestampMs, randomBytes [10]byte) (EnvelopeId, error) {
	millis, err := validatedV7Millis(timestamp)
	if err != nil {
		return EnvelopeId{}, err
	}
	var raw uuid.UUID
	raw[0] = byte(millis >> 40)
	raw[1] = byte(millis >> 32)
	raw[2] = byte(millis >> 24)
	raw[3] = byte(millis >> 16)
	raw[4] = byte(millis >> 8)
	raw[5] = byte(millis)
	copy(raw[6:], randomBytes[:])
	// Set RFC 9562 version 7 (0b0111) in the high nibble of byte 6.
	raw[6] = (raw[6] & 0x0f) | 0x70
	// Set RFC 4122 / 9562 variant (0b10) in the top two bits of byte 8.
	raw[8] = (raw[8] & 0x3f) | 0x80
	return envelopeIdFromUUID(raw), nil
}

// EnvelopeIdFromTimestampAndCounter deterministically constructs an RFC 9562 UUIDv7 from
// timestamp and a monotonic counter, preserving strict lexicographical order.
func EnvelopeIdFromTimestampAndCounter(timestamp TimestampMs, counter uint64) (EnvelopeId, error) {
	var low62 [8]byte
	binary.BigEndian.PutUint64(low62[:], counter&0x3FFF_FFFF_FFFF_FFFF)
	top2 := byte(counter >> 62)
	payload := [10]byte{
		0, top2,
		low62[0], low62[1], low62[2], low62[3],
		low62[4], low62[5], low62[6], low62[7],
	}
	return EnvelopeIdFromTimestampAndRandom(timestamp, payload)
}

func validatedV7Millis(timestamp TimestampMs) (uint64, error) {
	raw := timestamp.Int64()
	if raw < 0 || raw > MaxEnvelopeTimestampMs {
		return 0, newDomainError(
			ErrCodeInvalidEnvelopeID,
			"invalid envelope_id: timestamp_ms (%d) exceeds 48-bit UUIDv7 maximum (%d)",
			raw,
			MaxEnvelopeTimestampMs,
		)
	}
	return uint64(raw), nil
}

func envelopeIdFromUUID(id uuid.UUID) EnvelopeId {
	return EnvelopeId{
		id:        id,
		canonical: id.String(),
	}
}

// String returns the canonical lowercase hyphenated UUID string.
func (e EnvelopeId) String() string {
	return e.canonical
}

// Bytes returns the underlying 16-byte big-endian UUID bytes.
func (e EnvelopeId) Bytes() [16]byte {
	return e.id
}

// IsV7 reports whether this EnvelopeId is an RFC 9562 version 7 UUID.
func (e EnvelopeId) IsV7() bool {
	return e.id.Version() == 7 && e.id.Variant() == uuid.RFC4122
}

// TimestampMs extracts the embedded 48-bit Unix millisecond timestamp for UUIDv7 values.
func (e EnvelopeId) TimestampMs() (TimestampMs, bool) {
	if !e.IsV7() {
		return TimestampMs{}, false
	}
	millis := (uint64(e.id[0]) << 40) |
		(uint64(e.id[1]) << 32) |
		(uint64(e.id[2]) << 24) |
		(uint64(e.id[3]) << 16) |
		(uint64(e.id[4]) << 8) |
		uint64(e.id[5])
	ts, err := NewTimestampMs(int64(millis))
	if err != nil {
		return TimestampMs{}, false
	}
	return ts, true
}

// MarshalJSON encodes EnvelopeId as a JSON string.
func (e EnvelopeId) MarshalJSON() ([]byte, error) {
	return json.Marshal(e.canonical)
}

// UnmarshalJSON decodes and validates a JSON string as EnvelopeId.
func (e *EnvelopeId) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParseEnvelopeId(raw)
	if err != nil {
		return err
	}
	*e = parsed
	return nil
}

// SessionSecret is a per-session capability secret compared in constant time and redacted
// in all string formatting outputs.
type SessionSecret struct {
	value string
}

// ParseSessionSecret validates and constructs a SessionSecret.
func ParseSessionSecret(raw string) (SessionSecret, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return SessionSecret{}, newDomainError(ErrCodeInvalidSessionSecret, "invalid session_secret: session_secret must not be empty")
	}
	if len(trimmed) > MaxSessionSecretLen {
		return SessionSecret{}, newDomainError(ErrCodeInvalidSessionSecret, "invalid session_secret: session_secret exceeds %d bytes", MaxSessionSecretLen)
	}
	if containsControl(trimmed) {
		return SessionSecret{}, newDomainError(ErrCodeInvalidSessionSecret, "invalid session_secret: session_secret must not contain control characters")
	}
	return SessionSecret{value: trimmed}, nil
}

// Expose returns the raw secret value. Callers must never log or emit this value.
func (s SessionSecret) Expose() string {
	return s.value
}

// ConstantTimeEqual compares two secrets in constant time via crypto/subtle.
func (s SessionSecret) ConstantTimeEqual(other SessionSecret) bool {
	return subtle.ConstantTimeCompare([]byte(s.value), []byte(other.value)) == 1
}

// String redacts the secret so fmt.Print/slog never leak secret bytes.
func (s SessionSecret) String() string {
	return "SessionSecret(<redacted>)"
}

// GoString redacts the secret for %#v formatting.
func (s SessionSecret) GoString() string {
	return "SessionSecret(<redacted>)"
}

// MessageId is a monotonic positive message identifier (>= 1).
type MessageId struct {
	id int64
}

// NewMessageId constructs a validated positive MessageId.
func NewMessageId(id int64) (MessageId, error) {
	if id <= 0 {
		return MessageId{}, newDomainError(ErrCodeInvalidMessageID, "invalid message_id: %d", id)
	}
	return MessageId{id: id}, nil
}

// Int64 returns the underlying positive integer.
func (m MessageId) Int64() int64 {
	return m.id
}

// String returns the decimal representation of MessageId.
func (m MessageId) String() string {
	return fmt.Sprintf("%d", m.id)
}

// MarshalJSON encodes MessageId as a JSON integer.
func (m MessageId) MarshalJSON() ([]byte, error) {
	return json.Marshal(m.id)
}

// UnmarshalJSON decodes and validates a JSON integer as MessageId.
func (m *MessageId) UnmarshalJSON(data []byte) error {
	var raw int64
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := NewMessageId(raw)
	if err != nil {
		return err
	}
	*m = parsed
	return nil
}

// IdempotencyKey is a validated non-empty sender-scoped retry deduplication key.
type IdempotencyKey struct {
	value string
}

// ParseIdempotencyKey validates and constructs an IdempotencyKey.
func ParseIdempotencyKey(raw string) (IdempotencyKey, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return IdempotencyKey{}, newDomainError(ErrCodeInvalidIdempotencyKey, "invalid idempotency_key: idempotency_key must not be empty")
	}
	if len(trimmed) > MaxIdempotencyKeyLen {
		return IdempotencyKey{}, newDomainError(ErrCodeInvalidIdempotencyKey, "invalid idempotency_key: idempotency_key exceeds %d bytes", MaxIdempotencyKeyLen)
	}
	if containsControl(trimmed) {
		return IdempotencyKey{}, newDomainError(ErrCodeInvalidIdempotencyKey, "invalid idempotency_key: idempotency_key must not contain control characters")
	}
	return IdempotencyKey{value: trimmed}, nil
}

// String returns the validated idempotency key string.
func (k IdempotencyKey) String() string {
	return k.value
}

// MarshalJSON encodes IdempotencyKey as a JSON string.
func (k IdempotencyKey) MarshalJSON() ([]byte, error) {
	return json.Marshal(k.value)
}

// UnmarshalJSON decodes and validates a JSON string as IdempotencyKey.
func (k *IdempotencyKey) UnmarshalJSON(data []byte) error {
	var raw string
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}
	parsed, err := ParseIdempotencyKey(raw)
	if err != nil {
		return err
	}
	*k = parsed
	return nil
}

// Workspace is a validated non-empty workspace path or repository label (rejecting /nix/store).
type Workspace struct {
	value string
}

// ParseWorkspace validates and constructs a Workspace.
func ParseWorkspace(raw string) (Workspace, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return Workspace{}, newDomainError(ErrCodeEmptyWorkspace, "workspace must not be empty")
	}
	if trimmed == "/nix/store" || strings.HasPrefix(trimmed, "/nix/store/") {
		return Workspace{}, newDomainError(
			ErrCodeNixStoreWorkspace,
			"workspace must be the repository checkout root directory, not a /nix/store path (got %q)",
			trimmed,
		)
	}
	return Workspace{value: trimmed}, nil
}

// String returns the validated workspace string.
func (w Workspace) String() string {
	return w.value
}

// MessageBody is a validated non-blank message body preserving original whitespace and indentation.
type MessageBody struct {
	value string
}

// ParseMessageBody validates and constructs a MessageBody.
func ParseMessageBody(raw string) (MessageBody, error) {
	if strings.TrimSpace(raw) == "" {
		return MessageBody{}, newDomainError(ErrCodeEmptyMessageBody, "message body must not be empty")
	}
	if len(raw) > MaxMessageBodyBytes {
		return MessageBody{}, newDomainError(
			ErrCodeMessageBodyTooLarge,
			"message body is %d bytes, exceeding maximum of %d bytes",
			len(raw),
			MaxMessageBodyBytes,
		)
	}
	return MessageBody{value: raw}, nil
}

// String returns the validated message body preserving original whitespace.
func (b MessageBody) String() string {
	return b.value
}

// ValidateMessageMetadata validates message metadata entry count, key/value byte sizes, and total byte size.
func ValidateMessageMetadata(raw map[string]string) error {
	if len(raw) > MaxMessageMetadataEntries {
		return newDomainError(
			ErrCodeInvalidMessageMetadata,
			"invalid message metadata: message metadata has %d entries, exceeding maximum of %d",
			len(raw),
			MaxMessageMetadataEntries,
		)
	}
	totalBytes := 0
	for k, v := range raw {
		trimmedKey := strings.TrimSpace(k)
		if trimmedKey == "" {
			return newDomainError(ErrCodeInvalidMessageMetadata, "invalid message metadata: message metadata key must not be empty")
		}
		if trimmedKey != k {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata key %q must not have leading or trailing whitespace",
				trimmedKey,
			)
		}
		if containsControl(k) {
			return newDomainError(ErrCodeInvalidMessageMetadata, "invalid message metadata: message metadata key must not contain control characters")
		}
		if len(k) > MaxMessageMetadataKeyBytes {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata key %q exceeds %d bytes",
				k,
				MaxMessageMetadataKeyBytes,
			)
		}
		if len(v) > MaxMessageMetadataValueBytes {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata value for key %q exceeds %d bytes",
				k,
				MaxMessageMetadataValueBytes,
			)
		}
		totalBytes += len(k) + len(v)
		if totalBytes > MaxMessageMetadataTotalBytes {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata exceeds maximum combined size of %d bytes",
				MaxMessageMetadataTotalBytes,
			)
		}
	}
	return nil
}

// ValidateUserMessageMetadata enforces ValidateMessageMetadata plus broker-reserved prefix/key checks.
func ValidateUserMessageMetadata(raw map[string]string) error {
	if err := ValidateMessageMetadata(raw); err != nil {
		return err
	}
	for k := range raw {
		if strings.HasPrefix(k, ReservedMessageMetadataPrefix) {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata key %q uses reserved prefix %q",
				k,
				ReservedMessageMetadataPrefix,
			)
		}
		if _, reserved := ReservedMessageMetadataKeys[k]; reserved {
			return newDomainError(
				ErrCodeInvalidMessageMetadata,
				"invalid message metadata: message metadata key %q is reserved for message envelope fields",
				k,
			)
		}
	}
	return nil
}
