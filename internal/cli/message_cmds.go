package cli

import (
	"fmt"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// --- wait ---

func newWaitCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		session    string
		timeout    int64
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "wait",
		Short: "Drain or wait for inbound messages over loopback HTTP in zero LLM turns",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			creds := client.ResolveCredentialsFromEnv(session, secret)
			params := broker.WaitForMessageParams{
				TimeoutSeconds: &timeout,
			}
			if creds.SessionID != "" {
				s := creds.SessionID
				params.SessionID = &s
			}
			if creds.SessionSecret != "" {
				s := creds.SessionSecret
				params.SessionSecret = &s
			}
			resp, err := c.WaitForMessage(cmd.Context(), params)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			return emitBrokerEnvelope(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "wait", jsonOut, fmtCfg, "", func(payload broker.WaitForMessageResponse) string {
				target := DetectCLIRenderTarget(display.PreviewModeAuto)
				now, _ := core.NewTimestampMs(time.Now().UnixMilli())
				return formatWaitResponse(payload, timeout, fmtCfg, target, &now)
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&session, "session", "", "Session ID to drain or wait on")
	cmd.Flags().Int64Var(&timeout, "timeout", 0, "Wait timeout in seconds (0 drain, >0 bounded, -1 block indefinitely)")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /messages/wait")
	return cmd
}

func formatWaitResponse(
	resp broker.WaitForMessageResponse,
	timeoutSeconds int64,
	fmtCfg display.DisplayFormat,
	target display.RenderTarget,
	now *core.TimestampMs,
) string {
	if len(resp.Messages) > 0 {
		allHaveBodies := true
		for _, m := range resp.Messages {
			if m.Body == nil {
				allHaveBodies = false
				break
			}
		}
		if allHaveBodies {
			ctx := display.CardRenderContext{Fmt: fmtCfg, Target: target}
			cards := make([]string, 0, len(resp.Messages))
			for _, msg := range resp.Messages {
				body := ""
				if msg.Body != nil {
					body = *msg.Body
				}
				if msg.FromSession.String() == core.BrokerSystemSessionID && alerts.IsBrokerAlertMetadata(msg.Metadata) {
					card := display.BuildBrokerAlertCardParts(msg.ID.Int64(), msg.ThreadID, body, msg.Metadata, fmtCfg)
					cards = append(cards, display.RenderCard(card, ctx))
					continue
				}
				var sentAge *string
				refTS := msg.DeliveredAt
				if refTS == nil {
					refTS = now
				}
				if refTS != nil {
					age := display.FormatRelativeAge(*refTS, msg.CreatedAt)
					sentAge = &age
				}
				cards = append(cards, display.FormatMessageCard(display.MessageCard{
					Prefix:      fmtCfg.InboundPrefix,
					PeerSession: msg.FromSession.String(),
					ThreadID:    msg.ThreadID,
					ID:          msg.ID.Int64(),
					SentAge:     sentAge,
					Body:        body,
				}, ctx))
			}
			return strings.Join(cards, "\n\n")
		}
		if resp.Rendered != nil {
			return *resp.Rendered
		}
	}
	switch {
	case resp.BrokerRestarting:
		return "Broker is restarting; wait interrupted."
	case resp.Cancelled:
		return "Wait cancelled."
	case resp.TimedOut && timeoutSeconds == 0:
		return "No unread messages."
	case resp.TimedOut:
		return "Timed out waiting for messages."
	default:
		return "No unread messages."
	}
}

// --- revoke ---

func newRevokeCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		from       string
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "revoke <message_id>",
		Short: "Revoke an unread message over loopback HTTP in zero LLM turns",
		Args:  cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			msgID, err := strconv.ParseInt(args[0], 10, 64)
			if err != nil {
				return fmt.Errorf("invalid message_id %q: %w", args[0], err)
			}
			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			creds := client.ResolveCredentialsFromEnv(from, secret)
			params := broker.RevokeMessageParams{MessageID: msgID}
			if creds.SessionID != "" {
				s := creds.SessionID
				params.FromSession = &s
			}
			if creds.SessionSecret != "" {
				s := creds.SessionSecret
				params.SessionSecret = &s
			}
			resp, err := c.RevokeMessage(cmd.Context(), params)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			return emitBrokerEnvelope(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "revoke", jsonOut, fmtCfg, "", func(payload broker.RevokeMessageResponse) string {
				target := DetectCLIRenderTarget(display.PreviewModeAuto)
				card := display.BuildRevokeCardWithRemote(payload.Message.ToSession.String(), payload.Message.ID.Int64(), payload.RemoteRevokeQueued, fmtCfg)
				return display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: target})
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&from, "from", "", "Caller session ID")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /messages/revoke")
	return cmd
}

// --- ack ---

func newAckCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		note       string
		from       string
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "ack <message_id> <accepted|started|finished|failed>",
		Short: "Report recipient acknowledgment status for a message",
		Args:  cobra.ExactArgs(2),
		RunE: func(cmd *cobra.Command, args []string) error {
			msgID, err := strconv.ParseInt(args[0], 10, 64)
			if err != nil {
				return fmt.Errorf("invalid message_id %q: %w", args[0], err)
			}
			status, err := core.ParseAckStatus(args[1])
			if err != nil {
				return err
			}
			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			creds := client.ResolveCredentialsFromEnv(from, secret)
			params := broker.AckMessageParams{
				MessageID: msgID,
				Status:    status,
			}
			if cmd.Flags().Changed("note") {
				n := note
				params.Note = &n
			}
			if creds.SessionID != "" {
				s := creds.SessionID
				params.SessionID = &s
			}
			if creds.SessionSecret != "" {
				s := creds.SessionSecret
				params.SessionSecret = &s
			}
			resp, err := c.AckMessage(cmd.Context(), params)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			return emitBrokerEnvelope(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "ack", jsonOut, fmtCfg, "", func(payload broker.AckMessageResponse) string {
				msg := payload.Message
				base := fmt.Sprintf("Acknowledged message #%d as %s (delivery: %s)", msg.ID.Int64(), string(msg.AckState), string(msg.Status.State()))
				if msg.AckNote != nil && *msg.AckNote != "" {
					return base + " — " + *msg.AckNote
				}
				return base
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&note, "note", "", "Optional short note (<= 500 UTF-8 bytes)")
	cmd.Flags().StringVar(&from, "from", "", "Caller session ID")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from POST /messages/{id}/status")
	return cmd
}

// --- messages ---

func newMessagesCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		filter     MessageFilterArgs
		peer       string
		sinceID    int64
		from       string
		state      []string
		sessionID  string
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "messages",
		Short: "Retrieve conversation history or filter messages over loopback HTTP",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			conflictFlags := []string{"to", "state", "status", "sender-status", "ack-state", "ack-expired", "min-age", "max-age", "created-after", "created-before", "sort", "no-body"}
			for _, excl := range []string{"peer", "since-id"} {
				if cmd.Flags().Changed(excl) {
					for _, cf := range conflictFlags {
						if cmd.Flags().Changed(cf) {
							return fmt.Errorf("--%s cannot be combined with --%s", excl, cf)
						}
					}
				}
			}

			usesUniformQuery := filter.To != "" ||
				(from != "" && peer == "" && !cmd.Flags().Changed("since-id")) ||
				len(state) > 0 || len(filter.Status) > 0 || len(filter.SenderStatus) > 0 ||
				len(filter.AckState) > 0 || cmd.Flags().Changed("ack-expired") ||
				filter.MinAge != "" || filter.MaxAge != "" || filter.CreatedAfter != "" ||
				filter.CreatedBefore != "" || filter.Sort != "" || filter.NoBody

			includeArchivePtr, err := filter.EffectiveIncludeArchive(cmd.Flags())
			if err != nil {
				return err
			}

			if usesUniformQuery {
				var ackExpPtr *bool
				if cmd.Flags().Changed("ack-expired") {
					v := filter.AckExpired
					ackExpPtr = &v
				}
				var limitPtr *int
				if cmd.Flags().Changed("limit") {
					v := filter.Limit
					limitPtr = &v
				}
				var sincePtr *int64
				if cmd.Flags().Changed("since-id") {
					v := sinceID
					sincePtr = &v
				}
				return runQueryCLI(cmd.Context(), cmd.OutOrStdout(), cmd.ErrOrStderr(), &brokerArgs, queryCLIOptions{
					View:           query.QueryViewMessages,
					From:           from,
					To:             filter.To,
					Peer:           peer,
					Thread:         filter.Thread,
					SinceID:        sincePtr,
					State:          state,
					Status:         filter.Status,
					SenderStatus:   filter.SenderStatus,
					AckState:       filter.AckState,
					AckExpired:     ackExpPtr,
					MinAge:         filter.MinAge,
					MaxAge:         filter.MaxAge,
					CreatedAfter:   filter.CreatedAfter,
					CreatedBefore:  filter.CreatedBefore,
					Sort:           filter.Sort,
					Limit:          limitPtr,
					NoBody:         filter.NoBody,
					IncludeArchive: includeArchivePtr,
					SessionID:      sessionID,
					SessionSecret:  secret,
					JSON:           jsonOut,
				})
			}

			// History mode
			var sincePtr *core.MessageId
			sortOrder := query.QuerySortCreatedDesc
			if cmd.Flags().Changed("since-id") {
				id, err := core.NewMessageId(sinceID)
				if err != nil {
					return fmt.Errorf("messages error: invalid --since-id: %w", err)
				}
				sincePtr = &id
				sortOrder = query.QuerySortIDAsc
			}
			var msgFilter *query.MessageFilter
			var fromPtr, peerPtr, threadPtr *string
			if strings.TrimSpace(from) != "" {
				s := strings.TrimSpace(from)
				fromPtr = &s
			}
			if strings.TrimSpace(peer) != "" {
				s := strings.TrimSpace(peer)
				peerPtr = &s
			}
			if strings.TrimSpace(filter.Thread) != "" {
				s := strings.TrimSpace(filter.Thread)
				threadPtr = &s
			}
			if fromPtr != nil || peerPtr != nil || threadPtr != nil || sincePtr != nil {
				msgFilter = &query.MessageFilter{
					FromSession: fromPtr,
					Peer:        peerPtr,
					ThreadID:    threadPtr,
					SinceID:     sincePtr,
				}
			}
			var limitPtr *int
			if cmd.Flags().Changed("limit") {
				v := filter.Limit
				limitPtr = &v
			}
			includeBody := true
			q := query.Query{
				View:           query.QueryViewMessages,
				Messages:       msgFilter,
				Sort:           &sortOrder,
				Limit:          limitPtr,
				IncludeBody:    &includeBody,
				IncludeArchive: includeArchivePtr,
			}
			if err := q.Validate(); err != nil {
				return fmt.Errorf("messages error: %w", err)
			}

			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			creds := client.ResolveCredentialsFromEnv(sessionID, secret)
			resp, err := c.QueryWithAuth(cmd.Context(), q, creds.SessionID, creds.SessionSecret)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			if !cmd.Flags().Changed("since-id") && resp.IsSuccess() && resp.Data != nil {
				msgs := resp.Data.Data.Messages
				for i, j := 0, len(msgs)-1; i < j; i, j = i+1, j-1 {
					msgs[i], msgs[j] = msgs[j], msgs[i]
				}
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			return emitBrokerEnvelope(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "messages", jsonOut, fmtCfg, "", func(data query.QueryResponse) string {
				target := DetectCLIRenderTarget(display.PreviewModeAuto)
				now, _ := core.NewTimestampMs(time.Now().UnixMilli())
				return formatMessageRows(data.Messages, creds.SessionID, fmtCfg, target, &now)
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	filter.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&peer, "peer", "", "Filter history to messages exchanged with a specific peer session")
	cmd.Flags().Int64Var(&sinceID, "since-id", 0, "Return messages with ID strictly greater than <ID>")
	cmd.Flags().StringVar(&from, "from", "", "Filter messages by sender session ID or `*`/`?` glob")
	cmd.Flags().StringSliceVar(&state, "state", nil, "Filter messages by delivery state")
	cmd.Flags().StringVar(&sessionID, "session-id", "", "Caller session ID for authenticated reads")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret")
	cmd.Flags().StringVar(&secret, "session-secret", "", "Alias for --secret")
	_ = cmd.Flags().MarkHidden("session-secret")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /messages or POST /query")
	cmd.MarkFlagsMutuallyExclusive("include-archive", "no-archive")
	return cmd
}

func formatMessageRows(
	messages []query.MessageQueryRow,
	callerSession string,
	fmtCfg display.DisplayFormat,
	target display.RenderTarget,
	now *core.TimestampMs,
) string {
	if len(messages) == 0 {
		return "No matching messages."
	}
	ctx := display.CardRenderContext{Fmt: fmtCfg, Target: target}
	cards := make([]string, 0, len(messages))
	for _, msg := range messages {
		body := ""
		if msg.Body != nil {
			body = *msg.Body
		}
		if msg.FromSession.String() == core.BrokerSystemSessionID && alerts.IsBrokerAlertMetadata(msg.Metadata) {
			card := display.BuildBrokerAlertCardParts(msg.ID.Int64(), msg.ThreadID, body, msg.Metadata, fmtCfg)
			cards = append(cards, display.RenderCard(card, ctx))
			continue
		}
		isOutbound := callerSession != "" && msg.FromSession.String() == callerSession
		prefix := fmtCfg.InboundPrefix
		peer := msg.FromSession.String()
		if isOutbound {
			prefix = fmtCfg.OutboundPrefix
			peer = msg.ToSession.String()
		}
		var sentAge *string
		if now != nil {
			age := display.FormatRelativeAge(*now, msg.CreatedAt)
			sentAge = &age
		}
		card := display.FormatMessageCard(display.MessageCard{
			Prefix:      prefix,
			PeerSession: peer,
			ThreadID:    msg.ThreadID,
			ID:          msg.ID.Int64(),
			SentAge:     sentAge,
			Body:        body,
		}, ctx)
		if msg.RequireAck || msg.AckExpired {
			parts := []string{
				fmt.Sprintf("ack_state: %s", string(msg.AckState)),
				fmt.Sprintf("delivery_attempts: %d", msg.DeliveryAttempts),
			}
			if msg.AckDeadlineAtMs != nil {
				parts = append(parts, fmt.Sprintf("ack_deadline_at_ms: %d", msg.AckDeadlineAtMs.Int64()))
			}
			parts = append(parts, fmt.Sprintf("ack_expired: %v", msg.AckExpired))
			card += "\n" + strings.Join(parts, " | ")
		}
		cards = append(cards, card)
	}
	return strings.Join(cards, "\n\n")
}
