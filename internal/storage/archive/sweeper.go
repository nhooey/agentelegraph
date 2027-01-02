package archive

import (
	"context"
	"errors"
	"fmt"
	"math"
	"strings"
	"sync"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

// SweeperOptions configures a two-phase archival and compaction Sweeper.
type SweeperOptions struct {
	Store                  *bbolt.BboltStore
	ArchiveDir             string
	Policy                 retention.Policy
	CompactAfterArchive    bool
	CompactMinReclaimRatio float64
	CompactTxMaxSize       int64
	Now                    func() time.Time

	// AfterPhase1Hook is an optional fault-injection hook invoked after Phase 1
	// (all affected monthly partitions and manifests sealed and fsynced on disk)
	// and before Phase 2 (atomic deletion of sealed IDs from BboltStore).
	// Returning a non-nil error aborts Phase 2 and Phase 3 so tests can simulate
	// a crash between Phase 1 and Phase 2 deterministically.
	AfterPhase1Hook func(sealed []core.MessageRecord, manifests []PartitionManifest) error
}

// SweepResult captures structured telemetry from a single archival sweep.
type SweepResult struct {
	Plan              retention.PlanResult
	ArchivedCount     int
	DeletedCount      int
	SkippedCount      int
	PartitionsUpdated []PartitionManifest
	ActiveBytesBefore int64
	ActiveBytesAfter  int64
	ReclaimRatio      float64
	Compacted         bool
}

// Sweeper orchestrates strict two-phase archival from a BboltStore into monthly
// compressed partitions followed by optional bbolt.Compact freelist reclamation.
type Sweeper struct {
	mu                     sync.Mutex
	store                  *bbolt.BboltStore
	writer                 *Writer
	policy                 retention.Policy
	compactAfterArchive    bool
	compactMinReclaimRatio float64
	compactTxMaxSize       int64
	now                    func() time.Time
	afterPhase1Hook        func(sealed []core.MessageRecord, manifests []PartitionManifest) error
}

// NewSweeper validates opts and returns a ready Sweeper.
func NewSweeper(opts SweeperOptions) (*Sweeper, error) {
	if opts.Store == nil {
		return nil, errors.New("archive sweeper requires a non-nil BboltStore")
	}
	if strings.TrimSpace(opts.ArchiveDir) == "" {
		return nil, errors.New("archive sweeper requires a non-empty ArchiveDir")
	}
	if math.IsNaN(opts.CompactMinReclaimRatio) || math.IsInf(opts.CompactMinReclaimRatio, 0) ||
		opts.CompactMinReclaimRatio < 0 || opts.CompactMinReclaimRatio > 1 {
		return nil, fmt.Errorf("compact_min_reclaim_ratio (%v) must be in [0, 1]", opts.CompactMinReclaimRatio)
	}
	nowFn := opts.Now
	if nowFn == nil {
		nowFn = time.Now
	}
	return &Sweeper{
		store:                  opts.Store,
		writer:                 NewWriter(opts.ArchiveDir),
		policy:                 opts.Policy,
		compactAfterArchive:    opts.CompactAfterArchive,
		compactMinReclaimRatio: opts.CompactMinReclaimRatio,
		compactTxMaxSize:       opts.CompactTxMaxSize,
		now:                    nowFn,
		afterPhase1Hook:        opts.AfterPhase1Hook,
	}, nil
}

// DryRun evaluates the retention policy against the active store without writing
// archive files, deleting messages from BboltStore, or running bbolt.Compact.
func (s *Sweeper) DryRun() (SweepResult, error) {
	result, _, err := s.planSweep()
	return result, err
}

func (s *Sweeper) planSweep() (SweepResult, uint64, error) {
	nowMs, err := core.NewTimestampMs(s.now().UTC().UnixMilli())
	if err != nil {
		return SweepResult{}, 0, fmt.Errorf("current timestamp: %w", err)
	}

	fileSizeBefore, err := s.store.FileSize()
	if err != nil {
		return SweepResult{}, 0, err
	}

	snapshot := s.store.State()
	candidates := make([]retention.Candidate, 0, len(snapshot.Messages))
	for _, msg := range snapshot.Messages {
		candidates = append(candidates, retention.Candidate{
			Message:   msg,
			SizeBytes: estimateMessageBytes(msg),
		})
	}
	activeStats := retention.ActiveStatsFromCandidates(candidates)

	plan := s.policy.PlanArchival(retention.PlanInput{
		Now:        nowMs,
		Active:     activeStats,
		Candidates: candidates,
	})

	result := SweepResult{
		Plan:              plan,
		ActiveBytesBefore: fileSizeBefore,
		ActiveBytesAfter:  fileSizeBefore,
		ReclaimRatio:      computeReclaimRatio(plan.ReclaimedBytes, activeStats.TotalBytes, fileSizeBefore),
	}
	return result, activeStats.TotalBytes, nil
}

// Sweep executes one strict two-phase archival cycle:
//   - Plan eligible terminal messages using the pure retention.Policy.
//   - Phase 1: seal and fsync all affected monthly partitions + manifests on disk.
//   - Phase 2: atomically compare-and-delete only unchanged sealed MessageId keys from BboltStore.
//   - Phase 3: run BboltStore.Compact when enabled and reclaimed ratio meets threshold.
func (s *Sweeper) Sweep() (SweepResult, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	result, totalPayloadBytes, err := s.planSweep()
	if err != nil {
		return SweepResult{}, err
	}
	plan := result.Plan
	if len(plan.Selected) == 0 {
		return result, nil
	}

	selectedMsgs := make([]core.MessageRecord, len(plan.Selected))
	for i, sel := range plan.Selected {
		selectedMsgs[i] = sel.Message
	}

	// Phase 1: seal and fsync all affected monthly partitions + manifests on disk.
	manifests, err := s.writer.SealMessages(selectedMsgs)
	if err != nil {
		return result, err
	}
	result.ArchivedCount = len(selectedMsgs)
	result.PartitionsUpdated = manifests

	// Optional fault-injection hook for deterministic Phase 1 -> Phase 2 crash testing.
	if s.afterPhase1Hook != nil {
		if err := s.afterPhase1Hook(selectedMsgs, manifests); err != nil {
			return result, err
		}
	}

	// Phase 2: atomically compare-and-delete only sealed records whose active state has
	// not changed since planning (preserving concurrent post-delivery acks or resolved
	// outbound notifications).
	deletedCount, skippedIDs, err := s.store.DeleteMessagesIfUnchanged(selectedMsgs)
	if err != nil {
		return result, err
	}
	result.DeletedCount = deletedCount
	result.SkippedCount = len(skippedIDs)

	deletedBytes := plan.ReclaimedBytes
	if len(skippedIDs) > 0 {
		skippedSet := make(map[core.MessageId]struct{}, len(skippedIDs))
		for _, id := range skippedIDs {
			skippedSet[id] = struct{}{}
		}
		deletedBytes = 0
		for _, sel := range plan.Selected {
			if _, skipped := skippedSet[sel.Message.ID]; !skipped {
				deletedBytes += sel.SizeBytes
			}
		}
	}

	reclaimRatio := computeReclaimRatio(deletedBytes, totalPayloadBytes, result.ActiveBytesBefore)
	result.ReclaimRatio = reclaimRatio

	// Phase 3: trigger bbolt.Compact when enabled and reclaimed ratio meets threshold.
	if deletedCount > 0 && s.compactAfterArchive && reclaimRatio >= s.compactMinReclaimRatio {
		if err := s.store.Compact(s.compactTxMaxSize); err != nil {
			return result, err
		}
		result.Compacted = true
	}

	fileSizeAfter, err := s.store.FileSize()
	if err != nil {
		return result, err
	}
	result.ActiveBytesAfter = fileSizeAfter
	return result, nil
}

// Run executes periodic sweeps on interval until ctx is canceled.
func (s *Sweeper) Run(ctx context.Context, interval time.Duration, onResult func(SweepResult, error)) {
	if interval <= 0 {
		return
	}
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			res, err := s.Sweep()
			if onResult != nil {
				onResult(res, err)
			}
		}
	}
}

