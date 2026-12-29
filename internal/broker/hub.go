package broker

import (
	"sync"
	"sync/atomic"

	"github.com/nhooey/agentelegraph/internal/core"
)

type activeWaiter struct {
	generation      uint64
	ownerMCPSession *string
	notifyCh        chan struct{}
	cancelCh        chan struct{}
	cancelOnce      sync.Once
	cancelled       atomic.Bool
}

func (w *activeWaiter) cancel() {
	w.cancelled.Store(true)
	w.cancelOnce.Do(func() { close(w.cancelCh) })
}

func (w *activeWaiter) isCancelled() bool {
	return w.cancelled.Load()
}

func (w *activeWaiter) notify() {
	select {
	case w.notifyCh <- struct{}{}:
	default:
	}
}

type activeReplyWaiter struct {
	id               uint64
	ownerMCPSession  *string
	expectedPeer     core.SessionId
	expectedThreadID *string
	notifyCh         chan struct{}
	cancelCh         chan struct{}
	cancelOnce       sync.Once
	cancelled        atomic.Bool
}

func (w *activeReplyWaiter) cancel() {
	w.cancelled.Store(true)
	w.cancelOnce.Do(func() { close(w.cancelCh) })
}

func (w *activeReplyWaiter) isCancelled() bool {
	return w.cancelled.Load()
}

func (w *activeReplyWaiter) notify() {
	select {
	case w.notifyCh <- struct{}{}:
	default:
	}
}

func (w *activeReplyWaiter) matches(fromSession core.SessionId, normalizedThread *string) bool {
	if w.isCancelled() || w.expectedPeer != fromSession {
		return false
	}
	if w.expectedThreadID == nil {
		return true
	}
	return normalizedThread != nil && *normalizedThread == *w.expectedThreadID
}

type deliveryNotifierEntry struct {
	notifyCh chan struct{}
	waiters  int
}

// WaiterGuard is an RAII handle for a single active parked wait listener on a session.
// Call Close() (typically via defer) to remove the entry unless already superseded.
type WaiterGuard struct {
	hub        *WakeupHub
	sessionID  core.SessionId
	generation uint64
	waiter     *activeWaiter
	closeOnce  sync.Once
}

// NotifyCh returns the channel signaled when a new message arrives for this session.
func (g *WaiterGuard) NotifyCh() <-chan struct{} {
	return g.waiter.notifyCh
}

// CancelCh returns a channel closed when this waiter is cancelled or superseded.
func (g *WaiterGuard) CancelCh() <-chan struct{} {
	return g.waiter.cancelCh
}

// IsCancelled reports whether this waiter has been cancelled or superseded.
func (g *WaiterGuard) IsCancelled() bool {
	return g.waiter.isCancelled()
}

// Close removes this waiter from WakeupHub if it is still the active generation.
func (g *WaiterGuard) Close() {
	g.closeOnce.Do(func() {
		g.hub.mu.Lock()
		defer g.hub.mu.Unlock()
		if cur, ok := g.hub.waiters[g.sessionID]; ok && cur.generation == g.generation {
			delete(g.hub.waiters, g.sessionID)
		}
	})
}

// ReplyWaiterGuard is an RAII handle for a non-superseding scoped reply waiter belonging
// to a synchronous send(..., wait_reply_seconds) call.
type ReplyWaiterGuard struct {
	hub       *WakeupHub
	sessionID core.SessionId
	id        uint64
	waiter    *activeReplyWaiter
	closeOnce sync.Once
}

// NotifyCh returns the channel signaled when a matching reply arrives.
func (g *ReplyWaiterGuard) NotifyCh() <-chan struct{} {
	return g.waiter.notifyCh
}

// CancelCh returns a channel closed when this reply waiter is cancelled.
func (g *ReplyWaiterGuard) CancelCh() <-chan struct{} {
	return g.waiter.cancelCh
}

// IsCancelled reports whether this reply waiter has been cancelled.
func (g *ReplyWaiterGuard) IsCancelled() bool {
	return g.waiter.isCancelled()
}

