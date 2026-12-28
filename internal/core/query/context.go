package query

import (
	"math"
	"math/big"

	"github.com/nhooey/agentelegraph/internal/core"
)

// StorageQueryContext holds read-only evaluation parameters for uniform query execution.
type StorageQueryContext struct {
	Now                core.TimestampMs
	DefaultTTLSeconds  uint64
	CallerSession      *core.SessionId
	DefaultExcludeSelf bool
	ActiveListeners    map[core.SessionId]struct{}
}

// NewStorageQueryContext builds a read query context at now with defaultTTLSeconds.
func NewStorageQueryContext(now core.TimestampMs, defaultTTLSeconds uint64) StorageQueryContext {
	return StorageQueryContext{
		Now:                now,
		DefaultTTLSeconds:  defaultTTLSeconds,
		CallerSession:      nil,
		DefaultExcludeSelf: false,
		ActiveListeners:    nil,
	}
}

// WithCaller returns a copy of ctx with CallerSession set.
func (c StorageQueryContext) WithCaller(caller *core.SessionId) StorageQueryContext {
	out := c
	if caller != nil {
		id := *caller
		out.CallerSession = &id
	} else {
		out.CallerSession = nil
	}
	return out
}

// WithDefaultExcludeSelf returns a copy of ctx with DefaultExcludeSelf set.
func (c StorageQueryContext) WithDefaultExcludeSelf(exclude bool) StorageQueryContext {
	out := c
	out.DefaultExcludeSelf = exclude
	return out
}

// WithActiveListeners returns a copy of ctx with ActiveListeners set.
func (c StorageQueryContext) WithActiveListeners(listeners map[core.SessionId]struct{}) StorageQueryContext {
	out := c
	out.ActiveListeners = listeners
	return out
}

func (c StorageQueryContext) hasActiveListener(id core.SessionId) bool {
	if len(c.ActiveListeners) == 0 {
		return false
	}
	_, ok := c.ActiveListeners[id]
	return ok
}

// CallerAwarenessOrder selects ordering for bounded pending outbound rows.
type CallerAwarenessOrder string

const (
	CallerAwarenessOldestFirst CallerAwarenessOrder = "oldest_first"
	CallerAwarenessNewestFirst CallerAwarenessOrder = "newest_first"
)

// CallerAwarenessRequest holds read-only lookup parameters for caller_awareness.
type CallerAwarenessRequest struct {
	SessionID         core.SessionId
	Now               core.TimestampMs
	SessionTTLSeconds uint64
	MinAgeSeconds     uint64
	MaxItems          int
	Order             CallerAwarenessOrder
}

// RawPendingOutbound is one bounded pending or queued_for_peer outbound message row.
type RawPendingOutbound struct {
	MessageID        core.MessageId
	ToSession        core.SessionId
	ThreadID         *string
	DeliveryState    core.DeliveryState
	CreatedAt        core.TimestampMs
	AgeSeconds       uint64
	RecipientStatus  *core.RecipientStatus
	UnreadAlertAt    *core.TimestampMs
	UnreadAlertSent  *core.TimestampMs
	UnreadSurfacedAt *core.TimestampMs
}

// RawCallerAwareness holds bounded pending outbound rows and pending counts.
type RawCallerAwareness struct {
	PendingOutbound      []RawPendingOutbound
	PendingOutboundTotal int
	PendingInboundCount  int
}

// IsEmpty reports whether both PendingOutboundTotal and PendingInboundCount are zero.
func (r RawCallerAwareness) IsEmpty() bool {
	return r.PendingOutboundTotal == 0 && r.PendingInboundCount == 0
}

var (
	bigMinInt64 = big.NewInt(math.MinInt64)
	bigMaxInt64 = big.NewInt(math.MaxInt64)
	big1000     = big.NewInt(1_000)
	big999      = big.NewInt(999)
)

func clampBigIntToInt64(v *big.Int) int64 {
	if v.Cmp(bigMinInt64) < 0 {
		return math.MinInt64
	}
	if v.Cmp(bigMaxInt64) > 0 {
		return math.MaxInt64
	}
	return v.Int64()
}

// AgeCutoffMs computes the signed Unix millisecond threshold now - ageSeconds*1000 without
// clamping at 0, so created_at_ms <= threshold matches zero valid rows when ageSeconds exceeds now.
func AgeCutoffMs(now core.TimestampMs, ageSeconds uint64) int64 {
	nowBig := big.NewInt(now.Int64())
	delta := new(big.Int).Mul(new(big.Int).SetUint64(ageSeconds), big1000)
	return clampBigIntToInt64(new(big.Int).Sub(nowBig, delta))
}

// MaxAgeCutoffMs computes the inclusive lower bound now - (maxAgeSeconds*1000 + 999) for
// whole-second max_age_seconds filtering so sub-second ages (e.g. 500ms with max_age_seconds=0)
// match elapsed_ms_since(now, created_at) / 1000 <= max_age_seconds.
func MaxAgeCutoffMs(now core.TimestampMs, maxAgeSeconds uint64) int64 {
	nowBig := big.NewInt(now.Int64())
	delta := new(big.Int).Mul(new(big.Int).SetUint64(maxAgeSeconds), big1000)
	delta.Add(delta, big999)
	return clampBigIntToInt64(new(big.Int).Sub(nowBig, delta))
}
