package storage_test

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	bolt "go.etcd.io/bbolt"
	"pgregory.net/rapid"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

type fedEnvelopeKey struct {
	originNode core.NodeId
	envelopeID core.EnvelopeId
}

var (
	diffSessionPool = []string{"alice", "bob", "carol", "dave", "bot"}
	diffRemotePool  = []string{"remote-a@node-b", "remote-b@node-c"}
	diffVendorPool  = []string{"codex", "claude", "agy", "opencode", "static"}
	diffThreadPool  = []string{"t-alpha", "t-beta", "t-gamma"}
	diffMcpIDPool   = []string{"mcp-1", "mcp-2", "mcp-3", "mcp-4"}
	diffNodePool    = []string{"node-a", "node-b"}
	diffIdemPool    = []string{"idem-1", "idem-2", "idem-3"}
)

type bboltDiffMachine struct {
	mem               *storage.InMemoryStore
	boltStore         *bbolt.BboltStore
	sut               storage.BrokerStore
	dir               string
	dbPath            string
	nowMs             int64
	ttlSeconds        uint64
	nextSecret        int
	nextEnvCounter    uint64
	sessionSecrets    map[core.SessionId]core.SessionSecret
	knownMsgIDs       []core.MessageId
	knownFedEnvelopes []fedEnvelopeKey
	stepCount         int
	snapshotSeq       int
	disableLifecycle  bool
}

func newBboltDiffMachine(tb testing.TB, opts *bolt.Options, wrapSUT func(*bbolt.BboltStore) storage.BrokerStore) *bboltDiffMachine {
	tb.Helper()
	dir := tb.TempDir()
	dbPath := filepath.Join(dir, "broker.bbolt")
	bs, err := bbolt.Open(dbPath, opts)
	if err != nil {
		tb.Fatalf("bbolt.Open: %v", err)
	}
	var sut storage.BrokerStore = bs
	if wrapSUT != nil {
		sut = wrapSUT(bs)
	}
	return &bboltDiffMachine{
		mem:            storage.NewInMemoryStore(),
		boltStore:      bs,
		sut:            sut,
		dir:            dir,
		dbPath:         dbPath,
		nowMs:          1_000_000,
		ttlSeconds:     60,
		sessionSecrets: map[core.SessionId]core.SessionSecret{},
	}
}

func (m *bboltDiffMachine) close() {
	if m.boltStore != nil {
		_ = m.boltStore.Close()
		m.boltStore = nil
	}
}

func (m *bboltDiffMachine) now(t *rapid.T) core.TimestampMs {
	ts, err := core.NewTimestampMs(m.nowMs)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", m.nowMs, err)
	}
	return ts
}

func (m *bboltDiffMachine) genSessionID(t *rapid.T, label string) core.SessionId {
	raw := rapid.SampledFrom(diffSessionPool).Draw(t, label)
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) genRemoteSessionID(t *rapid.T, label string) core.SessionId {
	raw := rapid.SampledFrom(diffRemotePool).Draw(t, label)
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) genNextSecret(t *rapid.T) core.SessionSecret {
	m.nextSecret++
	sec, err := core.ParseSessionSecret(fmt.Sprintf("sec-%04d", m.nextSecret))
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	return sec
}

func (m *bboltDiffMachine) genVendor(t *rapid.T, label string) core.ClientVendor {
	raw := rapid.SampledFrom(diffVendorPool).Draw(t, label)
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func (m *bboltDiffMachine) genNodeID(t *rapid.T, label string) core.NodeId {
	raw := rapid.SampledFrom(diffNodePool).Draw(t, label)
	n, err := core.ParseNodeId(raw)
	if err != nil {
		t.Fatalf("ParseNodeId(%q): %v", raw, err)
	}
	return n
}

func (m *bboltDiffMachine) genOptionalThread(t *rapid.T, label string) *string {
	if !rapid.Bool().Draw(t, label+"_present") {
		return nil
	}
	s := rapid.SampledFrom(diffThreadPool).Draw(t, label)
	return &s
}

func (m *bboltDiffMachine) genOptionalMetadata(t *rapid.T, label string) map[string]string {
	if !rapid.Bool().Draw(t, label+"_present") {
		return nil
	}
	n := rapid.IntRange(1, 2).Draw(t, label+"_len")
	out := make(map[string]string, n)
	for i := range n {
		k := rapid.SampledFrom([]string{"role", "tag", "priority"}).Draw(t, fmt.Sprintf("%s_k_%d", label, i))
		v := rapid.SampledFrom([]string{"a", "b", "high"}).Draw(t, fmt.Sprintf("%s_v_%d", label, i))
		out[k] = v
	}
	return out
}

func (m *bboltDiffMachine) genRedeliveryPolicy(t *rapid.T) core.RedeliveryPolicy {
	if rapid.Bool().Draw(t, "redelivery_enabled") {
		maxAttempts := uint32(rapid.IntRange(2, 4).Draw(t, "max_attempts"))
		return core.EnabledRedeliveryPolicy(maxAttempts)
	}
	return core.DisabledRedeliveryPolicy()
}

func (m *bboltDiffMachine) genKnownOrSyntheticMsgID(t *rapid.T, label string) core.MessageId {
	if len(m.knownMsgIDs) > 0 && rapid.IntRange(0, 4).Draw(t, label+"_pick_known") > 0 {
		return rapid.SampledFrom(m.knownMsgIDs).Draw(t, label)
	}
	raw := rapid.Int64Range(1, 50).Draw(t, label+"_synthetic")
	id, err := core.NewMessageId(raw)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) recordMsgID(id core.MessageId) {
	if !slices.Contains(m.knownMsgIDs, id) {
		m.knownMsgIDs = append(m.knownMsgIDs, id)
	}
}

func (m *bboltDiffMachine) genActiveListeners(t *rapid.T, label string) map[core.SessionId]struct{} {
	out := make(map[core.SessionId]struct{})
	for _, raw := range diffSessionPool {
		if rapid.Bool().Draw(t, label+"_"+raw) {
			id, err := core.ParseSessionId(raw)
			if err != nil {
				t.Fatalf("ParseSessionId(%q): %v", raw, err)
			}
			out[id] = struct{}{}
		}
	}
	return out
}

// --- State machine actions ---

func (m *bboltDiffMachine) Register(t *rapid.T) {
	m.stepCount++
	sid := m.genSessionID(t, "reg_sid")
	vendor := m.genVendor(t, "reg_vendor")
	mode := rapid.SampledFrom([]core.RegisterMode{
		core.RegisterModeListen,
		core.RegisterModeOnDemand,
		core.RegisterModeSendOnly,
	}).Draw(t, "reg_mode")

	secretChoice := rapid.IntRange(0, 2).Draw(t, "reg_secret_choice")
	var provided *core.SessionSecret
	if existingSec, ok := m.sessionSecrets[sid]; ok {
		switch secretChoice {
		case 0:
			cp := existingSec
			provided = &cp
		case 1:
			wrong, _ := core.ParseSessionSecret("wrong-secret")
			provided = &wrong
		}
	}

	var desc *string
	if rapid.Bool().Draw(t, "reg_has_desc") {
		d := rapid.SampledFrom([]string{"worker", "reviewer", "   "}).Draw(t, "reg_desc")
		desc = &d
	}
	var convID *string
	if rapid.Bool().Draw(t, "reg_has_conv") {
		c := rapid.SampledFrom([]string{"conv-1", "conv-2"}).Draw(t, "reg_conv")
		convID = &c
	}

	workspace := rapid.SampledFrom([]string{"/repo/app", "/repo/other", "  /repo/app  "}).Draw(t, "reg_ws")
	in := core.RegisterInput{
		SessionID:             sid,
		Vendor:                vendor,
		Workspace:             workspace,
		Mode:                  mode,
		Description:           desc,
		ConversationID:        convID,
		Metadata:              m.genOptionalMetadata(t, "reg_meta"),
		SupportsClaudeChannel: rapid.Bool().Draw(t, "reg_claude_ch"),
		GeneratedSecret:       m.genNextSecret(t),
		ProvidedSecret:        provided,
		HasActiveListener:     rapid.Bool().Draw(t, "reg_active_listener"),
		SessionTTLSeconds:     m.ttlSeconds,
		Now:                   m.now(t),
	}

	want, wantErr := m.mem.Register(in)
	got, gotErr := m.sut.Register(in)
	assertSameError(t, "Register", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "Register", want, got)
		m.sessionSecrets[sid] = want.SessionSecret
	}
}

