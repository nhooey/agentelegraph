package display

import (
	"fmt"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

func formatUnreadAlertSuffix(deliveryState core.DeliveryState, recipientStatus *core.RecipientStatus, toSession *core.SessionId) string {
	var remoteNode *core.NodeId
	if toSession != nil {
		if addr, err := core.ParsePeerAddress(toSession.String()); err == nil {
			remoteNode = addr.Node()
		}
	}
	switch {
	case deliveryState == core.DeliveryStateQueuedForPeer:
		if remoteNode != nil {
			return fmt.Sprintf("(still queued_for_peer; peer %s unreachable or buffered)", *remoteNode)
		}
		return "(still queued_for_peer)"
	case deliveryState == core.DeliveryStatePending && recipientStatus != nil:
		return fmt.Sprintf("(still pending, %s)", *recipientStatus)
	case deliveryState == core.DeliveryStatePending && recipientStatus == nil:
		if remoteNode != nil {
			return fmt.Sprintf("(still pending on peer %s)", *remoteNode)
		}
		return "(still pending)"
	case recipientStatus != nil:
		return fmt.Sprintf("(still %s, %s)", deliveryState, *recipientStatus)
	default:
		return fmt.Sprintf("(still %s)", deliveryState)
	}
}

func buildStructuredUnreadAlertCard(meta alerts.UnreadTimeoutAlertMeta, threadID *string, body string, fmtCfg DisplayFormat) DisplayCard {
	waited := FormatDurationSeconds(meta.WaitedSeconds)
	prefix := fmt.Sprintf("%s Unread after %s:", fmtCfg.UnreadAlertPrefix, waited)

	badges := make([]DisplayBadge, 0, 3)
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SessionEmoji,
		Value: meta.OriginalToSession.String(),
		Style: BadgeStyleCode,
	})
	if tb := threadBadge(threadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SequenceEmoji,
		Value: meta.OriginalMessageID.String(),
		Style: BadgeStyleCode,
	})

	rawLines := normalizedBodyLines(body)
	var bodyLines []string
	if len(rawLines) > 1 {
		bodyLines = rawLines
	}

	suffix := formatUnreadAlertSuffix(meta.DeliveryState, meta.RecipientStatus, &meta.OriginalToSession)
	return DisplayCard{
		Prefix:    prefix,
		Badges:    badges,
		Suffix:    &suffix,
		BodyLines: bodyLines,
	}
}

func buildFallbackUnreadAlertCard(messageID int64, threadID *string, body string, metadata map[string]string, fmtCfg DisplayFormat) DisplayCard {
	prefix := fmtCfg.UnreadAlertPrefix
	if rawWaited, ok := metadata[alerts.AlertMetaWaitedSecondsKey]; ok {
		if secs, err := strconv.ParseUint(strings.TrimSpace(rawWaited), 10, 64); err == nil {
			prefix = fmt.Sprintf("%s Unread after %s:", fmtCfg.UnreadAlertPrefix, FormatDurationSeconds(secs))
		}
	}

	var origTo *core.SessionId
	badges := make([]DisplayBadge, 0, 3)
	if rawTo, ok := metadata[alerts.AlertMetaOriginalToSessionKey]; ok {
		if sid, err := core.ParseSessionId(rawTo); err == nil {
			origTo = &sid
			badges = append(badges, DisplayBadge{
				Emoji: fmtCfg.SessionEmoji,
				Value: sid.String(),
				Style: BadgeStyleCode,
			})
		}
	}
	if tb := threadBadge(threadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}

	seqID := messageID
	if rawID, ok := metadata[alerts.AlertMetaOriginalMessageIDKey]; ok {
		if id, err := strconv.ParseInt(strings.TrimSpace(rawID), 10, 64); err == nil {
			if mid, midErr := core.NewMessageId(id); midErr == nil {
				seqID = mid.Int64()
			}
		}
	}
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SequenceEmoji,
		Value: strconv.FormatInt(seqID, 10),
		Style: BadgeStyleCode,
	})

	var parsedState *core.DeliveryState
	if rawState, ok := metadata[alerts.AlertMetaDeliveryStateKey]; ok {
		if st, err := core.ParseDeliveryState(rawState); err == nil {
			parsedState = &st
		}
	}
	var parsedStatus *core.RecipientStatus
	if rawStatus, ok := metadata[alerts.AlertMetaRecipientStatusKey]; ok {
		if st, err := core.ParseRecipientStatus(rawStatus); err == nil {
			parsedStatus = &st
		}
	}

	var suffix *string
	if parsedState != nil {
		s := formatUnreadAlertSuffix(*parsedState, parsedStatus, origTo)
		suffix = &s
	} else if parsedStatus != nil {
		s := formatUnreadAlertSuffix(core.DeliveryStatePending, parsedStatus, origTo)
		suffix = &s
	}

	return DisplayCard{
		Prefix:    prefix,
		Badges:    badges,
		Suffix:    suffix,
		BodyLines: normalizedBodyLines(body),
	}
}

