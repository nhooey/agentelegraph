package retention

import (
	"cmp"
	"math"
	"slices"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
)

// Candidate pairs a durable message record with its active storage footprint in bytes.
type Candidate struct {
	Message   core.MessageRecord
	SizeBytes uint64
}

// ActiveStats describes the logical active message footprint before an archival sweep.
// TotalBytes measures logical active payload bytes (commensurable with Candidate.SizeBytes),
// never raw on-disk database file size with uncompacted freelist pages.
type ActiveStats struct {
	TotalBytes    uint64
	TotalMessages uint64
}

// ActiveStatsFromCandidates computes logical ActiveStats directly from the full set of
// active message candidates.
func ActiveStatsFromCandidates(candidates []Candidate) ActiveStats {
	var totalBytes uint64
	for _, cand := range candidates {
		totalBytes += cand.SizeBytes
	}
	return ActiveStats{
		TotalBytes:    totalBytes,
		TotalMessages: uint64(len(candidates)),
	}
}

// SelectionReason describes why a candidate message was selected for archival.
type SelectionReason string

const (
	ReasonMaxAge          SelectionReason = "max_age"
	ReasonActiveBytes     SelectionReason = "max_active_bytes"
	ReasonActiveMessages  SelectionReason = "max_active_messages"
	ReasonAgeAndWatermark SelectionReason = "age_and_watermark"
	ReasonRule            SelectionReason = "rule"
)

// SelectedMessage pairs an archived candidate with the reason (and optional rule index)
// that triggered its selection.
type SelectedMessage struct {
	Message   core.MessageRecord
	SizeBytes uint64
	Reason    SelectionReason
	RuleIndex int
}

// PlanInput holds the immutable inputs to Policy.PlanArchival.
type PlanInput struct {
	Now        core.TimestampMs
	Active     ActiveStats
	Candidates []Candidate
}

// PlanResult holds the deterministic archival plan output.
type PlanResult struct {
	Selected            []SelectedMessage
	RemainingBytes      uint64
	RemainingMessages   uint64
	ReclaimedBytes      uint64
	EligibleCount       int
	ExcludedNonTerminal int
	ExcludedMinAge      int
}

// IsTerminalMessage reports whether msg is in a terminal lifecycle state safe to archive.
// Only revoked messages, delivered messages with a terminal AckState (finished/failed),
// or delivered !RequireAck messages that have not entered an in-progress ack lifecycle
// (accepted/started) are terminal. Pending, queued_for_peer, active unacknowledged
// require_ack leases, and in-progress accepted/started acks are unconditionally excluded.
func IsTerminalMessage(msg core.MessageRecord) bool {
	switch msg.Status.State() {
	case core.DeliveryStateRevoked:
		return true
	case core.DeliveryStateDelivered:
		if !msg.RequireAck {
			return msg.AckState != core.AckStateAccepted && msg.AckState != core.AckStateStarted
		}
		return msg.AckState.IsTerminal()
	default:
		return false
	}
}

// IsSessionArchivable reports whether a session record is eligible for archival.
// Active sessions are unconditionally excluded from archival.
func IsSessionArchivable(_ core.SessionRecord, _ core.TimestampMs, _ time.Duration) bool {
	return false
}

// MessageAge returns the non-negative age of msg at now (clamped to 0 if now < CreatedAt).
func MessageAge(msg core.MessageRecord, now core.TimestampMs) time.Duration {
	elapsedMs := core.ElapsedMsSince(now, msg.CreatedAt)
	const maxDurationMs = uint64(math.MaxInt64) / uint64(time.Millisecond)
	if elapsedMs >= maxDurationMs {
		return time.Duration(math.MaxInt64)
	}
	return time.Duration(elapsedMs) * time.Millisecond
}

// IsEligibleMessage reports whether msg is terminal and meets the minAge safety floor.
func IsEligibleMessage(msg core.MessageRecord, now core.TimestampMs, minAge time.Duration) bool {
	if !IsTerminalMessage(msg) {
		return false
	}
	return MessageAge(msg, now) >= minAge
}