func (m *bboltDiffMachine) MarkSessionExited(t *rapid.T) {
	m.stepCount++
	sid := m.genSessionID(t, "exit_sid")
	now := m.now(t)
	want, wantErr := m.mem.MarkSessionExited(sid, now)
	got, gotErr := m.sut.MarkSessionExited(sid, now)
	assertSameError(t, "MarkSessionExited", wantErr, gotErr)
	assertDeepEqual(t, "MarkSessionExited", want, got)
}

func (m *bboltDiffMachine) buildSendInput(t *rapid.T, prefix string) core.SendMessageInput {
	from := m.genSessionID(t, prefix+"_from")
	to := m.genSessionID(t, prefix+"_to")
	requireAck := rapid.Bool().Draw(t, prefix+"_require_ack")
	var ackTimeout *uint64
	if requireAck {
		v := uint64(rapid.IntRange(5, 30).Draw(t, prefix+"_ack_timeout"))
		ackTimeout = &v
	}
	var unreadAlertAt *core.TimestampMs
	if rapid.Bool().Draw(t, prefix+"_unread_alert") {
		at := m.now(t).SaturatingAddSecs(uint64(rapid.IntRange(5, 30).Draw(t, prefix+"_alert_delay")))
		unreadAlertAt = &at
	}
	var idem *core.IdempotencyKey
	if rapid.Bool().Draw(t, prefix+"_has_idem") {
		raw := rapid.SampledFrom(diffIdemPool).Draw(t, prefix+"_idem")
		k, err := core.ParseIdempotencyKey(raw)
		if err != nil {
			t.Fatalf("ParseIdempotencyKey(%q): %v", raw, err)
		}
		idem = &k
	}
	body := rapid.SampledFrom([]string{"hello", "status update", "please review", "ack test"}).Draw(t, prefix+"_body")
	return core.SendMessageInput{
		FromSession:       from,
		ToSession:         to,
		ThreadID:          m.genOptionalThread(t, prefix+"_thread"),
		IdempotencyKey:    idem,
		Body:              body,
		Metadata:          m.genOptionalMetadata(t, prefix+"_meta"),
		RequireAck:        requireAck,
		AckTimeoutSeconds: ackTimeout,
		UnreadAlertAt:     unreadAlertAt,
		Now:               m.now(t),
	}
}

func (m *bboltDiffMachine) SendMessage(t *rapid.T) {
	m.stepCount++
	in := m.buildSendInput(t, "send")
	want, wantErr := m.mem.SendMessage(in)
	got, gotErr := m.sut.SendMessage(in)
	assertSameError(t, "SendMessage", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "SendMessage", want, got)
		m.recordMsgID(want.Message.ID)
	}
}

func (m *bboltDiffMachine) SendMessagesBatch(t *rapid.T) {
	m.stepCount++
	n := rapid.IntRange(1, 3).Draw(t, "batch_len")
	inputs := make([]core.SendMessageInput, n)
	for i := range n {
		inputs[i] = m.buildSendInput(t, fmt.Sprintf("batch_%d", i))
	}
	want, wantErr := m.mem.SendMessagesBatch(inputs)
	got, gotErr := m.sut.SendMessagesBatch(inputs)
	assertSameError(t, "SendMessagesBatch", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "SendMessagesBatch", want, got)
		for _, item := range want {
			m.recordMsgID(item.Message.ID)
		}
	}
}

func (m *bboltDiffMachine) DrainUnread(t *rapid.T) {
	m.stepCount++
	sid := m.genSessionID(t, "drain_sid")
	now := m.now(t)
	policy := m.genRedeliveryPolicy(t)
	want, wantErr := m.mem.DrainUnread(sid, now, policy)
	got, gotErr := m.sut.DrainUnread(sid, now, policy)
	assertSameError(t, "DrainUnread", wantErr, gotErr)
	assertDeepEqual(t, "DrainUnread", normalizeSlice(want), normalizeSlice(got))
}