func computeReclaimRatio(reclaimedBytes, totalPayloadBytes uint64, fileSizeBefore int64) float64 {
	if reclaimedBytes == 0 {
		return 0
	}
	var ratio float64
	if fileSizeBefore > 0 {
		ratio = float64(reclaimedBytes) / float64(fileSizeBefore)
	}
	if totalPayloadBytes > 0 {
		payloadRatio := float64(reclaimedBytes) / float64(totalPayloadBytes)
		if payloadRatio > ratio {
			ratio = payloadRatio
		}
	}
	if ratio > 1 {
		return 1
	}
	return ratio
}

func estimateMessageBytes(msg core.MessageRecord) uint64 {
	// Approximate serialized bbolt JSON value footprint without allocating a full marshal.
	const baseOverhead = 256
	n := uint64(baseOverhead + len(msg.Body) + len(msg.FromSession.String()) + len(msg.ToSession.String()))
	if msg.ThreadID != nil {
		n += uint64(len(*msg.ThreadID))
	}
	if msg.IdempotencyKey != nil {
		n += uint64(len(msg.IdempotencyKey.String()))
	}
	if msg.AckNote != nil {
		n += uint64(len(*msg.AckNote))
	}
	for k, v := range msg.Metadata {
		n += uint64(len(k) + len(v) + 6)
	}
	if msg.OriginNode != nil {
		n += uint64(len(msg.OriginNode.String()))
	}
	if msg.EnvelopeID != nil {
		n += uint64(len(msg.EnvelopeID.String()))
	}
	return n
}
