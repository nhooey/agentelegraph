package storage_test

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"slices"

	"pgregory.net/rapid"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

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
			recorded := key
			if addr, parseErr := core.ParsePeerAddress(want.Message.ToSession.String()); parseErr == nil && addr.Node() != nil {
				recorded.remoteNode = *addr.Node()
			}
			if !slices.ContainsFunc(m.knownFedEnvelopes, func(existing fedEnvelopeKey) bool {
				return existing.originNode == recorded.originNode && existing.envelopeID == recorded.envelopeID
			}) {
				m.knownFedEnvelopes = append(m.knownFedEnvelopes, recorded)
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
			if !slices.ContainsFunc(m.knownFedEnvelopes, func(existing fedEnvelopeKey) bool {
				return existing.originNode == key.originNode && existing.envelopeID == key.envelopeID
			}) {
				m.knownFedEnvelopes = append(m.knownFedEnvelopes, key)
			}
		}
	case 3: // ApplyFederatedDeliveryReceipt
		key := pickExistingOrNewKey("fed_deliver")
		in := storage.ApplyFederatedDeliveryReceiptInput{
			OriginNode:  key.originNode,
			EnvelopeID:  key.envelopeID,
			RemoteNode:  pickFederatedRemoteNode(t, "fed_deliver", key),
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
			RemoteNode: pickFederatedRemoteNode(t, "fed_ack", key),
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

func pickFederatedRemoteNode(t *rapid.T, label string, key fedEnvelopeKey) core.NodeId {
	choice := rapid.IntRange(0, 4).Draw(t, label+"_remote_choice")
	switch {
	case choice <= 2 && !key.remoteNode.IsZero():
		return key.remoteNode
	case choice <= 3:
		raw := rapid.SampledFrom([]string{"node-a", "node-b", "node-c"}).Draw(t, label+"_remote_node")
		n, err := core.ParseNodeId(raw)
		if err != nil {
			t.Fatalf("ParseNodeId(%q): %v", raw, err)
		}
		return n
	default:
		return core.NodeId{}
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