// BuildUnreadAlertCardParts builds a pure DisplayCard IR for a synthetic unread-timeout alert.
func BuildUnreadAlertCardParts(messageID int64, threadID *string, body string, metadata map[string]string, fmtCfg DisplayFormat) DisplayCard {
	if meta, ok := alerts.ParseUnreadTimeoutAlertMeta(metadata); ok {
		return buildStructuredUnreadAlertCard(meta, threadID, body, fmtCfg)
	}
	return buildFallbackUnreadAlertCard(messageID, threadID, body, metadata, fmtCfg)
}

// BuildUnreadAlertCard builds a pure DisplayCard IR from a synthetic unread-timeout alert MessageRecord.
func BuildUnreadAlertCard(msg core.MessageRecord, fmtCfg DisplayFormat) DisplayCard {
	return BuildUnreadAlertCardParts(msg.ID.Int64(), msg.ThreadID, msg.Body, msg.Metadata, fmtCfg)
}

func buildStructuredAckTimeoutAlertCard(meta alerts.AckTimeoutAlertMeta, threadID *string, body string, fmtCfg DisplayFormat) DisplayCard {
	waited := FormatDurationSeconds(meta.WaitedSeconds)
	prefix := fmt.Sprintf("%s Ack lease expired after %s:", fmtCfg.UnreadAlertPrefix, waited)

	badges := make([]DisplayBadge, 0, 3)
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SessionEmoji,
		Value: meta.OriginalToSession.String(),
		Style: BadgeStyleCode,
	})
	if tb := threadBadge(threadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SequenceEmoji,
		Value: meta.OriginalMessageID.String(),
		Style: BadgeStyleCode,
	})

	rawLines := normalizedBodyLines(body)
	var bodyLines []string
	if len(rawLines) > 1 {
		bodyLines = rawLines
	}

	var remoteNode *core.NodeId
	if addr, err := core.ParsePeerAddress(meta.OriginalToSession.String()); err == nil {
		remoteNode = addr.Node()
	}
	var suffix string
	switch {
	case meta.RecipientStatus != nil:
		suffix = fmt.Sprintf("(still %s, %s)", meta.AckState, *meta.RecipientStatus)
	case remoteNode != nil:
		suffix = fmt.Sprintf("(still %s on peer %s)", meta.AckState, *remoteNode)
	default:
		suffix = fmt.Sprintf("(still %s)", meta.AckState)
	}

	return DisplayCard{
		Prefix:    prefix,
		Badges:    badges,
		Suffix:    &suffix,
		BodyLines: bodyLines,
	}
}