func (m *bboltDiffMachine) DrainMatchingReply(t *rapid.T) {
	m.stepCount++
	to := m.genSessionID(t, "reply_to")
	from := m.genSessionID(t, "reply_from")
	thread := m.genOptionalThread(t, "reply_thread")
	now := m.now(t)
	sinceOffset := uint64(rapid.IntRange(0, 60).Draw(t, "reply_since_offset"))
	since := now.SaturatingSubSecs(sinceOffset)
	policy := m.genRedeliveryPolicy(t)

	want, wantErr := m.mem.DrainMatchingReply(to, from, thread, since, now, policy)
	got, gotErr := m.sut.DrainMatchingReply(to, from, thread, since, now, policy)
	assertSameError(t, "DrainMatchingReply", wantErr, gotErr)
	assertDeepEqual(t, "DrainMatchingReply", want, got)
}

func (m *bboltDiffMachine) AckMessage(t *rapid.T) {
	m.stepCount++
	caller := m.genSessionID(t, "ack_caller")
	msgID := m.genKnownOrSyntheticMsgID(t, "ack_msg")
	status := rapid.SampledFrom([]core.AckStatus{
		core.AckStatusAccepted,
		core.AckStatusStarted,
		core.AckStatusFinished,
		core.AckStatusFailed,
	}).Draw(t, "ack_status")
	var note *string
	if rapid.Bool().Draw(t, "ack_has_note") {
		n := rapid.SampledFrom([]string{"working on it", "done", "failed check"}).Draw(t, "ack_note")
		note = &n
	}
	in := core.AckMessageInput{
		CallerSession: caller,
		MessageID:     msgID,
		Status:        status,
		Note:          note,
		Now:           m.now(t),
	}
	want, wantErr := m.mem.AckMessage(in)
	got, gotErr := m.sut.AckMessage(in)
	assertSameError(t, "AckMessage", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "AckMessage", want, got)
	}
}

func (m *bboltDiffMachine) RevokeMessage(t *rapid.T) {
	m.stepCount++
	from := m.genSessionID(t, "revoke_from")
	msgID := m.genKnownOrSyntheticMsgID(t, "revoke_msg")
	now := m.now(t)
	want, wantErr := m.mem.RevokeMessage(from, msgID, now)
	got, gotErr := m.sut.RevokeMessage(from, msgID, now)
	assertSameError(t, "RevokeMessage", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "RevokeMessage", want, got)
	}
}

func (m *bboltDiffMachine) Query(t *rapid.T) {
	m.stepCount++
	now := m.now(t)
	ctx := query.NewStorageQueryContext(now, m.ttlSeconds)
	if rapid.Bool().Draw(t, "query_has_caller") {
		c := m.genSessionID(t, "query_caller")
		ctx = ctx.WithCaller(&c)
	}
	ctx.ActiveListeners = m.genActiveListeners(t, "query_listeners")

	viewIdx := rapid.IntRange(0, 3).Draw(t, "query_view")
	var q query.Query
	switch viewIdx {
	case 0:
		q = query.SessionsQuery(query.SessionSelector{})
	case 1:
		includeBody := rapid.Bool().Draw(t, "query_include_body")
		limit := rapid.IntRange(1, 20).Draw(t, "query_limit")
		q = query.MessagesQuery(query.MessageFilter{
			ThreadID: m.genOptionalThread(t, "query_thread"),
		})
		q.IncludeBody = &includeBody
		q.Limit = &limit
	case 2:
		q = query.ThreadsQuery(query.MessageFilter{})
	case 3:
		gb := rapid.SampledFrom([]query.SummaryGroupBy{
			query.SummaryGroupUnreadBySender,
			query.SummaryGroupUnreadByRecipient,
			query.SummaryGroupCountsByState,
			query.SummaryGroupCountsByVendor,
		}).Draw(t, "query_group_by")
		q = query.SummaryQuery(gb)
	}

	want, wantErr := m.mem.Query(q, ctx)
	got, gotErr := m.sut.Query(q, ctx)
	assertSameError(t, "Query", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "Query", want, got)
	}
}

func (m *bboltDiffMachine) CallerAwareness(t *rapid.T) {
	m.stepCount++
	req := query.CallerAwarenessRequest{
		SessionID:         m.genSessionID(t, "aw_sid"),
		Now:               m.now(t),
		SessionTTLSeconds: m.ttlSeconds,
		MinAgeSeconds:     uint64(rapid.IntRange(0, 30).Draw(t, "aw_min_age")),
		MaxItems:          rapid.IntRange(1, 10).Draw(t, "aw_max_items"),
		Order: rapid.SampledFrom([]query.CallerAwarenessOrder{
			query.CallerAwarenessOldestFirst,
			query.CallerAwarenessNewestFirst,
		}).Draw(t, "aw_order"),
	}
	want, wantErr := m.mem.CallerAwareness(req)
	got, gotErr := m.sut.CallerAwareness(req)
	assertSameError(t, "CallerAwareness", wantErr, gotErr)
	assertDeepEqual(t, "CallerAwareness", want, got)
}

func (m *bboltDiffMachine) MarkOutboundUnreadSurfaced(t *rapid.T) {
	m.stepCount++
	from := m.genSessionID(t, "surf_from")
	n := rapid.IntRange(1, 3).Draw(t, "surf_count")
	ids := make([]core.MessageId, n)
	for i := range n {
		ids[i] = m.genKnownOrSyntheticMsgID(t, fmt.Sprintf("surf_msg_%d", i))
	}
	now := m.now(t)
	want, wantErr := m.mem.MarkOutboundUnreadSurfaced(from, ids, now)
	got, gotErr := m.sut.MarkOutboundUnreadSurfaced(from, ids, now)
	assertSameError(t, "MarkOutboundUnreadSurfaced", wantErr, gotErr)
	assertDeepEqual(t, "MarkOutboundUnreadSurfaced", want, got)
}