// PlanArchival deterministically selects eligible terminal messages to archive according to p.
// It never mutates input.Candidates.
func (p Policy) PlanArchival(input PlanInput) PlanResult {
	eligible := make([]Candidate, 0, len(input.Candidates))
	excludedNonTerminal := 0
	excludedMinAge := 0

	for _, cand := range input.Candidates {
		if !IsTerminalMessage(cand.Message) {
			excludedNonTerminal++
			continue
		}
		if MessageAge(cand.Message, input.Now) < p.MinAge {
			excludedMinAge++
			continue
		}
		eligible = append(eligible, cand)
	}

	// Deterministic oldest-first ordering: CreatedAt ASC, ID ASC.
	slices.SortFunc(eligible, func(a, b Candidate) int {
		if c := cmp.Compare(a.Message.CreatedAt.Int64(), b.Message.CreatedAt.Int64()); c != 0 {
			return c
		}
		return cmp.Compare(a.Message.ID.Int64(), b.Message.ID.Int64())
	})

	logicalActive := ActiveStatsFromCandidates(input.Candidates)
	remainingBytes := input.Active.TotalBytes
	remainingMessages := input.Active.TotalMessages
	switch {
	case remainingBytes == 0 && remainingMessages == 0:
		remainingBytes = logicalActive.TotalBytes
		remainingMessages = logicalActive.TotalMessages
	case remainingMessages <= logicalActive.TotalMessages:
		// When Candidates contains the complete active message set, evaluate size
		// watermarks against logical payload bytes rather than raw file size with freelist bloat.
		remainingBytes = logicalActive.TotalBytes
		remainingMessages = logicalActive.TotalMessages
	case remainingBytes < logicalActive.TotalBytes:
		remainingBytes = logicalActive.TotalBytes
	}
	var reclaimedBytes uint64

	bytesWatermarkEnabled := p.MaxActiveBytes > 0
	countWatermarkEnabled := p.MaxActiveMessages > 0
	targetBytes := watermarkTarget(p.MaxActiveBytes, p.TargetRatio)
	targetMessages := watermarkTarget(p.MaxActiveMessages, p.TargetRatio)

	bytesPressured := bytesWatermarkEnabled && remainingBytes > p.MaxActiveBytes
	countPressured := countWatermarkEnabled && remainingMessages > p.MaxActiveMessages

	selected := make([]SelectedMessage, 0)

	for _, cand := range eligible {
		age := MessageAge(cand.Message, input.Now)

		reason, ruleIdx, ok := p.evaluateCandidate(cand.Message, age, remainingBytes, remainingMessages, bytesPressured, countPressured)
		if !ok {
			continue
		}

		selected = append(selected, SelectedMessage{
			Message:   cand.Message,
			SizeBytes: cand.SizeBytes,
			Reason:    reason,
			RuleIndex: ruleIdx,
		})

		remainingBytes = saturatingSub(remainingBytes, cand.SizeBytes)
		remainingMessages = saturatingSub(remainingMessages, 1)
		reclaimedBytes += cand.SizeBytes

		bytesPressured = bytesPressured && remainingBytes > targetBytes
		countPressured = countPressured && remainingMessages > targetMessages
	}

	return PlanResult{
		Selected:            selected,
		RemainingBytes:      remainingBytes,
		RemainingMessages:   remainingMessages,
		ReclaimedBytes:      reclaimedBytes,
		EligibleCount:       len(eligible),
		ExcludedNonTerminal: excludedNonTerminal,
		ExcludedMinAge:      excludedMinAge,
	}
}

func (p Policy) evaluateCandidate(
	msg core.MessageRecord,
	age time.Duration,
	remainingBytes uint64,
	remainingMessages uint64,
	bytesPressured bool,
	countPressured bool,
) (SelectionReason, int, bool) {
	// Evaluate optional declarative rules top-to-bottom in linear time.
	for idx, rule := range p.Rules {
		if rule.matches(msg, age, remainingBytes, remainingMessages) {
			return ReasonRule, idx, true
		}
	}

	ageTriggered := age >= p.MaxAge
	switch p.Mode {
	case ModeAll:
		if ageTriggered && (bytesPressured || countPressured) {
			return ReasonAgeAndWatermark, -1, true
		}
	default: // ModeAny
		if ageTriggered {
			return ReasonMaxAge, -1, true
		}
		if bytesPressured {
			return ReasonActiveBytes, -1, true
		}
		if countPressured {
			return ReasonActiveMessages, -1, true
		}
	}
	return "", -1, false
}

func (r CompiledRule) matches(msg core.MessageRecord, age time.Duration, remainingBytes, remainingMessages uint64) bool {
	if r.MatchSession != nil {
		if !r.MatchSession.Match(msg.FromSession.String()) && !r.MatchSession.Match(msg.ToSession.String()) {
			return false
		}
	}
	if r.MatchThread != nil {
		if msg.ThreadID == nil || !r.MatchThread.Match(*msg.ThreadID) {
			return false
		}
	}
	if r.WhenAge != nil && age < *r.WhenAge {
		return false
	}
	if r.WhenSizeBytes != nil && remainingBytes <= *r.WhenSizeBytes {
		return false
	}
	if r.WhenCount != nil && remainingMessages <= *r.WhenCount {
		return false
	}
	return true
}

func watermarkTarget(limit uint64, ratio float64) uint64 {
	if limit == 0 {
		return 0
	}
	return uint64(math.Floor(float64(limit) * ratio))
}

func saturatingSub(a, b uint64) uint64 {
	if b >= a {
		return 0
	}
	return a - b
}