func buildFallbackAckTimeoutAlertCard(messageID int64, threadID *string, body string, metadata map[string]string, fmtCfg DisplayFormat) DisplayCard {
	prefix := fmtCfg.UnreadAlertPrefix + " Ack lease expired:"
	if rawWaited, ok := metadata[alerts.AlertMetaWaitedSecondsKey]; ok {
		if secs, err := strconv.ParseUint(strings.TrimSpace(rawWaited), 10, 64); err == nil {
			prefix = fmt.Sprintf("%s Ack lease expired after %s:", fmtCfg.UnreadAlertPrefix, FormatDurationSeconds(secs))
		}
	}

	badges := make([]DisplayBadge, 0, 3)
	if rawTo, ok := metadata[alerts.AlertMetaOriginalToSessionKey]; ok {
		if sid, err := core.ParseSessionId(rawTo); err == nil {
			badges = append(badges, DisplayBadge{
				Emoji: fmtCfg.SessionEmoji,
				Value: sid.String(),
				Style: BadgeStyleCode,
			})
		}
	}
	if tb := threadBadge(threadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}
	seqID := messageID
	if rawID, ok := metadata[alerts.AlertMetaOriginalMessageIDKey]; ok {
		if id, err := strconv.ParseInt(strings.TrimSpace(rawID), 10, 64); err == nil {
			if mid, midErr := core.NewMessageId(id); midErr == nil {
				seqID = mid.Int64()
			}
		}
	}
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SequenceEmoji,
		Value: strconv.FormatInt(seqID, 10),
		Style: BadgeStyleCode,
	})

	var ackState *core.AckState
	if rawAck, ok := metadata[alerts.AlertMetaAckStateKey]; ok {
		if st, err := core.ParseAckState(rawAck); err == nil {
			ackState = &st
		}
	}
	var status *core.RecipientStatus
	if rawStatus, ok := metadata[alerts.AlertMetaRecipientStatusKey]; ok {
		if st, err := core.ParseRecipientStatus(rawStatus); err == nil {
			status = &st
		}
	}

	var suffix *string
	switch {
	case ackState != nil && status != nil:
		s := fmt.Sprintf("(still %s, %s)", *ackState, *status)
		suffix = &s
	case ackState != nil:
		s := fmt.Sprintf("(still %s)", *ackState)
		suffix = &s
	case status != nil:
		s := fmt.Sprintf("(%s)", *status)
		suffix = &s
	}

	return DisplayCard{
		Prefix:    prefix,
		Badges:    badges,
		Suffix:    suffix,
		BodyLines: normalizedBodyLines(body),
	}
}

// BuildAckTimeoutAlertCardParts builds a pure DisplayCard IR for a synthetic ack-timeout alert.
func BuildAckTimeoutAlertCardParts(messageID int64, threadID *string, body string, metadata map[string]string, fmtCfg DisplayFormat) DisplayCard {
	if meta, ok := alerts.ParseAckTimeoutAlertMeta(metadata); ok {
		return buildStructuredAckTimeoutAlertCard(meta, threadID, body, fmtCfg)
	}
	return buildFallbackAckTimeoutAlertCard(messageID, threadID, body, metadata, fmtCfg)
}

// BuildBrokerAlertCardParts builds a pure DisplayCard IR for any broker-originated synthetic alert.
func BuildBrokerAlertCardParts(messageID int64, threadID *string, body string, metadata map[string]string, fmtCfg DisplayFormat) DisplayCard {
	if alerts.IsAckTimeoutAlertMetadata(metadata) {
		return BuildAckTimeoutAlertCardParts(messageID, threadID, body, metadata, fmtCfg)
	}
	return BuildUnreadAlertCardParts(messageID, threadID, body, metadata, fmtCfg)
}

// BuildBrokerAlertCard builds a pure DisplayCard IR from any broker-originated synthetic alert MessageRecord.
func BuildBrokerAlertCard(msg core.MessageRecord, fmtCfg DisplayFormat) DisplayCard {
	return BuildBrokerAlertCardParts(msg.ID.Int64(), msg.ThreadID, msg.Body, msg.Metadata, fmtCfg)
}

// FormatBrokerAlertWithStyle formats a broker alert MessageRecord for target.
func FormatBrokerAlertWithStyle(msg core.MessageRecord, fmtCfg DisplayFormat, target RenderTarget, terminalWidth *uint16) string {
	return RenderCard(
		BuildBrokerAlertCard(msg, fmtCfg),
		CardRenderContext{Fmt: fmtCfg, Target: target, TerminalWidth: terminalWidth},
	)
}

// FormatBrokerAlertPlainWithStyle formats a broker alert MessageRecord as compact plain text.
func FormatBrokerAlertPlainWithStyle(msg core.MessageRecord, fmtCfg DisplayFormat) string {
	return FormatBrokerAlertWithStyle(msg, fmtCfg, PlainTarget(), nil)
}