func (m *bboltDiffMachine) ClaimResolvedOutboundUnreads(t *rapid.T) {
	m.stepCount++
	from := m.genSessionID(t, "resolved_from")
	now := m.now(t)
	want, wantErr := m.mem.ClaimResolvedOutboundUnreads(from, now)
	got, gotErr := m.sut.ClaimResolvedOutboundUnreads(from, now)
	assertSameError(t, "ClaimResolvedOutboundUnreads", wantErr, gotErr)
	assertDeepEqual(t, "ClaimResolvedOutboundUnreads", normalizeSlice(want), normalizeSlice(got))
}

func (m *bboltDiffMachine) ClaimAndEnqueueDueAlerts(t *rapid.T) {
	m.stepCount++
	kind := rapid.SampledFrom([]alerts.AlertSweepKind{
		alerts.AlertSweepUnreadTimeout,
		alerts.AlertSweepAckExpiry,
	}).Draw(t, "alert_kind")
	ctx := storage.AlertSweepContext{
		Now:               m.now(t),
		Limit:             rapid.IntRange(0, 5).Draw(t, "alert_limit"),
		SessionTTLSeconds: m.ttlSeconds,
		ActiveListeners:   m.genActiveListeners(t, "alert_listeners"),
	}
	want, wantErr := m.mem.ClaimAndEnqueueDueAlerts(kind, ctx)
	got, gotErr := m.sut.ClaimAndEnqueueDueAlerts(kind, ctx)
	assertSameError(t, "ClaimAndEnqueueDueAlerts", wantErr, gotErr)
	if wantErr == nil {
		assertDeepEqual(t, "ClaimAndEnqueueDueAlerts", normalizeAlertSweep(want), normalizeAlertSweep(got))
		for _, msg := range want.Enqueued {
			m.recordMsgID(msg.ID)
		}
	}
}

func (m *bboltDiffMachine) PruneExpired(t *rapid.T) {
	m.stepCount++
	now := m.now(t)
	want, wantErr := m.mem.PruneExpired(now, m.ttlSeconds)
	got, gotErr := m.sut.PruneExpired(now, m.ttlSeconds)
	assertSameError(t, "PruneExpired", wantErr, gotErr)
	assertDeepEqual(t, "PruneExpired", want, got)
}

func (m *bboltDiffMachine) McpSessionLifecycle(t *rapid.T) {
	m.stepCount++
	mcpID := rapid.SampledFrom(diffMcpIDPool).Draw(t, "mcp_id")
	op := rapid.IntRange(0, 5).Draw(t, "mcp_op")
	now := m.now(t)

	switch op {
	case 0: // SaveMcpSession
		var bound *core.SessionId
		if rapid.Bool().Draw(t, "mcp_save_bound") {
			sid := m.genSessionID(t, "mcp_bound_sid")
			bound = &sid
		}
		rec := storage.StoredMcpSession{
			McpSessionID:         mcpID,
			InitializeParamsJSON: `{"protocolVersion":"2025-03-26"}`,
			BoundSessionID:       bound,
			SessionEpoch:         uint64(rapid.IntRange(0, 3).Draw(t, "mcp_epoch")),
			UpdatedAtMs:          now,
		}
		wantErr := m.mem.SaveMcpSession(rec)
		gotErr := m.sut.SaveMcpSession(rec)
		assertSameError(t, "SaveMcpSession", wantErr, gotErr)
	case 1: // BindMcpSession
		sid := m.genSessionID(t, "mcp_bind_sid")
		epoch := uint64(rapid.IntRange(0, 3).Draw(t, "mcp_bind_epoch"))
		wantErr := m.mem.BindMcpSession(mcpID, sid, epoch, now)
		gotErr := m.sut.BindMcpSession(mcpID, sid, epoch, now)
		assertSameError(t, "BindMcpSession", wantErr, gotErr)
	case 2: // LoadMcpSession
		want, wantErr := m.mem.LoadMcpSession(mcpID)
		got, gotErr := m.sut.LoadMcpSession(mcpID)
		assertSameError(t, "LoadMcpSession", wantErr, gotErr)
		assertDeepEqual(t, "LoadMcpSession", want, got)
	case 3: // CountMcpSessionsForBinding
		sid := m.genSessionID(t, "mcp_count_sid")
		epoch := uint64(rapid.IntRange(0, 3).Draw(t, "mcp_count_epoch"))
		want, wantErr := m.mem.CountMcpSessionsForBinding(sid, epoch)
		got, gotErr := m.sut.CountMcpSessionsForBinding(sid, epoch)
		assertSameError(t, "CountMcpSessionsForBinding", wantErr, gotErr)
		assertDeepEqual(t, "CountMcpSessionsForBinding", want, got)
	case 4: // DeleteMcpSession
		wantErr := m.mem.DeleteMcpSession(mcpID)
		gotErr := m.sut.DeleteMcpSession(mcpID)
		assertSameError(t, "DeleteMcpSession", wantErr, gotErr)
	case 5: // PruneDetachedMcpSessions
		ttl := uint64(rapid.IntRange(10, 120).Draw(t, "mcp_prune_ttl"))
		maxDetached := rapid.IntRange(0, 3).Draw(t, "mcp_prune_max")
		want, wantErr := m.mem.PruneDetachedMcpSessions(now, ttl, maxDetached)
		got, gotErr := m.sut.PruneDetachedMcpSessions(now, ttl, maxDetached)
		assertSameError(t, "PruneDetachedMcpSessions", wantErr, gotErr)
		assertDeepEqual(t, "PruneDetachedMcpSessions", want, got)
	}
}

