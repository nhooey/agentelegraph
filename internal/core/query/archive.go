package query

import "github.com/nhooey/agentelegraph/internal/core"

// ResolveIncludeArchive resolves an optional per-request include_archive override
// against the configured storage.archive.include_in_queries default.
func ResolveIncludeArchive(override *bool, defaultInclude bool) bool {
	if override != nil {
		return *override
	}
	return defaultInclude
}

// EffectiveIncludeArchive resolves q.IncludeArchive against defaultInclude.
func (q Query) EffectiveIncludeArchive(defaultInclude bool) bool {
	return ResolveIncludeArchive(q.IncludeArchive, defaultInclude)
}

// IsLiveOnlyDeliveryStates reports whether states is non-empty and requests only
// non-terminal live delivery states (pending, queued_for_peer) that are never archived.
func IsLiveOnlyDeliveryStates(states []core.DeliveryState) bool {
	if len(states) == 0 {
		return false
	}
	for _, st := range states {
		if st != core.DeliveryStatePending && st != core.DeliveryStateQueuedForPeer {
			return false
		}
	}
	return true
}

// RequestsOnlyLiveDeliveryStates reports whether f's delivery-state facet requests
// only live states (pending, queued_for_peer), allowing callers to skip archive I/O.
func (f MessageFilter) RequestsOnlyLiveDeliveryStates() bool {
	return IsLiveOnlyDeliveryStates(f.State)
}

// NeedsArchive reports whether evaluating q can possibly observe archived messages
// given defaultInclude (storage.archive.include_in_queries).
//
// Archive I/O is skipped completely when:
//   - effective include_archive resolves to false,
//   - the view is sessions (sessions are never archived and unread counts are pending-only),
//   - the view is summary grouped by vendor, unread_by_sender, or unread_by_recipient,
//   - the message filter requests only live delivery states (pending, queued_for_peer).
func (q Query) NeedsArchive(defaultInclude bool) bool {
	if !q.EffectiveIncludeArchive(defaultInclude) {
		return false
	}
	switch q.EffectiveView() {
	case QueryViewSessions:
		return false
	case QueryViewSummary:
		switch q.EffectiveGroupBy() {
		case SummaryGroupCountsByVendor, SummaryGroupUnreadBySender, SummaryGroupUnreadByRecipient:
			return false
		case SummaryGroupCountsByState:
			if q.Messages != nil && q.Messages.RequestsOnlyLiveDeliveryStates() {
				return false
			}
			return true
		default:
			return false
		}
	case QueryViewMessages, QueryViewThreads:
		if q.Messages != nil && q.Messages.RequestsOnlyLiveDeliveryStates() {
			return false
		}
		return true
	default:
		return false
	}
}

// ArchiveScanBounds holds inclusive/exclusive pruning bounds derived from a query or
// point lookup for O(1) monthly partition pruning via YYYY-MM.meta.json manifests.
type ArchiveScanBounds struct {
	// MessageID restricts scanning to a single exact MessageId when non-nil.
	MessageID *int64

	// SinceID restricts scanning to messages with MessageID > *SinceID when non-nil.
	SinceID *int64

	// MinCreatedAtMs restricts scanning to messages with CreatedAtMs >= *MinCreatedAtMs.
	MinCreatedAtMs *int64

	// MaxCreatedAtMs restricts scanning to messages with CreatedAtMs <= *MaxCreatedAtMs.
	MaxCreatedAtMs *int64
}

// IsEmpty reports whether the combined time bounds are unsatisfiable (min > max).
func (b ArchiveScanBounds) IsEmpty() bool {
	return b.MinCreatedAtMs != nil && b.MaxCreatedAtMs != nil && *b.MinCreatedAtMs > *b.MaxCreatedAtMs
}

// ArchiveScanBoundsFromQuery extracts partition-pruning bounds from q's message filter
// evaluated at now.
func ArchiveScanBoundsFromQuery(q Query, now core.TimestampMs) ArchiveScanBounds {
	if q.Messages == nil {
		return ArchiveScanBounds{}
	}
	return ArchiveScanBoundsFromFilter(*q.Messages, now)
}

// ArchiveScanBoundsFromFilter extracts partition-pruning bounds from filter at now.
func ArchiveScanBoundsFromFilter(filter MessageFilter, now core.TimestampMs) ArchiveScanBounds {
	var bounds ArchiveScanBounds

	if filter.SinceID != nil {
		id := filter.SinceID.Int64()
		bounds.SinceID = &id
	}

	if filter.CreatedAfterMs != nil {
		v := filter.CreatedAfterMs.Int64()
		bounds.MinCreatedAtMs = &v
	}
	if filter.MaxAgeSeconds != nil {
		cutoff := MaxAgeCutoffMs(now, *filter.MaxAgeSeconds)
		if bounds.MinCreatedAtMs == nil || cutoff > *bounds.MinCreatedAtMs {
			bounds.MinCreatedAtMs = &cutoff
		}
	}

	if filter.CreatedBeforeMs != nil {
		v := filter.CreatedBeforeMs.Int64()
		bounds.MaxCreatedAtMs = &v
	}
	if filter.MinAgeSeconds != nil && *filter.MinAgeSeconds > 0 {
		cutoff := AgeCutoffMs(now, *filter.MinAgeSeconds)
		if bounds.MaxCreatedAtMs == nil || cutoff < *bounds.MaxCreatedAtMs {
			bounds.MaxCreatedAtMs = &cutoff
		}
	}

	return bounds
}
