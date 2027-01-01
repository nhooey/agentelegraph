package broker

import (
	"context"
	"log/slog"
	"sync"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// DefaultUnreadAlertBatchLimit is the maximum number of due alert rows claimed per storage lock.
const DefaultUnreadAlertBatchLimit = 64

// ProcessDueUnreadAlerts atomically claims all currently due unread-timeout alerts at now in
// bounded batches, fans out notifications via notifyLocalArrival, and dispatches CloudEvents.
func (s *BrokerService) ProcessDueUnreadAlerts(ctx context.Context, now core.TimestampMs) (int, error) {
	return s.processDueAlertsOfKind(ctx, alerts.AlertSweepUnreadTimeout, now, DefaultUnreadAlertBatchLimit)
}

// ProcessDueAckExpiryAlerts atomically claims all currently due started ack-expiry alerts at now
// in bounded batches, fans out notifications via notifyLocalArrival, and dispatches CloudEvents.
func (s *BrokerService) ProcessDueAckExpiryAlerts(ctx context.Context, now core.TimestampMs) (int, error) {
	return s.processDueAlertsOfKind(ctx, alerts.AlertSweepAckExpiry, now, DefaultUnreadAlertBatchLimit)
}

func (s *BrokerService) processDueAlertsOfKind(
	ctx context.Context,
	kind alerts.AlertSweepKind,
	now core.TimestampMs,
	batchLimit int,
) (int, error) {
	if batchLimit <= 0 {
		return 0, nil
	}
	if ctx == nil {
		ctx = context.Background()
	}

	totalEnqueued := 0
	ttlSeconds := s.sessionsConfig.TTLSeconds

	type enqueuedAlert struct {
		alert    core.MessageRecord
		original *core.MessageRecord
	}

	for {
		activeListeners := s.ActiveListeners()
		s.storeMu.Lock()
		outcome, err := s.store.ClaimAndEnqueueDueAlerts(kind, storage.AlertSweepContext{
			Now:               now,
			Limit:             batchLimit,
			SessionTTLSeconds: ttlSeconds,
			ActiveListeners:   activeListeners,
		})
		var enqueued []enqueuedAlert
		if err == nil && len(outcome.Enqueued) > 0 {
			enqueued = make([]enqueuedAlert, 0, len(outcome.Enqueued))
			for _, alertMsg := range outcome.Enqueued {
				var orig *core.MessageRecord
				if origID, ok := alertOriginalMessageID(kind, alertMsg.Metadata); ok {
					if rec, getErr := s.store.GetMessage(alertMsg.ToSession, origID); getErr == nil {
						cp := rec.Clone()
						orig = &cp
					}
				}
				enqueued = append(enqueued, enqueuedAlert{
					alert:    alertMsg,
					original: orig,
				})
			}
		}
		s.storeMu.Unlock()
		if err != nil {
			return totalEnqueued, wrapError(err)
		}

		for _, sup := range outcome.Suppressed {
			slog.Debug(
				"suppressing broker alert",
				"original_message_id", sup.OriginalMessageID.Int64(),
				"from_session", sup.FromSession.String(),
				"to_session", sup.ToSession.String(),
				"alert_kind", kind.Label(),
				"reason", string(sup.Reason),
			)
		}

		for _, item := range enqueued {
			s.emitAlertEvent(ctx, kind, item.alert, item.original, now)
			s.notifyLocalArrival(ctx, item.alert, LocalArrivalContext{
				Deduplicated:           false,
				HadMatchingWaiter:      false,
				RecipientLastSeenAt:    now,
				RecipientExitedOrStale: false,
				EffectiveTTLSeconds:    ttlSeconds,
				Now:                    now,
			})
		}

		totalEnqueued += len(enqueued)
		if outcome.ClaimedCount < batchLimit {
			break
		}
	}

	return totalEnqueued, nil
}

func alertOriginalMessageID(kind alerts.AlertSweepKind, metadata map[string]string) (core.MessageId, bool) {
	switch kind {
	case alerts.AlertSweepUnreadTimeout:
		if meta, ok := alerts.ParseUnreadTimeoutAlertMeta(metadata); ok {
			return meta.OriginalMessageID, true
		}
	case alerts.AlertSweepAckExpiry:
		if meta, ok := alerts.ParseAckTimeoutAlertMeta(metadata); ok {
			return meta.OriginalMessageID, true
		}
	}
	return core.MessageId{}, false
}

func (s *BrokerService) emitAlertEvent(
	ctx context.Context,
	kind alerts.AlertSweepKind,
	alertMsg core.MessageRecord,
	original *core.MessageRecord,
	now core.TimestampMs,
) {
	switch kind {
	case alerts.AlertSweepUnreadTimeout:
		if meta, ok := alerts.ParseUnreadTimeoutAlertMeta(alertMsg.Metadata); ok {
			var notifyAfter uint64
			if original != nil && original.UnreadAlertAt != nil {
				notifyAfter = core.ElapsedMsSince(*original.UnreadAlertAt, original.CreatedAt) / 1_000
			}
			if notifyAfter == 0 {
				notifyAfter = s.messagesConfig.DefaultUnreadAlertAfterSeconds
			}
			if notifyAfter == 0 {
				notifyAfter = max(meta.WaitedSeconds, 1)
			}
			ageMs := meta.WaitedSeconds * 1_000
			if original != nil {
				ageMs = core.ElapsedMsSince(now, original.CreatedAt)
			}
			env, err := s.eventBuilder.AlertUnreadTimeout(eventlog.AlertUnreadTimeoutData{
				MessageID:          meta.OriginalMessageID.Int64(),
				FromSession:        alertMsg.ToSession.String(),
				ToSession:          meta.OriginalToSession.String(),
				ThreadID:           cloneStrPtr(alertMsg.ThreadID),
				NotifyAfterSeconds: notifyAfter,
				AgeMs:              ageMs,
			})
			s.emitEnvelope(ctx, env, err)
		}
	case alerts.AlertSweepAckExpiry:
		if meta, ok := alerts.ParseAckTimeoutAlertMeta(alertMsg.Metadata); ok {
			var ackTimeout uint64
			if original != nil && original.AckTimeoutSeconds != nil {
				ackTimeout = *original.AckTimeoutSeconds
			}
			if ackTimeout == 0 {
				ackTimeout = s.messagesConfig.DefaultAckTimeoutSeconds
			}
			if ackTimeout == 0 {
				ackTimeout = max(meta.WaitedSeconds, 1)
			}
			var deliveryAttempt uint32 = 1
			redeliveryEligible := false
			if original != nil {
				if original.DeliveryAttempts > 0 {
					deliveryAttempt = original.DeliveryAttempts
				}
				redeliveryEligible = s.redeliveryPolicy().ShouldRequeue(*original, now)
			}
			env, err := s.eventBuilder.AlertAckExpiry(eventlog.AlertAckExpiryData{
				MessageID:          meta.OriginalMessageID.Int64(),
				FromSession:        alertMsg.ToSession.String(),
				ToSession:          meta.OriginalToSession.String(),
				ThreadID:           cloneStrPtr(alertMsg.ThreadID),
				AckState:           string(meta.AckState),
				AckTimeoutSeconds:  ackTimeout,
				DeliveryAttempt:    deliveryAttempt,
				RedeliveryEligible: redeliveryEligible,
			})
			s.emitEnvelope(ctx, env, err)
		}
	}
}

// AlertSweeper supervises the background goroutine polling for due unread-timeout and
// ack-expiry alerts, draining cleanly via context.Context and sync.WaitGroup on shutdown.
type AlertSweeper struct {
	broker   *BrokerService
	interval time.Duration
	cancel   context.CancelFunc
	wg       sync.WaitGroup
}

// StartAlertSweeper starts a supervised AlertSweeper goroutine polling every
// messages.unread_alert_poll_interval_ms until ctx, Stop(), or broker shutdown cancels it.
func (s *BrokerService) StartAlertSweeper(ctx context.Context) *AlertSweeper {
	if ctx == nil {
		ctx = context.Background()
	}
	pollMs := s.messagesConfig.UnreadAlertPollIntervalMs
	if pollMs == 0 {
		pollMs = 1
	}
	interval := time.Duration(pollMs) * time.Millisecond
	sweepCtx, cancel := context.WithCancel(ctx)
	sweeper := &AlertSweeper{
		broker:   s,
		interval: interval,
		cancel:   cancel,
	}
	sweeper.wg.Add(1)
	go sweeper.run(sweepCtx)
	return sweeper
}

func (a *AlertSweeper) run(ctx context.Context) {
	defer a.wg.Done()
	ticker := time.NewTicker(a.interval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return
		case <-a.broker.shutdownCtx.Done():
			return
		case <-ticker.C:
			now, err := a.broker.clock.NowMs()
			if err != nil {
				slog.Warn("alert sweeper failed to read broker clock", "error", err)
				continue
			}
			if _, err := a.broker.ProcessDueUnreadAlerts(ctx, now); err != nil {
				slog.Warn("unread alert sweeper tick failed", "error", err)
			}
			if _, err := a.broker.ProcessDueAckExpiryAlerts(ctx, now); err != nil {
				slog.Warn("ack expiry alert sweeper tick failed", "error", err)
			}
		}
	}
}

// Stop cancels the sweeper loop and waits for the goroutine to exit cleanly.
func (a *AlertSweeper) Stop() {
	a.cancel()
	a.wg.Wait()
}

// Wait blocks until the sweeper goroutine has exited.
func (a *AlertSweeper) Wait() {
	a.wg.Wait()
}
