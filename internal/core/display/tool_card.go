package display

import (
	"encoding/json"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// RenderView projects a DisplayView IR into a formatted string for target.
func RenderView(view DisplayView, fmtCfg DisplayFormat, target RenderTarget, terminalWidth *uint16) string {
	ctx := CardRenderContext{Fmt: fmtCfg, Target: target, TerminalWidth: terminalWidth}
	switch view.Kind {
	case DisplayViewCard:
		if view.Card == nil {
			return ""
		}
		return RenderCard(*view.Card, ctx)
	case DisplayViewCardBatch:
		sep := "\n\n"
		if view.PlainCompact && target.Kind == RenderTargetKindPlain {
			sep = "\n"
		}
		parts := make([]string, len(view.Cards))
		for i, card := range view.Cards {
			parts[i] = RenderCard(card, ctx)
		}
		return strings.Join(parts, sep)
	case DisplayViewTable:
		if view.Table == nil {
			return ""
		}
		return RenderTable(*view.Table, fmtCfg, target)
	default:
		return ""
	}
}

// FormatInboundMessageWithStyle formats an inbound MessageRecord, routing synthetic broker alerts
// through FormatBrokerAlertWithStyle.
func FormatInboundMessageWithStyle(msg core.MessageRecord, now core.TimestampMs, fmtCfg DisplayFormat, target RenderTarget, terminalWidth *uint16) string {
	if alerts.IsBrokerAlert(msg) {
		return FormatBrokerAlertWithStyle(msg, fmtCfg, target, terminalWidth)
	}
	end := now
	if deliveredAt := msg.Status.DeliveredAt(); deliveredAt != nil {
		end = *deliveredAt
	}
	sentAge := FormatRelativeAge(end, msg.CreatedAt)
	return FormatMessageCard(
		MessageCard{
			Prefix:      fmtCfg.InboundPrefix,
			PeerSession: msg.FromSession.String(),
			ThreadID:    msg.ThreadID,
			ID:          msg.ID.Int64(),
			SentAge:     &sentAge,
			Body:        msg.Body,
		},
		CardRenderContext{Fmt: fmtCfg, Target: target, TerminalWidth: terminalWidth},
	)
}

// FormatInboundPlainWithStyle formats an inbound MessageRecord as compact plain text.
func FormatInboundPlainWithStyle(msg core.MessageRecord, fmtCfg DisplayFormat) string {
	if alerts.IsBrokerAlert(msg) {
		return FormatBrokerAlertPlainWithStyle(msg, fmtCfg)
	}
	var sentAge *string
	if deliveredAt := msg.Status.DeliveredAt(); deliveredAt != nil {
		age := FormatRelativeAge(*deliveredAt, msg.CreatedAt)
		sentAge = &age
	}
	return FormatMessageCard(
		MessageCard{
			Prefix:      fmtCfg.InboundPrefix,
			PeerSession: msg.FromSession.String(),
			ThreadID:    msg.ThreadID,
			ID:          msg.ID.Int64(),
			SentAge:     sentAge,
			Body:        msg.Body,
		},
		CardRenderContext{Fmt: fmtCfg, Target: PlainTarget()},
	)
}

// FormatRecipientWarning formats a liveness warning for send when the target is not actively listening.
func FormatRecipientWarning(toSession string, status core.RecipientStatus, lastSeenAt, now core.TimestampMs, fmtCfg DisplayFormat) *string {
	if status == core.RecipientStatusListening {
		return nil
	}
	sessionLabel := formatDenotedField(fmtCfg.SessionEmoji, fmtCfg.FieldConnector, toSession, false, false, PlainTarget())
	relative := FormatRelativeAge(now, lastSeenAt)
	absolute := FormatUTCTimestamp(lastSeenAt)
	var warning string
	switch status {
	case core.RecipientStatusIdle:
		warning = fmt.Sprintf("ℹ️ %s is not currently listening (last seen %s · %s) — message queued.", sessionLabel, relative, absolute)
	case core.RecipientStatusStale:
		warning = fmt.Sprintf("⚠️ %s is not active (last seen %s · %s) — message queued; call revoke to cancel.", sessionLabel, relative, absolute)
	default:
		return nil
	}
	return &warning
}

var canonicalToolNames = []string{"register", "query", "send", "revoke", "wait", "ack"}

func canonicalToolName(toolName string) (string, bool) {
	for _, canonical := range canonicalToolNames {
		if toolName == canonical {
			return canonical, true
		}
		if prefix, ok := strings.CutSuffix(toolName, canonical); ok && len(prefix) > 0 {
			last := prefix[len(prefix)-1]
			if last == '_' || last == ':' || last == '/' {
				return canonical, true
			}
		}
	}
	return "", false
}

// BuildToolResultView builds a pure DisplayView IR from a broker MCP tool response JSON object.
func BuildToolResultView(toolName string, envelope map[string]any, fmtCfg DisplayFormat, fallbackNowMs *int64) *DisplayView {
	canonical, ok := canonicalToolName(toolName)
	if !ok || envelope == nil {
		return nil
	}
	switch canonical {
	case "register":
		return buildRegisterView(envelope, fmtCfg)
	case "query":
		return buildQueryView(envelope, fmtCfg)
	case "send":
		return buildSendView(envelope, fmtCfg, fallbackNowMs)
	case "revoke":
		return buildRevokeView(envelope, fmtCfg)
	case "wait":
		return buildWaitView(envelope, fmtCfg, fallbackNowMs)
	case "ack":
		return buildAckView(envelope, fmtCfg)
	default:
		return nil
	}
}

// FormatToolResultCard formats a structured broker MCP tool response JSON envelope into a
// human-readable card for target, appending any piggybacked caller_awareness footer.
func FormatToolResultCard(toolName string, envelope map[string]any, fmtCfg DisplayFormat, target RenderTarget, nowMs int64) *string {
	var fallbackNow *int64
	canonical, _ := canonicalToolName(toolName)
	if target.Kind != RenderTargetKindPlain || canonical != "wait" {
		n := nowMs
		fallbackNow = &n
	}
	view := BuildToolResultView(toolName, envelope, fmtCfg, fallbackNow)
	if view == nil {
		return nil
	}
	rendered := RenderView(*view, fmtCfg, target, nil)

	var awareness *query.CallerAwareness
	if rawAw, ok := envelope["caller_awareness"]; ok && rawAw != nil {
		if b, err := json.Marshal(rawAw); err == nil {
			var parsed query.CallerAwareness
			if err := json.Unmarshal(b, &parsed); err == nil {
				awareness = &parsed
			}
		}
	}
	out := AppendAwarenessFooter(rendered, awareness, fmtCfg)
	return &out
}

func jsonString(obj map[string]any, key string) (string, bool) {
	v, ok := obj[key]
	if !ok {
		return "", false
	}
	s, ok := v.(string)
	if !ok {
		return "", false
	}
	trimmed := strings.TrimSpace(s)
	if trimmed == "" {
		return "", false
	}
	return trimmed, true
}

func jsonInt64(obj map[string]any, key string) (int64, bool) {
	v, ok := obj[key]
	if !ok {
		return 0, false
	}
	switch n := v.(type) {
	case float64:
		return int64(n), true
	case int64:
		return n, true
	case int:
		return int64(n), true
	case json.Number:
		parsed, err := n.Int64()
		return parsed, err == nil
	default:
		return 0, false
	}
}

func jsonBool(obj map[string]any, key string) (bool, bool) {
	v, ok := obj[key]
	if !ok {
		return false, false
	}
	b, ok := v.(bool)
	return b, ok
}

func jsonObject(obj map[string]any, key string) (map[string]any, bool) {
	v, ok := obj[key]
	if !ok {
		return nil, false
	}
	m, ok := v.(map[string]any)
	return m, ok
}

func jsonSlice(obj map[string]any, key string) ([]any, bool) {
	v, ok := obj[key]
	if !ok {
		return nil, false
	}
	s, ok := v.([]any)
	return s, ok
}

func buildRegisterView(envelope map[string]any, fmtCfg DisplayFormat) *DisplayView {
	var sessionID string
	if sessObj, ok := jsonObject(envelope, "session"); ok {
		sessionID, _ = jsonString(sessObj, "session_id")
	}
	if sessionID == "" {
		sessionID, _ = jsonString(envelope, "session_id")
	}
	if sessionID == "" {
		return nil
	}
	mode := core.RegisterModeListen
	if rawMode, ok := jsonString(envelope, "mode"); ok {
		if parsed, err := core.ParseRegisterMode(rawMode); err == nil {
			mode = parsed
		}
	}
	card := BuildRegistrationCard(sessionID, mode, nil, fmtCfg)
	return &DisplayView{Kind: DisplayViewCard, Card: &card}
}

func buildQueryView(envelope map[string]any, fmtCfg DisplayFormat) *DisplayView {
	view, _ := jsonString(envelope, "view")
	items, hasItems := jsonSlice(envelope, "items")
	if !hasItems {
		return nil
	}
	if view == "sessions" {
		rows := make([]SessionRow, 0, len(items))
		includeConv := false
		for _, raw := range items {
			entry, ok := raw.(map[string]any)
			if !ok {
				continue
			}
			sid, ok := jsonString(entry, "session_id")
			if !ok {
				continue
			}
			vendor, ok := jsonString(entry, "vendor")
			if !ok {
				vendor = "unknown"
			}
			unread64, _ := jsonInt64(entry, "unread_count")
			ws, _ := jsonString(entry, "workspace")
			var conv *string
			if c, ok := jsonString(entry, "conversation_id"); ok {
				conv = &c
				includeConv = true
			}
			rows = append(rows, SessionRow{
				SessionID:      sid,
				Vendor:         vendor,
				UnreadCount:    max(int(unread64), 0),
				Workspace:      ws,
				ConversationID: conv,
			})
		}
		table := BuildSessionsTableWithOptions(rows, fmtCfg, includeConv)
		return &DisplayView{Kind: DisplayViewTable, Table: &table}
	}

	var noun string
	switch view {
	case "messages":
		noun = "message"
	case "threads":
		noun = "thread"
	case "summary":
		noun = "summary bucket"
	default:
		return nil
	}
	plural := "s"
	if len(items) == 1 {
		plural = ""
	}
	suffix := fmt.Sprintf("%d %s%s", len(items), noun, plural)
	card := DisplayCard{
		Prefix: fmtCfg.SessionsPrefix,
		Suffix: &suffix,
	}
	return &DisplayView{Kind: DisplayViewCard, Card: &card}
}

func buildSendView(envelope map[string]any, fmtCfg DisplayFormat, fallbackNowMs *int64) *DisplayView {
	var outbound DisplayCard
	if msgObj, ok := jsonObject(envelope, "message"); ok {
		toSession, ok := jsonString(msgObj, "to_session")
		if !ok {
			return nil
		}
		id, ok := jsonInt64(msgObj, "id")
		if !ok {
			return nil
		}
		var threadID *string
		if t, ok := jsonString(msgObj, "thread_id"); ok {
			threadID = &t
		}
		state := core.DeliveryStatePending
		if rawState, ok := jsonString(msgObj, "state"); ok {
			if parsed, err := core.ParseDeliveryState(rawState); err == nil {
				state = parsed
			}
		}
		outbound = BuildOutboundConfirmationCardWithState(fmtCfg.OutboundPrefix, toSession, threadID, id, state, fmtCfg)
		if state != core.DeliveryStateQueuedForPeer {
			if warning, ok := jsonString(envelope, "recipient_warning"); ok {
				outbound.Warnings = append(outbound.Warnings, warning)
			}
		}
	} else if dryRun, ok := jsonBool(envelope, "dry_run"); ok && dryRun {
		matched, ok := jsonSlice(envelope, "matched_sessions")
		if !ok {
			return nil
		}
		items := make([]MultiRecipientItem, 0, len(matched))
		for _, v := range matched {
			if s, ok := v.(string); ok && strings.TrimSpace(s) != "" {
				items = append(items, MultiRecipientItem{SessionID: strings.TrimSpace(s)})
			}
		}
		outbound = BuildMultiMessageCard(MultiMessageCard{
			Prefix:     fmtCfg.OutboundPrefix,
			Recipients: items,
			DryRun:     true,
		}, fmtCfg)
	} else {
		deliveries, ok := jsonSlice(envelope, "deliveries")
		if !ok {
			return nil
		}
		items := make([]MultiRecipientItem, 0, len(deliveries))
		var threadID *string
		var warnings []string
		for _, rawDel := range deliveries {
			delObj, ok := rawDel.(map[string]any)
			if !ok {
				continue
			}
			if msgObj, ok := jsonObject(delObj, "message"); ok {
				if toSession, ok := jsonString(msgObj, "to_session"); ok {
					var idPtr *int64
					if id, ok := jsonInt64(msgObj, "id"); ok {
						idPtr = &id
					}
					if threadID == nil {
						if t, ok := jsonString(msgObj, "thread_id"); ok {
							threadID = &t
						}
					}
					items = append(items, MultiRecipientItem{SessionID: toSession, MessageID: idPtr})
				}
			}
			if w, ok := jsonString(delObj, "recipient_warning"); ok {
				warnings = append(warnings, w)
			}
		}
		if len(items) == 0 {
			return nil
		}
		outbound = BuildMultiMessageCard(MultiMessageCard{
			Prefix:     fmtCfg.OutboundPrefix,
			Recipients: items,
			ThreadID:   threadID,
		}, fmtCfg)
		outbound.Warnings = warnings
	}

	if dedup, ok := jsonBool(envelope, "deduplicated"); ok && dedup {
		var next string
		if outbound.Suffix != nil && *outbound.Suffix == "(queued_for_peer)" {
			next = "(queued_for_peer, deduplicated)"
		} else if outbound.Suffix != nil {
			next = *outbound.Suffix + " (deduplicated)"
		} else {
			next = "(deduplicated)"
		}
		outbound.Suffix = &next
	}

	if replyObj, ok := jsonObject(envelope, "reply"); ok {
		if replyCard := buildInboundCardFromJSON(replyObj, fmtCfg, fallbackNowMs); replyCard != nil {
			return &DisplayView{
				Kind:         DisplayViewCardBatch,
				Cards:        []DisplayCard{outbound, *replyCard},
				PlainCompact: false,
			}
		}
	}

	if timedOut, ok := jsonBool(envelope, "reply_timed_out"); ok && timedOut {
		outbound.Warnings = append(outbound.Warnings, "Timed out waiting for a reply.")
	}
	return &DisplayView{Kind: DisplayViewCard, Card: &outbound}
}

func buildRevokeView(envelope map[string]any, fmtCfg DisplayFormat) *DisplayView {
	msgObj, ok := jsonObject(envelope, "message")
	if !ok {
		return nil
	}
	toSession, ok := jsonString(msgObj, "to_session")
	if !ok {
		return nil
	}
	id, ok := jsonInt64(msgObj, "id")
	if !ok {
		return nil
	}
	remoteQueued, _ := jsonBool(envelope, "remote_revoke_queued")
	card := BuildRevokeCardWithRemote(toSession, id, remoteQueued, fmtCfg)
	return &DisplayView{Kind: DisplayViewCard, Card: &card}
}

func buildAckView(envelope map[string]any, fmtCfg DisplayFormat) *DisplayView {
	msgObj, ok := jsonObject(envelope, "message")
	if !ok {
		return nil
	}
	id, ok := jsonInt64(msgObj, "id")
	if !ok {
		return nil
	}
	ackState, ok := jsonString(msgObj, "ack_state")
	if !ok {
		return nil
	}
	suffix := ackState
	if note, ok := jsonString(msgObj, "ack_note"); ok {
		suffix = fmt.Sprintf("%s (%s)", ackState, note)
	}
	card := DisplayCard{
		Prefix: "✅ ❯",
		Badges: []DisplayBadge{
			{Emoji: fmtCfg.SequenceEmoji, Value: fmt.Sprintf("%d", id), Style: BadgeStyleCode},
		},
		Suffix: &suffix,
	}
	return &DisplayView{Kind: DisplayViewCard, Card: &card}
}

func buildWaitView(envelope map[string]any, fmtCfg DisplayFormat, fallbackNowMs *int64) *DisplayView {
	rawMessages, ok := jsonSlice(envelope, "messages")
	if !ok || len(rawMessages) == 0 {
		return nil
	}
	cards := make([]DisplayCard, 0, len(rawMessages))
	for _, raw := range rawMessages {
		obj, ok := raw.(map[string]any)
		if !ok {
			continue
		}
		if card := buildInboundCardFromJSON(obj, fmtCfg, fallbackNowMs); card != nil {
			cards = append(cards, *card)
		}
	}
	if len(cards) == 0 {
		return nil
	}
	return &DisplayView{
		Kind:         DisplayViewCardBatch,
		Cards:        cards,
		PlainCompact: true,
	}
}

func buildInboundCardFromJSON(obj map[string]any, fmtCfg DisplayFormat, fallbackNowMs *int64) *DisplayCard {
	meta := map[string]string{}
	if rawMeta, ok := jsonObject(obj, "metadata"); ok {
		for k, v := range rawMeta {
			if s, ok := v.(string); ok {
				meta[k] = s
			}
		}
	}
	id, ok := jsonInt64(obj, "id")
	if !ok {
		return nil
	}
	var threadID *string
	if t, ok := jsonString(obj, "thread_id"); ok {
		threadID = &t
	}
	body, _ := obj["body"].(string)

	if alerts.IsBrokerAlertMetadata(meta) {
		card := BuildBrokerAlertCardParts(id, threadID, body, meta, fmtCfg)
		return &card
	}

	fromSession, ok := jsonString(obj, "from_session")
	if !ok {
		return nil
	}
	var sentAge *string
	if createdRaw, ok := jsonInt64(obj, "created_at"); ok {
		if createdTs, err := core.NewTimestampMs(createdRaw); err == nil {
			var endTs *core.TimestampMs
			if delRaw, ok := jsonInt64(obj, "delivered_at"); ok {
				if ts, err := core.NewTimestampMs(delRaw); err == nil {
					endTs = &ts
				}
			} else if fallbackNowMs != nil {
				if ts, err := core.NewTimestampMs(*fallbackNowMs); err == nil {
					endTs = &ts
				}
			}
			if endTs != nil {
				age := FormatRelativeAge(*endTs, createdTs)
				sentAge = &age
			}
		}
	}
	card := BuildMessageCard(MessageCard{
		Prefix:      fmtCfg.InboundPrefix,
		PeerSession: fromSession,
		ThreadID:    threadID,
		ID:          id,
		SentAge:     sentAge,
		Body:        body,
	}, fmtCfg)
	return &card
}