func (m *bboltDiffMachine) FederatedTransitions(t *rapid.T) {
	m.stepCount++
	op := rapid.IntRange(0, 5).Draw(t, "fed_op")
	now := m.now(t)

	pickExistingOrNewKey := func(label string) fedEnvelopeKey {
		if len(m.knownFedEnvelopes) > 0 && rapid.IntRange(0, 3).Draw(t, label+"_existing") > 0 {
			return rapid.SampledFrom(m.knownFedEnvelopes).Draw(t, label)
		}
		m.nextEnvCounter++
		env, err := core.EnvelopeIdFromTimestampAndCounter(now, m.nextEnvCounter)
		if err != nil {
			t.Fatalf("EnvelopeIdFromTimestampAndCounter: %v", err)
		}
		return fedEnvelopeKey{
			originNode: m.genNodeID(t, label+"_node"),
			envelopeID: env,
		}
	}

	switch op {
	case 0: // RecordFederatedOutbound
		key := pickExistingOrNewKey("fed_out")
		requireAck := rapid.Bool().Draw(t, "fed_out_req_ack")
		var ackTimeout *uint64
		if requireAck {
			v := uint64(rapid.IntRange(5, 30).Draw(t, "fed_out_ack_to"))
			ackTimeout = &v
		}
		var idem *core.IdempotencyKey
		if rapid.Bool().Draw(t, "fed_out_has_idem") {
			k, _ := core.ParseIdempotencyKey(rapid.SampledFrom(diffIdemPool).Draw(t, "fed_out_idem"))
			idem = &k
		}
		in := storage.RecordFederatedOutboundInput{
			OriginNode:        key.originNode,
			EnvelopeID:        key.envelopeID,
			FromSession:       m.genSessionID(t, "fed_out_from"),
			ToSession:         m.genRemoteSessionID(t, "fed_out_to"),
			ThreadID:          m.genOptionalThread(t, "fed_out_thread"),
			IdempotencyKey:    idem,
			Body:              "federated outbound",
			Metadata:          m.genOptionalMetadata(t, "fed_out_meta"),
			RequireAck:        requireAck,
			AckTimeoutSeconds: ackTimeout,
			Now:               now,
		}
		want, wantErr := m.mem.RecordFederatedOutbound(in)
		got, gotErr := m.sut.RecordFederatedOutbound(in)
		assertSameError(t, "RecordFederatedOutbound", wantErr, gotErr)
		if wantErr == nil {
			assertDeepEqual(t, "RecordFederatedOutbound", want, got)
			m.recordMsgID(want.Message.ID)
			if !slices.Contains(m.knownFedEnvelopes, key) {
				m.knownFedEnvelopes = append(m.knownFedEnvelopes, key)
			}
		}
	case 1: // PromoteFederatedOutboundToPending
		key := pickExistingOrNewKey("fed_promote")
		want, wantErr := m.mem.PromoteFederatedOutboundToPending(key.originNode, key.envelopeID)
		got, gotErr := m.sut.PromoteFederatedOutboundToPending(key.originNode, key.envelopeID)
		assertSameError(t, "PromoteFederatedOutboundToPending", wantErr, gotErr)
		assertDeepEqual(t, "PromoteFederatedOutboundToPending", want, got)
	case 2: // IngestFederatedMessage
		key := pickExistingOrNewKey("fed_ingest")
		requireAck := rapid.Bool().Draw(t, "fed_in_req_ack")
		var ackTimeout *uint64
		if requireAck {
			v := uint64(rapid.IntRange(5, 30).Draw(t, "fed_in_ack_to"))
			ackTimeout = &v
		}
		origMsgID, _ := core.NewMessageId(rapid.Int64Range(1, 500).Draw(t, "fed_in_orig_id"))
		in := storage.IngestFederatedMessageInput{
			OriginNode:        key.originNode,
			OriginMessageID:   &origMsgID,
			EnvelopeID:        key.envelopeID,
			FromSession:       m.genRemoteSessionID(t, "fed_in_from"),
			ToSession:         m.genSessionID(t, "fed_in_to"),
			ThreadID:          m.genOptionalThread(t, "fed_in_thread"),
			Body:              "federated inbound",
			Metadata:          m.genOptionalMetadata(t, "fed_in_meta"),
			RequireAck:        requireAck,
			AckTimeoutSeconds: ackTimeout,
			Now:               now,
		}
		want, wantErr := m.mem.IngestFederatedMessage(in)
		got, gotErr := m.sut.IngestFederatedMessage(in)
		assertSameError(t, "IngestFederatedMessage", wantErr, gotErr)
		if wantErr == nil {
			assertDeepEqual(t, "IngestFederatedMessage", want, got)
			m.recordMsgID(want.Message.ID)
			if !slices.Contains(m.knownFedEnvelopes, key) {
				m.knownFedEnvelopes = append(m.knownFedEnvelopes, key)
			}
		}
	case 3: // ApplyFederatedDeliveryReceipt
		key := pickExistingOrNewKey("fed_deliver")
		in := storage.ApplyFederatedDeliveryReceiptInput{
			OriginNode:  key.originNode,
			EnvelopeID:  key.envelopeID,
			DeliveredAt: now,
		}
		want, wantErr := m.mem.ApplyFederatedDeliveryReceipt(in)
		got, gotErr := m.sut.ApplyFederatedDeliveryReceipt(in)
		assertSameError(t, "ApplyFederatedDeliveryReceipt", wantErr, gotErr)
		assertDeepEqual(t, "ApplyFederatedDeliveryReceipt", want, got)
	case 4: // ApplyFederatedAck
		key := pickExistingOrNewKey("fed_ack")
		status := rapid.SampledFrom([]core.AckStatus{
			core.AckStatusAccepted,
			core.AckStatusStarted,
			core.AckStatusFinished,
			core.AckStatusFailed,
		}).Draw(t, "fed_ack_status")
		var note *string
		if rapid.Bool().Draw(t, "fed_ack_has_note") {
			n := "remote ack"
			note = &n
		}
		in := storage.ApplyFederatedAckInput{
			OriginNode: key.originNode,
			EnvelopeID: key.envelopeID,
			AckStatus:  status,
			AckNote:    note,
			UpdatedAt:  now,
		}
		want, wantErr := m.mem.ApplyFederatedAck(in)
		got, gotErr := m.sut.ApplyFederatedAck(in)
		assertSameError(t, "ApplyFederatedAck", wantErr, gotErr)
		assertDeepEqual(t, "ApplyFederatedAck", want, got)
	case 5: // ApplyFederatedRevoke
		key := pickExistingOrNewKey("fed_revoke")
		in := storage.ApplyFederatedRevokeInput{
			OriginNode: key.originNode,
			EnvelopeID: key.envelopeID,
			RevokedAt:  now,
		}
		want, wantErr := m.mem.ApplyFederatedRevoke(in)
		got, gotErr := m.sut.ApplyFederatedRevoke(in)
		assertSameError(t, "ApplyFederatedRevoke", wantErr, gotErr)
		assertDeepEqual(t, "ApplyFederatedRevoke", want, got)
	}
}

