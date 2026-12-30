package cli

import (
	"encoding/json"
	"fmt"
	"io"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// --- send ---

func newSendCmd() *cobra.Command {
	var (
		brokerArgs            BrokerEndpointArgs
		bodyFlag              string
		stdinFlag             bool
		toFilterJSON          string
		filterSessionID       string
		filterConversationID  string
		filterVendor          []string
		filterWorkspace       string
		filterMode            []string
		filterStatus          []string
		excludeSessions       []string
		includeSelf           bool
		maxRecipients         int
		minRecipients         int
		thread                string
		idempotencyKey        string
		requireAck            bool
		ackTimeoutSeconds     uint64
		notifyUnreadAfterSecs uint64
		waitReply             uint64
		from                  string
		secret                string
		dryRun                bool
		jsonOut               bool
	)
	cmd := &cobra.Command{
		Use:   "send [to_session] [body]",
		Short: "Send a peer message over loopback HTTP in zero LLM turns",
		Args:  cobra.MaximumNArgs(2),
		RunE: func(cmd *cobra.Command, args []string) error {
			if cmd.Flags().Changed("ack-timeout-seconds") && !requireAck {
				return fmt.Errorf("--ack-timeout-seconds requires --require-ack")
			}
			var posTo, posBody string
			if len(args) >= 1 {
				posTo = args[0]
			}
			if len(args) >= 2 {
				posBody = args[1]
			}
			hasFilterFacets := toFilterJSON != "" || filterSessionID != "" || filterConversationID != "" ||
				len(filterVendor) > 0 || filterWorkspace != "" || len(filterMode) > 0 ||
				len(filterStatus) > 0 || len(excludeSessions) > 0 || includeSelf
			hasExplicitBody := stdinFlag || cmd.Flags().Changed("body")

			var toSessionPtr *string
			var positionalBody string
			if hasFilterFacets {
				if posTo != "" && (posBody != "" || hasExplicitBody) {
					return fmt.Errorf("send error: cannot combine positional <to_session> with --to-filter / --filter-* flags")
				}
				if posBody != "" {
					positionalBody = posBody
				} else {
					positionalBody = posTo
				}
			} else {
				if posTo != "" {
					s := posTo
					toSessionPtr = &s
				}
				positionalBody = posBody
			}

			var toFilter *query.SessionSelector
			if toFilterJSON != "" {
				var parsed query.SessionSelector
				if err := json.Unmarshal([]byte(toFilterJSON), &parsed); err != nil {
					return fmt.Errorf("send error: invalid --to-filter JSON: %w", err)
				}
				toFilter = &parsed
			} else if hasFilterFacets {
				toFilter = &query.SessionSelector{}
			}
			if toFilter != nil {
				if filterSessionID != "" {
					s := filterSessionID
					toFilter.SessionID = &s
				}
				if filterConversationID != "" {
					s := filterConversationID
					toFilter.ConversationID = &s
				}
				for _, rawV := range filterVendor {
					v, err := core.ParseClientVendor(rawV)
					if err != nil {
						return fmt.Errorf("send error: invalid --filter-vendor %q: %w", rawV, err)
					}
					toFilter.Vendor = append(toFilter.Vendor, v)
				}
				if filterWorkspace != "" {
					s := filterWorkspace
					toFilter.Workspace = &s
				}
				for _, rawM := range filterMode {
					m, err := core.ParseRegisterMode(rawM)
					if err != nil {
						return fmt.Errorf("send error: invalid --filter-mode %q: %w", rawM, err)
					}
					toFilter.Mode = append(toFilter.Mode, m)
				}
				for _, rawS := range filterStatus {
					st, err := core.ParseRecipientStatus(rawS)
					if err != nil {
						return fmt.Errorf("send error: invalid --filter-status %q: %w", rawS, err)
					}
					toFilter.Status = append(toFilter.Status, st)
				}
				toFilter.ExcludeSessions = append(toFilter.ExcludeSessions, excludeSessions...)
				if includeSelf {
					f := false
					toFilter.ExcludeSelf = &f
				}
			}

			var body string
			switch {
			case stdinFlag:
				raw, err := io.ReadAll(cmd.InOrStdin())
				if err != nil {
					return fmt.Errorf("send error: failed to read stdin: %w", err)
				}
				body = string(raw)
			case cmd.Flags().Changed("body"):
				body = bodyFlag
			case positionalBody != "":
				body = positionalBody
			default:
				return fmt.Errorf("send error: missing message body: pass <body>, --body <text>, or --stdin")
			}

			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			creds := client.ResolveCredentialsFromEnv(from, secret)
			params := broker.SendMessageParams{
				ToSession: toSessionPtr,
				ToFilter:  toFilter,
				DryRun:    dryRun,
				Body:      body,
			}
			if creds.SessionID != "" {
				s := creds.SessionID
				params.FromSession = &s
			}
			if creds.SessionSecret != "" {
				s := creds.SessionSecret
				params.SessionSecret = &s
			}
			if cmd.Flags().Changed("max-recipients") {
				v := maxRecipients
				params.MaxRecipients = &v
			}
			if cmd.Flags().Changed("min-recipients") {
				v := minRecipients
				params.MinRecipients = &v
			}
			if strings.TrimSpace(thread) != "" {
				s := thread
				params.ThreadID = &s
			}
			if strings.TrimSpace(idempotencyKey) != "" {
				s := idempotencyKey
				params.IdempotencyKey = &s
			}
			if requireAck {
				t := true
				params.RequireAck = &t
			}
			if cmd.Flags().Changed("ack-timeout-seconds") {
				v := ackTimeoutSeconds
				params.AckTimeoutSeconds = &v
			}
			if cmd.Flags().Changed("notify-if-unread-after-seconds") {
				v := notifyUnreadAfterSecs
				params.NotifyIfUnreadAfterSeconds = &v
			}
			if cmd.Flags().Changed("wait-reply") {
				v := waitReply
				params.WaitReplySeconds = &v
			}

			resp, err := c.SendMessage(cmd.Context(), params)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			return emitBrokerEnvelope(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "send", jsonOut, fmtCfg, "", func(payload broker.SendMessageResponse) string {
				target := DetectCLIRenderTarget(display.PreviewModeAuto)
				now, _ := core.NewTimestampMs(time.Now().UnixMilli())
				return formatSendResponse(payload, params.Body, params.ThreadID, fmtCfg, target, &now)
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&bodyFlag, "body", "", "Explicit message body text")
	cmd.Flags().BoolVar(&stdinFlag, "stdin", false, "Read message body from stdin")
	cmd.MarkFlagsMutuallyExclusive("body", "stdin")
	cmd.Flags().StringVar(&toFilterJSON, "to-filter", "", "Raw JSON SessionFilter object for multi-recipient dispatch")
	cmd.Flags().StringVar(&filterSessionID, "filter-session-id", "", "Session ID glob facet for filtered sends")
	cmd.Flags().StringVar(&filterConversationID, "filter-conversation-id", "", "Conversation ID glob facet for filtered sends")
	cmd.Flags().StringSliceVar(&filterVendor, "filter-vendor", nil, "Vendor facet for filtered sends")
	cmd.Flags().StringVar(&filterWorkspace, "filter-workspace", "", "Workspace glob facet for filtered sends")
	cmd.Flags().StringSliceVar(&filterMode, "filter-mode", nil, "Registration mode facet for filtered sends")
	cmd.Flags().StringSliceVar(&filterStatus, "filter-status", nil, "Live status facet for filtered sends")
	cmd.Flags().StringSliceVar(&excludeSessions, "exclude-session", nil, "Session ID to exclude from filtered sends")
	cmd.Flags().StringSliceVar(&excludeSessions, "exclude-sessions", nil, "Alias for --exclude-session")
	_ = cmd.Flags().MarkHidden("exclude-sessions")
	cmd.Flags().BoolVar(&includeSelf, "include-self", false, "Include the caller's own session in filtered sends")
	cmd.Flags().IntVar(&maxRecipients, "max-recipients", 0, "Upper bound on matched recipients for filtered sends")
	cmd.Flags().IntVar(&minRecipients, "min-recipients", 0, "Lower bound on matched recipients for filtered sends")
	cmd.Flags().StringVar(&thread, "thread", "", "Human-readable subject for the message thread")
	cmd.Flags().StringVar(&idempotencyKey, "idempotency-key", "", "Optional idempotency key for deduplicating retries")
	cmd.Flags().BoolVar(&requireAck, "require-ack", false, "Require explicit recipient acknowledgment")
	cmd.Flags().Uint64Var(&ackTimeoutSeconds, "ack-timeout-seconds", 0, "Optional acknowledgment timeout in seconds (requires --require-ack)")
	cmd.Flags().Uint64Var(&notifyUnreadAfterSecs, "notify-if-unread-after-seconds", 0, "Alert sender if message stays unread after N seconds")
	cmd.Flags().Uint64Var(&waitReply, "wait-reply", 0, "Wait up to N seconds for a correlated reply")
	cmd.Flags().StringVar(&from, "from", "", "Caller session ID")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "Preview matched filtered recipients without enqueueing messages")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /messages/send")
	return cmd
}

func formatSendResponse(
	resp broker.SendMessageResponse,
	body string,
	threadID *string,
	fmtCfg display.DisplayFormat,
	target display.RenderTarget,
	now *core.TimestampMs,
) string {
	var sections []string
	if resp.Message != nil {
		msg := *resp.Message
		if resp.Reply != nil && resp.Reply.Body == nil && resp.Rendered != nil {
			return *resp.Rendered
		}
		conf := display.FormatOutboundConfirmationWithState(
			fmtCfg.OutboundPrefix,
			msg.ToSession.String(),
			msg.ThreadID,
			msg.ID.Int64(),
			msg.State,
			fmtCfg,
			target,
		)
		if resp.Deduplicated {
			if msg.State == core.DeliveryStateQueuedForPeer && strings.HasSuffix(conf, " (queued_for_peer)") {
				conf = strings.TrimSuffix(conf, " (queued_for_peer)") + " (queued_for_peer, deduplicated)"
			} else {
				conf += " (deduplicated)"
			}
		}
		sections = append(sections, conf)
		if msg.State != core.DeliveryStateQueuedForPeer && resp.RecipientWarning != nil {
			sections = append(sections, *resp.RecipientWarning)
		}
		if resp.Reply != nil {
			reply := *resp.Reply
			var sentAge *string
			refTS := reply.DeliveredAt
			if refTS == nil {
				refTS = now
			}
			if refTS != nil {
				age := display.FormatRelativeAge(*refTS, reply.CreatedAt)
				sentAge = &age
			}
			replyBody := ""
			if reply.Body != nil {
				replyBody = *reply.Body
			}
			sections = append(sections, display.FormatMessageCard(display.MessageCard{
				Prefix:      fmtCfg.InboundPrefix,
				PeerSession: reply.FromSession.String(),
				ThreadID:    reply.ThreadID,
				ID:          reply.ID.Int64(),
				SentAge:     sentAge,
				Body:        replyBody,
			}, display.CardRenderContext{Fmt: fmtCfg, Target: target}))
		} else if resp.ReplyTimedOut {
			sections = append(sections, "Timed out waiting for a reply.")
		}
	} else if resp.DryRun {
		items := make([]display.MultiRecipientItem, 0, len(resp.MatchedSessions))
		for _, id := range resp.MatchedSessions {
			items = append(items, display.MultiRecipientItem{SessionID: id.String()})
		}
		card := display.BuildMultiMessageCard(display.MultiMessageCard{
			Prefix:     fmtCfg.OutboundPrefix,
			Recipients: items,
			ThreadID:   threadID,
			Body:       body,
			DryRun:     true,
		}, fmtCfg)
		sections = append(sections, display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: target}))
	} else if len(resp.Deliveries) > 0 {
		items := make([]display.MultiRecipientItem, 0, len(resp.Deliveries))
		for _, d := range resp.Deliveries {
			mid := d.Message.ID.Int64()
			items = append(items, display.MultiRecipientItem{SessionID: d.Message.ToSession.String(), MessageID: &mid})
		}
		thr := resp.Deliveries[0].Message.ThreadID
		if thr == nil {
			thr = threadID
		}
		card := display.BuildMultiMessageCard(display.MultiMessageCard{
			Prefix:     fmtCfg.OutboundPrefix,
			Recipients: items,
			ThreadID:   thr,
			Body:       body,
			DryRun:     false,
		}, fmtCfg)
		sections = append(sections, display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: target}))
		for _, d := range resp.Deliveries {
			if d.RecipientWarning != nil {
				sections = append(sections, *d.RecipientWarning)
			}
		}
	} else if resp.Rendered != nil {
		sections = append(sections, *resp.Rendered)
	}
	return strings.Join(sections, "\n")
}