// Close removes only this reply waiter without disturbing general or sibling waiters.
func (g *ReplyWaiterGuard) Close() {
	g.closeOnce.Do(func() {
		g.hub.mu.Lock()
		defer g.hub.mu.Unlock()
		entries := g.hub.replyWaiters[g.sessionID]
		if len(entries) == 0 {
			return
		}
		kept := entries[:0]
		for _, e := range entries {
			if e.id != g.id {
				kept = append(kept, e)
			}
		}
		if len(kept) == 0 {
			delete(g.hub.replyWaiters, g.sessionID)
		} else {
			g.hub.replyWaiters[g.sessionID] = kept
		}
	})
}

// DeliveryGuard is an RAII subscription to a session's in-broker delivery handoff broadcast.
type DeliveryGuard struct {
	hub       *WakeupHub
	sessionID core.SessionId
	closeOnce sync.Once
}

// NotifyCh returns the current broadcast channel that closes on the next NotifyDelivery call.
func (g *DeliveryGuard) NotifyCh() <-chan struct{} {
	g.hub.mu.Lock()
	defer g.hub.mu.Unlock()
	if entry, ok := g.hub.deliveryNotifiers[g.sessionID]; ok {
		return entry.notifyCh
	}
	ch := make(chan struct{})
	close(ch)
	return ch
}

// Close decrements the session's delivery subscriber count and cleans up when zero.
func (g *DeliveryGuard) Close() {
	g.closeOnce.Do(func() {
		g.hub.mu.Lock()
		defer g.hub.mu.Unlock()
		if entry, ok := g.hub.deliveryNotifiers[g.sessionID]; ok {
			entry.waiters--
			if entry.waiters <= 0 {
				delete(g.hub.deliveryNotifiers, g.sessionID)
			}
		}
	})
}

// WakeupHub coordinates in-process wakeup notifications for parked wait listeners,
// non-superseding scoped wait_reply_seconds reply waiters, and delivery handoff waiters.
type WakeupHub struct {
	mu                sync.Mutex
	waiters           map[core.SessionId]*activeWaiter
	replyWaiters      map[core.SessionId][]*activeReplyWaiter
	deliveryNotifiers map[core.SessionId]*deliveryNotifierEntry
	nextGeneration    uint64
}

// NewWakeupHub creates an empty WakeupHub.
func NewWakeupHub() *WakeupHub {
	return &WakeupHub{
		waiters:           make(map[core.SessionId]*activeWaiter),
		replyWaiters:      make(map[core.SessionId][]*activeReplyWaiter),
		deliveryNotifiers: make(map[core.SessionId]*deliveryNotifierEntry),
	}
}

// RegisterWaiter registers a new active waiter for sessionID, superseding and cancelling
// any previously registered waiter for the same session.
func (h *WakeupHub) RegisterWaiter(sessionID core.SessionId) *WaiterGuard {
	return h.RegisterWaiterWithOwner(sessionID, nil)
}

// RegisterWaiterWithOwner registers a new active waiter for sessionID tagged with an optional
// owning Mcp-Session-Id, superseding and cancelling any previous waiter for sessionID.
func (h *WakeupHub) RegisterWaiterWithOwner(sessionID core.SessionId, ownerMCPSessionID *string) *WaiterGuard {
	w := &activeWaiter{
		ownerMCPSession: cloneStrPtr(ownerMCPSessionID),
		notifyCh:        make(chan struct{}, 1),
		cancelCh:        make(chan struct{}),
	}

	h.mu.Lock()
	h.nextGeneration++
	w.generation = h.nextGeneration
	prev := h.waiters[sessionID]
	h.waiters[sessionID] = w
	h.mu.Unlock()

	if prev != nil {
		prev.cancel()
	}

	return &WaiterGuard{
		hub:        h,
		sessionID:  sessionID,
		generation: w.generation,
		waiter:     w,
	}
}