func (m *bboltDiffMachine) AdvanceClock(t *rapid.T) {
	m.stepCount++
	delta := rapid.Int64Range(1, 75_000).Draw(t, "clock_delta_ms")
	m.nowMs += delta
}

func (m *bboltDiffMachine) Restart(t *rapid.T) {
	if m.disableLifecycle {
		return
	}
	m.stepCount++
	if err := m.boltStore.Close(); err != nil {
		t.Fatalf("Close before Restart: %v", err)
	}
	reopened, err := bbolt.Open(m.dbPath, nil)
	if err != nil {
		t.Fatalf("Open on Restart: %v", err)
	}
	m.boltStore = reopened
	m.sut = reopened
	if err := m.boltStore.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck after Restart: %v", err)
	}
	m.verifyFullStateParity(t, "Restart", m.boltStore)
}

func (m *bboltDiffMachine) Compact(t *rapid.T) {
	if m.disableLifecycle {
		return
	}
	m.stepCount++
	txMax := rapid.SampledFrom([]int64{0, 64 * 1024}).Draw(t, "compact_tx_max")
	if err := m.boltStore.Compact(txMax); err != nil {
		t.Fatalf("Compact(%d): %v", txMax, err)
	}
	if err := m.boltStore.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck after Compact: %v", err)
	}
	m.verifyFullStateParity(t, "Compact", m.boltStore)
}

func (m *bboltDiffMachine) SnapshotRestore(t *rapid.T) {
	if m.disableLifecycle {
		return
	}
	m.stepCount++
	var buf bytes.Buffer
	written, err := m.boltStore.WriteSnapshot(&buf)
	if err != nil {
		t.Fatalf("WriteSnapshot: %v", err)
	}
	if written <= 0 || int64(buf.Len()) != written {
		t.Fatalf("WriteSnapshot byte count mismatch: written=%d len=%d", written, buf.Len())
	}

	m.snapshotSeq++
	snapPath := filepath.Join(m.dir, fmt.Sprintf("snapshot-%d.bbolt", m.snapshotSeq))
	if err := os.WriteFile(snapPath, buf.Bytes(), 0o600); err != nil {
		t.Fatalf("write snapshot file: %v", err)
	}
	defer func() { _ = os.Remove(snapPath) }()

	restored, err := bbolt.Open(snapPath, nil)
	if err != nil {
		t.Fatalf("Open restored snapshot: %v", err)
	}
	defer func() { _ = restored.Close() }()

	if err := restored.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck on restored snapshot: %v", err)
	}
	m.verifyFullStateParity(t, "SnapshotRestore", restored)
}

// Check runs after every state machine action to verify full state parity.
func (m *bboltDiffMachine) Check(t *rapid.T) {
	if err := m.sut.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck failed: %v", err)
	}
	m.verifyFullStateParity(t, "Check", m.boltStore)
}

func (m *bboltDiffMachine) verifyFullStateParity(t *rapid.T, phase string, store *bbolt.BboltStore) {
	memState := m.mem.State()
	boltState := store.State()

	if memState.NextMessageID != boltState.NextMessageID {
		t.Fatalf("%s: NextMessageID mismatch: mem=%d bolt=%d", phase, memState.NextMessageID, boltState.NextMessageID)
	}
	assertDeepEqual(t, phase+".Sessions", memState.Sessions, boltState.Sessions)
	assertDeepEqual(t, phase+".SessionSecrets", memState.SessionSecrets, boltState.SessionSecrets)
	assertDeepEqual(t, phase+".Messages", memState.Messages, boltState.Messages)

	for _, mcpID := range diffMcpIDPool {
		wantMcp, wantErr := m.mem.LoadMcpSession(mcpID)
		gotMcp, gotErr := store.LoadMcpSession(mcpID)
		assertSameError(t, phase+".LoadMcpSession("+mcpID+")", wantErr, gotErr)
		assertDeepEqual(t, phase+".LoadMcpSession("+mcpID+")", wantMcp, gotMcp)
	}
}

// --- Comparison helpers ---

func assertSameError(t *rapid.T, op string, wantErr, gotErr error) {
	t.Helper()
	if (wantErr == nil) != (gotErr == nil) {
		t.Fatalf("%s: error presence mismatch:\n  want: %v\n  got:  %v", op, wantErr, gotErr)
	}
	if wantErr == nil {
		return
	}
	var wantSE, gotSE *storage.StorageError
	if errors.As(wantErr, &wantSE) && errors.As(gotErr, &gotSE) {
		if wantSE.Kind != gotSE.Kind {
			t.Fatalf("%s: StorageError.Kind mismatch: want=%q got=%q (wantErr=%v gotErr=%v)", op, wantSE.Kind, gotSE.Kind, wantErr, gotErr)
		}
	}
	var wantDE, gotDE *core.DomainError
	if errors.As(wantErr, &wantDE) != errors.As(gotErr, &gotDE) {
		t.Fatalf("%s: DomainError presence mismatch: want=%v got=%v", op, wantErr, gotErr)
	}
	if wantDE != nil && gotDE != nil && wantDE.Code != gotDE.Code {
		t.Fatalf("%s: DomainError.Code mismatch: want=%q got=%q", op, wantDE.Code, gotDE.Code)
	}
	var wantQE, gotQE *query.QueryError
	if errors.As(wantErr, &wantQE) != errors.As(gotErr, &gotQE) {
		t.Fatalf("%s: QueryError presence mismatch: want=%v got=%v", op, wantErr, gotErr)
	}
	if wantQE != nil && gotQE != nil && wantQE.Code != gotQE.Code {
		t.Fatalf("%s: QueryError.Code mismatch: want=%q got=%q", op, wantQE.Code, gotQE.Code)
	}
}

func assertDeepEqual(t *rapid.T, op string, want, got any) {
	t.Helper()
	if !reflect.DeepEqual(want, got) {
		t.Fatalf("%s: value mismatch:\n  want: %#v\n  got:  %#v", op, want, got)
	}
}

func normalizeSlice[S ~[]E, E any](s S) S {
	if len(s) == 0 {
		return nil
	}
	return s
}

func normalizeAlertSweep(o alerts.AlertSweepOutcome) alerts.AlertSweepOutcome {
	o.Enqueued = normalizeSlice(o.Enqueued)
	o.Suppressed = normalizeSlice(o.Suppressed)
	return o
}

// --- Tests ---

// TestBboltDifferentialLockstep executes randomized operation sequences in lockstep against
// InMemoryStore and BboltStore across >= 128 rapid cases (two batches of default 100 checks = 200).
func TestBboltDifferentialLockstep(t *testing.T) {
	for _, batch := range []string{"batch_1", "batch_2"} {
		t.Run(batch, func(t *testing.T) {
			rapid.Check(t, func(rt *rapid.T) {
				m := newBboltDiffMachine(t, nil, nil)
				defer m.close()
				rt.Repeat(rapid.StateMachineActions(m))
			})
		})
	}
}

// TestBboltDifferentialCompactionPreservesAllState verifies that mid-sequence bbolt.Compact
// reclaims freelist pages while preserving every active session, message, mcp_session,
// federation_index bucket entry, and monotonic next_message_id counter.
func TestBboltDifferentialCompactionPreservesAllState(t *testing.T) {
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "compact-full.bbolt")
	bs, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = bs.Close() }()

	mem := storage.NewInMemoryStore()
	mustSID := func(raw string) core.SessionId {
		id, err := core.ParseSessionId(raw)
		if err != nil {
			t.Fatalf("ParseSessionId(%q): %v", raw, err)
		}
		return id
	}
	mustTS := func(ms int64) core.TimestampMs {
		ts, err := core.NewTimestampMs(ms)
		if err != nil {
			t.Fatalf("NewTimestampMs(%d): %v", ms, err)
		}
		return ts
	}
	mustVendor := func(raw string) core.ClientVendor {
		v, err := core.ParseClientVendor(raw)
		if err != nil {
			t.Fatalf("ParseClientVendor(%q): %v", raw, err)
		}
		return v
	}
	mustSecret := func(raw string) core.SessionSecret {
		s, err := core.ParseSessionSecret(raw)
		if err != nil {
			t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
		}
		return s
	}

	alice := mustSID("alice")
	bob := mustSID("bob")
	stale := mustSID("stale")

	for _, reg := range []core.RegisterInput{
		{SessionID: alice, Vendor: mustVendor("claude"), Workspace: "/repo/a", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-a"), SessionTTLSeconds: 60, Now: mustTS(10_000)},
		{SessionID: bob, Vendor: mustVendor("codex"), Workspace: "/repo/b", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-b"), SessionTTLSeconds: 60, Now: mustTS(10_000)},
		{SessionID: stale, Vendor: mustVendor("agy"), Workspace: "/repo/s", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-s"), SessionTTLSeconds: 60, Now: mustTS(1_000)},
	} {
		if _, err := mem.Register(reg); err != nil {
			t.Fatalf("mem.Register: %v", err)
		}
		if _, err := bs.Register(reg); err != nil {
			t.Fatalf("bs.Register: %v", err)
		}
	}

	// Create many large messages to stale session so PruneExpired frees pages for Compact.
	largeBody := strings.Repeat("p", 16*1024)
	for i := range 48 {
		in := core.SendMessageInput{
			FromSession: alice,
			ToSession:   stale,
			Body:        largeBody,
			Now:         mustTS(int64(10_100 + i)),
		}
		if _, err := mem.SendMessage(in); err != nil {
			t.Fatalf("mem.SendMessage: %v", err)
		}
		if _, err := bs.SendMessage(in); err != nil {
			t.Fatalf("bs.SendMessage: %v", err)
		}
	}

	// Active local message + federated outbound + mcp session.
	activeIn := core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "keep-me-active",
		Now:         mustTS(20_000),
	}
	if _, err := mem.SendMessage(activeIn); err != nil {
		t.Fatalf("mem active send: %v", err)
	}
	if _, err := bs.SendMessage(activeIn); err != nil {
		t.Fatalf("bs active send: %v", err)
	}

	origin, _ := core.ParseNodeId("node-a")
	envID, _ := core.EnvelopeIdFromTimestampAndCounter(mustTS(20_100), 1)
	fedIn := storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  envID,
		FromSession: alice,
		ToSession:   mustSID("carol@node-b"),
		Body:        "federated-keep",
		Now:         mustTS(20_100),
	}
	wantFed, err := mem.RecordFederatedOutbound(fedIn)
	if err != nil {
		t.Fatalf("mem.RecordFederatedOutbound: %v", err)
	}
	gotFed, err := bs.RecordFederatedOutbound(fedIn)
	if err != nil {
		t.Fatalf("bs.RecordFederatedOutbound: %v", err)
	}
	if !reflect.DeepEqual(wantFed, gotFed) {
		t.Fatalf("federated outbound mismatch")
	}

	mcpRec := storage.StoredMcpSession{
		McpSessionID:         "mcp-keep",
		InitializeParamsJSON: `{"protocolVersion":"2025-03-26"}`,
		BoundSessionID:       &alice,
		SessionEpoch:         1,
		UpdatedAtMs:          mustTS(20_200),
	}
	if err := mem.SaveMcpSession(mcpRec); err != nil {
		t.Fatalf("mem.SaveMcpSession: %v", err)
	}
	if err := bs.SaveMcpSession(mcpRec); err != nil {
		t.Fatalf("bs.SaveMcpSession: %v", err)
	}

	// Prune stale session + its 48 large messages to create freelist pages.
	wantPruned, err := mem.PruneExpired(mustTS(65_000), 60)
	if err != nil {
		t.Fatalf("mem.PruneExpired: %v", err)
	}
	gotPruned, err := bs.PruneExpired(mustTS(65_000), 60)
	if err != nil || wantPruned != gotPruned || gotPruned != 1 {
		t.Fatalf("PruneExpired mismatch: want=%d got=%d err=%v", wantPruned, gotPruned, err)
	}

	sizeBefore, err := bs.FileSize()
	if err != nil {
		t.Fatalf("FileSize before compact: %v", err)
	}
	if err := bs.Compact(0); err != nil {
		t.Fatalf("Compact: %v", err)
	}
	sizeAfter, err := bs.FileSize()
	if err != nil {
		t.Fatalf("FileSize after compact: %v", err)
	}
	if sizeAfter >= sizeBefore {
		t.Fatalf("expected compacted size (%d) < pre-compact size (%d)", sizeAfter, sizeBefore)
	}

	// Close and reopen to verify on-disk integrity, including raw federation_index bucket.
	if err := bs.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	rawDB, err := bolt.Open(dbPath, 0o600, &bolt.Options{ReadOnly: true})
	if err != nil {
		t.Fatalf("raw bolt.Open: %v", err)
	}
	fedIndexCount := 0
	if err := rawDB.View(func(tx *bolt.Tx) error {
		fb := tx.Bucket([]byte("federation_index"))
		if fb == nil {
			return errors.New("federation_index bucket missing after compact")
		}
		return fb.ForEach(func(_, _ []byte) error {
			fedIndexCount++
			return nil
		})
	}); err != nil {
		_ = rawDB.Close()
		t.Fatalf("inspect federation_index: %v", err)
	}
	_ = rawDB.Close()
	if fedIndexCount != 1 {
		t.Fatalf("expected 1 federation_index entry after compact, got %d", fedIndexCount)
	}

	reopened, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen after compact: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	if !reflect.DeepEqual(mem.State(), reopened.State()) {
		t.Fatalf("state mismatch after compact+reopen:\nmem:  %#v\nbolt: %#v", mem.State(), reopened.State())
	}
	gotMcp, err := reopened.LoadMcpSession("mcp-keep")
	if err != nil || gotMcp == nil || gotMcp.BoundSessionID == nil || *gotMcp.BoundSessionID != alice {
		t.Fatalf("mcp_session lost after compact: %#v err=%v", gotMcp, err)
	}

	// Verify monotonic next_message_id continues strictly above previous max.
	prevNextID := mem.State().NextMessageID
	postIn := core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "post-compact-monotonic",
		Now:         mustTS(70_000),
	}
	wantPost, err := mem.SendMessage(postIn)
	if err != nil {
		t.Fatalf("mem post-compact send: %v", err)
	}
	gotPost, err := reopened.SendMessage(postIn)
	if err != nil {
		t.Fatalf("bolt post-compact send: %v", err)
	}
	if !reflect.DeepEqual(wantPost, gotPost) || gotPost.Message.ID.Int64() != prevNextID {
		t.Fatalf("post-compact monotonic id mismatch: prevNext=%d want=%v got=%v", prevNextID, wantPost.Message.ID, gotPost.Message.ID)
	}
}