// RegisterReplyWaiter registers a non-superseding scoped reply waiter for sender expecting
// a reply from expectedPeer (optionally scoped to expectedThreadID).
func (h *WakeupHub) RegisterReplyWaiter(sender, expectedPeer core.SessionId, expectedThreadID *string) *ReplyWaiterGuard {
	return h.RegisterReplyWaiterWithOwner(sender, expectedPeer, expectedThreadID, nil)
}

// RegisterReplyWaiterWithOwner registers a non-superseding scoped reply waiter tagged with
// an optional owning Mcp-Session-Id.
func (h *WakeupHub) RegisterReplyWaiterWithOwner(sender, expectedPeer core.SessionId, expectedThreadID, ownerMCPSessionID *string) *ReplyWaiterGuard {
	rw := &activeReplyWaiter{
		ownerMCPSession:  cloneStrPtr(ownerMCPSessionID),
		expectedPeer:     expectedPeer,
		expectedThreadID: core.NormalizeOptionalText(expectedThreadID),
		notifyCh:         make(chan struct{}, 1),
		cancelCh:         make(chan struct{}),
	}

	h.mu.Lock()
	h.nextGeneration++
	rw.id = h.nextGeneration
	h.replyWaiters[sender] = append(h.replyWaiters[sender], rw)
	h.mu.Unlock()

	return &ReplyWaiterGuard{
		hub:       h,
		sessionID: sender,
		id:        rw.id,
		waiter:    rw,
	}
}

// NotifyReplyWaiters wakes any active scoped reply waiters on toSession expecting a reply
// from fromSession on threadID, returning true if at least one reply waiter was woken.
func (h *WakeupHub) NotifyReplyWaiters(toSession, fromSession core.SessionId, threadID *string) bool {
	normThread := core.NormalizeOptionalText(threadID)

	h.mu.Lock()
	var matched []*activeReplyWaiter
	for _, rw := range h.replyWaiters[toSession] {
		if rw.matches(fromSession, normThread) {
			matched = append(matched, rw)
		}
	}
	h.mu.Unlock()

	for _, rw := range matched {
		rw.notify()
	}
	return len(matched) > 0
}

// Notify wakes the active general waiter for sessionID if a non-cancelled one is parked.
func (h *WakeupHub) Notify(sessionID core.SessionId) bool {
	h.mu.Lock()
	w := h.waiters[sessionID]
	h.mu.Unlock()

	if w != nil && !w.isCancelled() {
		w.notify()
		return true
	}
	return false
}

// CancelWaiter cancels the active waiter and any scoped reply waiters for sessionID.
func (h *WakeupHub) CancelWaiter(sessionID core.SessionId) bool {
	h.mu.Lock()
	w := h.waiters[sessionID]
	delete(h.waiters, sessionID)
	rws := h.replyWaiters[sessionID]
	delete(h.replyWaiters, sessionID)
	h.mu.Unlock()

	cancelled := false
	if w != nil {
		w.cancel()
		cancelled = true
	}
	for _, rw := range rws {
		rw.cancel()
		cancelled = true
	}
	return cancelled
}

// CancelWaiterIfOwner cancels any active waiter or scoped reply waiters for sessionID owned
// by mcpSessionID, leaving waiters owned by other connections untouched.
func (h *WakeupHub) CancelWaiterIfOwner(sessionID core.SessionId, mcpSessionID string) bool {
	h.mu.Lock()
	var removedWaiter *activeWaiter
	if w, ok := h.waiters[sessionID]; ok && w.ownerMCPSession != nil && *w.ownerMCPSession == mcpSessionID {
		removedWaiter = w
		delete(h.waiters, sessionID)
	}
	var removedReplies []*activeReplyWaiter
	if entries := h.replyWaiters[sessionID]; len(entries) > 0 {
		kept := entries[:0]
		for _, rw := range entries {
			if rw.ownerMCPSession != nil && *rw.ownerMCPSession == mcpSessionID {
				removedReplies = append(removedReplies, rw)
			} else {
				kept = append(kept, rw)
			}
		}
		if len(kept) == 0 {
			delete(h.replyWaiters, sessionID)
		} else {
			h.replyWaiters[sessionID] = kept
		}
	}
	h.mu.Unlock()

	cancelled := false
	if removedWaiter != nil {
		removedWaiter.cancel()
		cancelled = true
	}
	for _, rw := range removedReplies {
		rw.cancel()
		cancelled = true
	}
	return cancelled
}