// --- Deterministic faulty-store shrinking canary ---

type faultyMarkExitedStore struct {
	storage.BrokerStore
}

func (f *faultyMarkExitedStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	updated, err := f.BrokerStore.MarkSessionExited(sessionID, exitedAt)
	if err != nil {
		return updated, err
	}
	// Inject a deterministic divergence only when an active session is marked exited,
	// so the minimal counterexample requires Register(sid) followed by MarkSessionExited(sid) (2 ops).
	if updated {
		return false, nil
	}
	return updated, nil
}

type recordingTB struct {
	name   string
	failed bool
	logs   []string
}

func (r *recordingTB) Helper()                            {}
func (r *recordingTB) Name() string                       { return r.name }
func (r *recordingTB) Logf(format string, args ...any)    { r.logs = append(r.logs, fmt.Sprintf(format, args...)) }
func (r *recordingTB) Log(args ...any)                    { r.logs = append(r.logs, fmt.Sprint(args...)) }
func (r *recordingTB) Skipf(format string, args ...any)   { r.Logf(format, args...) }
func (r *recordingTB) Skip(args ...any)                   { r.Log(args...) }
func (r *recordingTB) SkipNow()                           {}
func (r *recordingTB) Errorf(format string, args ...any)  { r.failed = true; r.Logf(format, args...) }
func (r *recordingTB) Error(args ...any)                  { r.failed = true; r.Log(args...) }
func (r *recordingTB) Fatalf(format string, args ...any)  { r.failed = true; r.Logf(format, args...); r.FailNow() }
func (r *recordingTB) Fatal(args ...any)                  { r.failed = true; r.Log(args...); r.FailNow() }
func (r *recordingTB) FailNow()                           { r.failed = true; panic(canaryStop{}) }
func (r *recordingTB) Fail()                              { r.failed = true }
func (r *recordingTB) Failed() bool                       { return r.failed }

type canaryStop struct{}

// TestBboltDifferentialFaultyOracleCanary wraps BboltStore with an injected MarkSessionExited
// divergence and verifies that rapid catches it and shrinks the failing sequence to <= 2 operations.
func TestBboltDifferentialFaultyOracleCanary(t *testing.T) {
	// Keep rapid's intentional failure-log artifacts inside a temporary directory
	// so the canary does not pollute internal/storage/testdata/ in the working tree.
	t.Chdir(t.TempDir())
	rec := &recordingTB{name: "faulty_oracle_canary"}
	lastStepCount := 0

	func() {
		defer func() {
			if r := recover(); r != nil {
				if _, ok := r.(canaryStop); !ok {
					panic(r)
				}
			}
		}()
		rapid.Check(rec, func(rt *rapid.T) {
			m := newBboltDiffMachine(t, &bolt.Options{NoSync: true}, func(bs *bbolt.BboltStore) storage.BrokerStore {
				return &faultyMarkExitedStore{BrokerStore: bs}
			})
			m.disableLifecycle = true
			defer func() {
				lastStepCount = m.stepCount
				m.close()
			}()
			rt.Repeat(map[string]func(*rapid.T){
				"Register":          m.Register,
				"SendMessage":       m.SendMessage,
				"MarkSessionExited": m.MarkSessionExited,
				"DrainUnread":       m.DrainUnread,
				"AdvanceClock":      m.AdvanceClock,
			})
		})
	}()

	if !rec.Failed() {
		t.Fatalf("expected rapid oracle to catch injected MarkSessionExited divergence, but it passed")
	}
	if lastStepCount == 0 || lastStepCount > 2 {
		t.Fatalf("expected rapid to shrink failing sequence to <= 2 operations, got %d operations\nlogs:\n%s",
			lastStepCount, strings.Join(rec.logs, "\n"))
	}
	t.Logf("faulty-store canary caught divergence and shrank to %d operation(s)", lastStepCount)
}