// CancelAllWaiters cancels all active waiters and scoped reply waiters across all sessions,
// returning the total number cancelled.
func (h *WakeupHub) CancelAllWaiters() int {
	h.mu.Lock()
	waiters := h.waiters
	h.waiters = make(map[core.SessionId]*activeWaiter)
	replyMap := h.replyWaiters
	h.replyWaiters = make(map[core.SessionId][]*activeReplyWaiter)
	h.mu.Unlock()

	count := len(waiters)
	for _, w := range waiters {
		w.cancel()
	}
	for _, rws := range replyMap {
		count += len(rws)
		for _, rw := range rws {
			rw.cancel()
		}
	}
	return count
}

// HasActiveWaiter reports whether sessionID has a parked general waiter or non-cancelled reply waiter.
func (h *WakeupHub) HasActiveWaiter(sessionID core.SessionId) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	if w, ok := h.waiters[sessionID]; ok && !w.isCancelled() {
		return true
	}
	for _, rw := range h.replyWaiters[sessionID] {
		if !rw.isCancelled() {
			return true
		}
	}
	return false
}

// ActiveWaiterCount returns the number of currently parked general wait listeners.
func (h *WakeupHub) ActiveWaiterCount() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.waiters)
}

// ActiveWaiterIDs returns a snapshot set of all sessions holding an active general or reply waiter.
func (h *WakeupHub) ActiveWaiterIDs() map[core.SessionId]struct{} {
	h.mu.Lock()
	defer h.mu.Unlock()
	ids := make(map[core.SessionId]struct{}, len(h.waiters)+len(h.replyWaiters))
	for sid, w := range h.waiters {
		if !w.isCancelled() {
			ids[sid] = struct{}{}
		}
	}
	for sid, entries := range h.replyWaiters {
		for _, rw := range entries {
			if !rw.isCancelled() {
				ids[sid] = struct{}{}
				break
			}
		}
	}
	return ids
}

// HasMatchingWaiter reports whether toSession has a non-cancelled general waiter or a
// non-cancelled scoped reply waiter matching (fromSession, threadID).
func (h *WakeupHub) HasMatchingWaiter(toSession, fromSession core.SessionId, threadID *string) bool {
	normThread := core.NormalizeOptionalText(threadID)
	h.mu.Lock()
	defer h.mu.Unlock()
	if w, ok := h.waiters[toSession]; ok && !w.isCancelled() {
		return true
	}
	for _, rw := range h.replyWaiters[toSession] {
		if rw.matches(fromSession, normThread) {
			return true
		}
	}
	return false
}

// SubscribeDelivery subscribes to delivery handoff notifications for sessionID.
func (h *WakeupHub) SubscribeDelivery(sessionID core.SessionId) *DeliveryGuard {
	h.mu.Lock()
	entry, ok := h.deliveryNotifiers[sessionID]
	if !ok {
		entry = &deliveryNotifierEntry{
			notifyCh: make(chan struct{}),
		}
		h.deliveryNotifiers[sessionID] = entry
	}
	entry.waiters++
	h.mu.Unlock()

	return &DeliveryGuard{
		hub:       h,
		sessionID: sessionID,
	}
}

// NotifyDelivery wakes all active delivery handoff subscribers waiting on sessionID.
func (h *WakeupHub) NotifyDelivery(sessionID core.SessionId) {
	h.mu.Lock()
	entry, ok := h.deliveryNotifiers[sessionID]
	if ok {
		old := entry.notifyCh
		entry.notifyCh = make(chan struct{})
		close(old)
	}
	h.mu.Unlock()
}

func cloneStrPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}
