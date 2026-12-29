package cli

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"sort"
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
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
)

func reportClientError(errOut io.Writer, err error) error {
	if client.IsBrokerConnectivityError(err) {
		fmt.Fprintln(errOut, "hint: start the broker with `agentelegraph serve` (or pass --host/--port)")
	}
	return err
}

func emitBrokerResponse[T any](
	out io.Writer,
	errOut io.Writer,
	resp client.BrokerResponse[T],
	command string,
	jsonOutput bool,
	fmtCfg *display.DisplayFormat,
	awareness *query.CallerAwareness,
	errorHint string,
	renderHuman func(T) string,
) error {
	if jsonOutput {
		var payload any
		if resp.IsSuccess() {
			payload = resp.Data
		} else {
			payload = resp.APIError
		}
		encoded, err := json.MarshalIndent(payload, "", "  ")
		if err != nil {
			return fmt.Errorf("%s error: failed to format JSON: %w", command, err)
		}
		_, _ = fmt.Fprintln(out, string(encoded))
		if !resp.IsSuccess() {
			return &ExitError{Code: 1}
		}
		return nil
	}

	if !resp.IsSuccess() {
		msg := "unknown error"
		if resp.APIError != nil {
			msg = resp.APIError.Error
		}
		if errorHint != "" {
			fmt.Fprintln(errOut, errorHint)
		}
		return fmt.Errorf("%s error (HTTP %d): %s", command, resp.StatusCode, msg)
	}

	rendered := renderHuman(*resp.Data)
	if fmtCfg != nil && awareness != nil {
		rendered = display.AppendAwarenessFooter(rendered, awareness, *fmtCfg)
	}
	_, err := fmt.Fprintln(out, rendered)
	return err
}

func emitBrokerEnvelope[T any](
	out io.Writer,
	errOut io.Writer,
	resp client.BrokerResponse[query.CommandEnvelope[T]],
	command string,
	jsonOutput bool,
	fmtCfg display.DisplayFormat,
	errorHint string,
	renderHuman func(T) string,
) error {
	var awareness *query.CallerAwareness
	if resp.IsSuccess() && resp.Data != nil {
		awareness = resp.Data.CallerAwareness
	}
	return emitBrokerResponse(out, errOut, resp, command, jsonOutput, &fmtCfg, awareness, errorHint, func(env query.CommandEnvelope[T]) string {
		return renderHuman(env.Data)
	})
}

// --- status ---

func newStatusCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		messageID  int64
		from       string
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "status",
		Short: "Check whether the local broker is running, or inspect a single message's status",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			msgSet := cmd.Flags().Changed("message")
			if !msgSet && (cmd.Flags().Changed("from") || cmd.Flags().Changed("secret")) {
				return fmt.Errorf("--from and --secret require --message")
			}
			_, c, err := openBrokerClient(&brokerArgs, time.Duration(client.DefaultStatusHealthzTimeoutMs)*time.Millisecond)
			if err != nil {
				return err
			}
			if msgSet {
				creds := client.ResolveCredentialsFromEnv(from, secret)
				resp, err := c.GetMessage(cmd.Context(), creds.SessionID, creds.SessionSecret, messageID)
				if err != nil {
					return reportClientError(cmd.ErrOrStderr(), err)
				}
				return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "status", jsonOut, nil, nil, "", formatMessageStatus)
			}

			reply, err := c.Healthz(cmd.Context())
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			if jsonOut {
				encoded, err := json.MarshalIndent(reply.Body, "", "  ")
				if err != nil {
					return fmt.Errorf("status error: failed to format JSON: %w", err)
				}
				fmt.Fprintln(cmd.OutOrStdout(), string(encoded))
			} else {
				fmt.Fprintf(cmd.OutOrStdout(), "status: %s\n", reply.Body.Status)
				fmt.Fprintf(cmd.OutOrStdout(), "endpoint: %s\n", reply.URL)
				if reply.Body.Version != nil {
					fmt.Fprintf(cmd.OutOrStdout(), "version: %s\n", *reply.Body.Version)
				}
				if reply.Body.ActiveSessions != nil {
					fmt.Fprintf(cmd.OutOrStdout(), "active_sessions: %d\n", *reply.Body.ActiveSessions)
				}
				if reply.Body.PendingMessages != nil {
					fmt.Fprintf(cmd.OutOrStdout(), "pending_messages: %d\n", *reply.Body.PendingMessages)
				}
				if reply.Body.ChannelSubscribers != nil {
					fmt.Fprintf(cmd.OutOrStdout(), "channel_subscribers: %d\n", *reply.Body.ChannelSubscribers)
				}
				if reply.Body.Error != nil {
					fmt.Fprintf(cmd.OutOrStdout(), "error: %s\n", *reply.Body.Error)
				}
			}
			if reply.StatusCode < 200 || reply.StatusCode >= 300 {
				return &ExitError{Code: 1}
			}
			return nil
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().Int64Var(&messageID, "message", 0, "Inspect delivery and acknowledgment status for a single message ID")
	cmd.Flags().StringVar(&from, "from", "", "Caller session ID when inspecting --message")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret when inspecting --message")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /healthz or /messages/{id}")
	return cmd
}

func formatMessageStatus(resp protocol.MessageStatusResponse) string {
	msg := resp.Message
	lines := []string{
		fmt.Sprintf("message_id: %d", msg.ID.Int64()),
		fmt.Sprintf("from: %s", msg.FromSession.String()),
		fmt.Sprintf("to: %s", msg.ToSession.String()),
	}
	if msg.ThreadID != nil {
		lines = append(lines, fmt.Sprintf("thread_id: %s", *msg.ThreadID))
	}
	lines = append(lines, fmt.Sprintf("state: %s", string(msg.Status.State())))
	lines = append(lines, fmt.Sprintf("created_at: %d", msg.CreatedAt.Int64()))
	if at := msg.Status.DeliveredAt(); at != nil {
		lines = append(lines, fmt.Sprintf("delivered_at: %d", at.Int64()))
	}
	if at := msg.Status.RevokedAt(); at != nil {
		lines = append(lines, fmt.Sprintf("revoked_at: %d", at.Int64()))
	}
	lines = append(lines, fmt.Sprintf("ack_state: %s", string(msg.AckState)))
	if msg.AckUpdatedAtMs != nil {
		lines = append(lines, fmt.Sprintf("ack_updated_at_ms: %d", msg.AckUpdatedAtMs.Int64()))
	}
	if msg.AckNote != nil {
		lines = append(lines, fmt.Sprintf("ack_note: %s", *msg.AckNote))
	}
	if msg.RequireAck {
		lines = append(lines, "require_ack: true")
	}
	if msg.AckTimeoutSeconds != nil {
		lines = append(lines, fmt.Sprintf("ack_timeout_seconds: %d", *msg.AckTimeoutSeconds))
	}
	if msg.AckDeadlineAtMs != nil {
		lines = append(lines, fmt.Sprintf("ack_deadline_at_ms: %d", msg.AckDeadlineAtMs.Int64()))
	}
	if msg.DeliveryAttempts > 0 || msg.RequireAck {
		lines = append(lines, fmt.Sprintf("delivery_attempts: %d", msg.DeliveryAttempts))
	}
	if msg.RequireAck || msg.AckExpired {
		lines = append(lines, fmt.Sprintf("ack_expired: %v", msg.AckExpired))
	}
	return strings.Join(lines, "\n")
}

// --- query & unread ---

type queryCLIOptions struct {
	View           query.QueryView
	From           string
	To             string
	Peer           string
	Thread         string
	SinceID        *int64
	Session        string
	ConversationID string
	Vendor         []string
	Workspace      string
	Mode           []string
	State          []string
	Status         []string
	SenderStatus   []string
	AckState       []string
	AckExpired     *bool
	MinAge         string
	MaxAge         string
	CreatedAfter   string
	CreatedBefore  string
	LastSeenWithin string
	ExcludeSelf    bool
	ExcludeSess    []string
	GroupBy        string
	Sort           string
	Limit          *int
	NoBody         bool
	IncludeArchive *bool
	SessionID      string
	SessionSecret  string
	Verbose        bool
	JSON           bool
}

func buildDomainQuery(opts queryCLIOptions) (query.Query, error) {
	statusTargetsSessions := opts.View == query.QueryViewSessions
	var groupByPtr *query.SummaryGroupBy
	if strings.TrimSpace(opts.GroupBy) != "" {
		gb, err := ParseSummaryGroupByArg(opts.GroupBy)
		if err != nil {
			return query.Query{}, err
		}
		groupByPtr = &gb
	}
	if opts.View == query.QueryViewSummary {
		gb := query.SummaryGroupCountsByState
		if groupByPtr != nil {
			gb = *groupByPtr
		}
		statusTargetsSessions = gb == query.SummaryGroupCountsByVendor
	}

	var vendors []core.ClientVendor
	for _, raw := range opts.Vendor {
		v, err := core.ParseClientVendor(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --vendor: %w", err)
		}
		vendors = append(vendors, v)
	}
	var modes []core.RegisterMode
	for _, raw := range opts.Mode {
		m, err := core.ParseRegisterMode(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --mode: %w", err)
		}
		modes = append(modes, m)
	}
	var statuses []core.RecipientStatus
	for _, raw := range opts.Status {
		st, err := core.ParseRecipientStatus(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --status: %w", err)
		}
		statuses = append(statuses, st)
	}
	var senderStatuses []core.RecipientStatus
	for _, raw := range opts.SenderStatus {
		st, err := core.ParseRecipientStatus(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --sender-status: %w", err)
		}
		senderStatuses = append(senderStatuses, st)
	}
	var states []core.DeliveryState
	for _, raw := range opts.State {
		st, err := ParseDeliveryStateArg(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --state: %w", err)
		}
		states = append(states, st)
	}
	var ackStates []core.AckState
	for _, raw := range opts.AckState {
		st, err := core.ParseAckState(raw)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --ack-state: %w", err)
		}
		ackStates = append(ackStates, st)
	}

	var lastSeenPtr *uint64
	if strings.TrimSpace(opts.LastSeenWithin) != "" {
		secs, err := ParseDurationSeconds(opts.LastSeenWithin, "--last-seen-within")
		if err != nil {
			return query.Query{}, err
		}
		lastSeenPtr = &secs
	}
	var minAgePtr, maxAgePtr *uint64
	if strings.TrimSpace(opts.MinAge) != "" {
		secs, err := ParseDurationSeconds(opts.MinAge, "--min-age")
		if err != nil {
			return query.Query{}, err
		}
		minAgePtr = &secs
	}
	if strings.TrimSpace(opts.MaxAge) != "" {
		secs, err := ParseDurationSeconds(opts.MaxAge, "--max-age")
		if err != nil {
			return query.Query{}, err
		}
		maxAgePtr = &secs
	}
	var createdAfterPtr, createdBeforePtr *core.TimestampMs
	if strings.TrimSpace(opts.CreatedAfter) != "" {
		ts, err := ParseTimestampMs(opts.CreatedAfter, "--created-after")
		if err != nil {
			return query.Query{}, err
		}
		createdAfterPtr = &ts
	}
	if strings.TrimSpace(opts.CreatedBefore) != "" {
		ts, err := ParseTimestampMs(opts.CreatedBefore, "--created-before")
		if err != nil {
			return query.Query{}, err
		}
		createdBeforePtr = &ts
	}
	var sortPtr *query.QuerySort
	if strings.TrimSpace(opts.Sort) != "" {
		s, err := ParseQuerySortArg(opts.Sort)
		if err != nil {
			return query.Query{}, err
		}
		sortPtr = &s
	}
	var sinceIDPtr *core.MessageId
	if opts.SinceID != nil {
		id, err := core.NewMessageId(*opts.SinceID)
		if err != nil {
			return query.Query{}, fmt.Errorf("invalid --since-id: %w", err)
		}
		sinceIDPtr = &id
	}

	optStr := func(s string) *string {
		if trimmed := strings.TrimSpace(s); trimmed != "" {
			return &trimmed
		}
		return nil
	}

	var sessSel *query.SessionSelector
	var sessStatuses []core.RecipientStatus
	if statusTargetsSessions {
		sessStatuses = statuses
	}
	var excludeSelfPtr *bool
	if opts.ExcludeSelf {
		t := true
		excludeSelfPtr = &t
	}
	if optStr(opts.Session) != nil || optStr(opts.ConversationID) != nil || len(vendors) > 0 ||
		optStr(opts.Workspace) != nil || len(modes) > 0 || len(sessStatuses) > 0 ||
		excludeSelfPtr != nil || len(opts.ExcludeSess) > 0 || lastSeenPtr != nil {
		sessSel = &query.SessionSelector{
			SessionID:             optStr(opts.Session),
			ConversationID:        optStr(opts.ConversationID),
			Vendor:                vendors,
			Workspace:             optStr(opts.Workspace),
			Mode:                  modes,
			Status:                sessStatuses,
			ExcludeSelf:           excludeSelfPtr,
			ExcludeSessions:       opts.ExcludeSess,
			LastSeenWithinSeconds: lastSeenPtr,
		}
	}

	var msgFilter *query.MessageFilter
	var recipStatuses []core.RecipientStatus
	if !statusTargetsSessions {
		recipStatuses = statuses
	}
	if optStr(opts.From) != nil || optStr(opts.To) != nil || optStr(opts.Peer) != nil ||
		optStr(opts.Thread) != nil || sinceIDPtr != nil || len(states) > 0 ||
		createdAfterPtr != nil || createdBeforePtr != nil || minAgePtr != nil || maxAgePtr != nil ||
		len(senderStatuses) > 0 || len(recipStatuses) > 0 || len(ackStates) > 0 || opts.AckExpired != nil {
		msgFilter = &query.MessageFilter{
			FromSession:     optStr(opts.From),
			ToSession:       optStr(opts.To),
			Peer:            optStr(opts.Peer),
			ThreadID:        optStr(opts.Thread),
			SinceID:         sinceIDPtr,
			State:           states,
			CreatedAfterMs:  createdAfterPtr,
			CreatedBeforeMs: createdBeforePtr,
			MinAgeSeconds:   minAgePtr,
			MaxAgeSeconds:   maxAgePtr,
			SenderStatus:    senderStatuses,
			RecipientStatus: recipStatuses,
			AckState:        ackStates,
			AckExpired:      opts.AckExpired,
		}
	}

	includeBody := !opts.NoBody
	q := query.Query{
		View:           opts.View,
		Sessions:       sessSel,
		Messages:       msgFilter,
		GroupBy:        groupByPtr,
		Sort:           sortPtr,
		Limit:          opts.Limit,
		IncludeBody:    &includeBody,
		IncludeArchive: opts.IncludeArchive,
	}
	if err := q.Validate(); err != nil {
		return query.Query{}, err
	}
	return q, nil
}

func runQueryCLI(ctx context.Context, out, errOut io.Writer, brokerArgs *BrokerEndpointArgs, opts queryCLIOptions) error {
	q, err := buildDomainQuery(opts)
	if err != nil {
		return fmt.Errorf("query error: %w", err)
	}
	explicitAuth := opts.SessionID != "" || opts.SessionSecret != ""
	requiresAuth := q.EffectiveIncludeBody()
	wantsCaller := requiresAuth || explicitAuth || opts.ExcludeSelf
	creds := client.ResolveCredentialsFromEnv(opts.SessionID, opts.SessionSecret)
	if opts.ExcludeSelf && (creds.SessionID == "" || creds.SessionSecret == "") {
		return fmt.Errorf("query error: --exclude-self requires caller session credentials (pass --session-id and --session-secret, or run inside an active agentelegraph session)")
	}

	effective, c, err := openBrokerClient(brokerArgs, client.DefaultClientTimeout)
	if err != nil {
		return err
	}

	var resp client.BrokerResponse[query.CommandEnvelope[query.QueryResponse]]
	if explicitAuth || requiresAuth || opts.ExcludeSelf {
		resp, err = c.QueryWithAuth(ctx, q, creds.SessionID, creds.SessionSecret)
	} else if creds.SessionID != "" && creds.SessionSecret != "" {
		resp, err = c.QueryWithAuth(ctx, q, creds.SessionID, creds.SessionSecret)
		if err == nil && !wantsCaller && (resp.StatusCode == 401 || resp.StatusCode == 403) {
			resp, err = c.Query(ctx, q)
		}
	} else {
		resp, err = c.Query(ctx, q)
	}
	if err != nil {
		return reportClientError(errOut, err)
	}

	hint := ""
	if requiresAuth && (resp.StatusCode == 401 || resp.StatusCode == 403) {
		hint = "hint: pass --no-body for metadata-only queries, or pass --session-id and --session-secret"
	}
	fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
	return emitBrokerEnvelope(out, errOut, resp, "query", opts.JSON, fmtCfg, hint, func(data query.QueryResponse) string {
		return RenderQueryTable(BuildQueryTable(data, opts.Verbose), DetectTableColor())
	})
}

func newQueryCmd() *cobra.Command {
	var (
		brokerArgs     BrokerEndpointArgs
		filter         MessageFilterArgs
		auth           QueryAuthArgs
		from           string
		session        string
		conversationID string
		vendor         []string
		workspace      string
		mode           []string
		state          []string
		lastSeenWithin string
		excludeSelf    bool
		excludeSess    []string
		groupBy        string
		verbose        bool
	)
	cmd := &cobra.Command{
		Use:   "query [sessions|messages|threads|summary]",
		Short: "Query sessions, messages, threads, or summary aggregations over POST /query",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			view := query.QueryViewSessions
			if len(args) == 1 {
				parsed, ok := query.ParseQueryView(args[0])
				if !ok {
					return fmt.Errorf("invalid query view %q (expected sessions, messages, threads, or summary)", args[0])
				}
				view = parsed
			}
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
			includeArchivePtr, err := filter.EffectiveIncludeArchive(cmd.Flags())
			if err != nil {
				return err
			}
			return runQueryCLI(cmd.Context(), cmd.OutOrStdout(), cmd.ErrOrStderr(), &brokerArgs, queryCLIOptions{
				View:           view,
				From:           from,
				To:             filter.To,
				Thread:         filter.Thread,
				Session:        session,
				ConversationID: conversationID,
				Vendor:         vendor,
				Workspace:      workspace,
				Mode:           mode,
				State:          state,
				Status:         filter.Status,
				SenderStatus:   filter.SenderStatus,
				AckState:       filter.AckState,
				AckExpired:     ackExpPtr,
				MinAge:         filter.MinAge,
				MaxAge:         filter.MaxAge,
				CreatedAfter:   filter.CreatedAfter,
				CreatedBefore:  filter.CreatedBefore,
				LastSeenWithin: lastSeenWithin,
				ExcludeSelf:    excludeSelf,
				ExcludeSess:    excludeSess,
				GroupBy:        groupBy,
				Sort:           filter.Sort,
				Limit:          limitPtr,
				NoBody:         filter.NoBody,
				IncludeArchive: includeArchivePtr,
				SessionID:      auth.SessionID,
				SessionSecret:  auth.SessionSecret,
				Verbose:        verbose,
				JSON:           auth.JSON,
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	filter.AddFlags(cmd.Flags())
	auth.AddFlags(cmd.Flags())
	cmd.MarkFlagsMutuallyExclusive("include-archive", "no-archive")
	cmd.Flags().StringVar(&from, "from", "", "Filter messages/threads by sender session ID or `*`/`?` glob")
	cmd.Flags().StringVar(&session, "session", "", "Filter sessions by session ID or `*`/`?` glob")
	cmd.Flags().StringVar(&conversationID, "conversation-id", "", "Filter sessions by harness conversation ID or `*`/`?` glob")
	cmd.Flags().StringSliceVar(&vendor, "vendor", nil, "Filter sessions by vendor")
	cmd.Flags().StringVar(&workspace, "workspace", "", "Filter sessions by workspace path or `*`/`?` glob")
	cmd.Flags().StringSliceVar(&mode, "mode", nil, "Filter sessions by registration mode (listen, on-demand, send-only)")
	cmd.Flags().StringSliceVar(&state, "state", nil, "Filter messages/threads by delivery state")
	cmd.Flags().StringVar(&lastSeenWithin, "last-seen-within", "", "Filter sessions seen within duration (e.g. 60s, 5m)")
	cmd.Flags().BoolVar(&excludeSelf, "exclude-self", false, "Exclude the caller's own session from session views")
	cmd.Flags().StringSliceVar(&excludeSess, "exclude-session", nil, "Explicit session ID to exclude from session views")
	cmd.Flags().StringVar(&groupBy, "group-by", "", "Summary grouping dimension (valid only for summary view)")
	cmd.Flags().BoolVarP(&verbose, "verbose", "v", false, "Include extended session columns in table output")
	return cmd
}

func newUnreadCmd() *cobra.Command {
	var (
		brokerArgs  BrokerEndpointArgs
		filter      MessageFilterArgs
		auth        QueryAuthArgs
		from        string
		includeBody bool
	)
	cmd := &cobra.Command{
		Use:   "unread",
		Short: "List pending (unread) messages (`query messages --state pending`)",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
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
			includeArchivePtr, err := filter.EffectiveIncludeArchive(cmd.Flags())
			if err != nil {
				return err
			}
			return runQueryCLI(cmd.Context(), cmd.OutOrStdout(), cmd.ErrOrStderr(), &brokerArgs, queryCLIOptions{
				View:           query.QueryViewMessages,
				From:           from,
				To:             filter.To,
				Thread:         filter.Thread,
				State:          []string{"pending"},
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
				NoBody:         !includeBody,
				IncludeArchive: includeArchivePtr,
				SessionID:      auth.SessionID,
				SessionSecret:  auth.SessionSecret,
				JSON:           auth.JSON,
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	filter.AddFlags(cmd.Flags())
	auth.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&from, "from", "", "Filter pending messages by sender session ID or `*`/`?` glob")
	cmd.Flags().BoolVar(&includeBody, "include-body", false, "Include message bodies (requires caller session credentials)")
	cmd.MarkFlagsMutuallyExclusive("include-body", "no-body")
	cmd.MarkFlagsMutuallyExclusive("include-archive", "no-archive")
	return cmd
}

// --- activity ---

func newActivityCmd() *cobra.Command {
	var (
		brokerArgs    BrokerEndpointArgs
		windowSeconds uint64
		waitingOnly   bool
		limit         int
		jsonOut       bool
	)
	cmd := &cobra.Command{
		Use:   "activity",
		Short: "Inspect active peer conversations and requests waiting for acknowledgment or reply",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			aq := query.DefaultActivityQuery()
			if cmd.Flags().Changed("window-seconds") {
				aq.WindowSeconds = windowSeconds
			}
			aq.WaitingOnly = waitingOnly
			if cmd.Flags().Changed("limit") {
				if limit <= 0 {
					return fmt.Errorf("activity error: invalid --limit: must be at least 1")
				}
				aq.Limit = min(limit, query.MaxActivityLimit)
			}

			_, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
			if err != nil {
				return err
			}

			includeBodyFalse := false
			maxLimit := query.MaxQueryLimit
			lastSeenDesc := query.QuerySortLastSeenDesc
			ageDesc := query.QuerySortAgeDesc
			recentQ := query.Query{
				View:        query.QueryViewMessages,
				Sort:        &lastSeenDesc,
				Limit:       &maxLimit,
				IncludeBody: &includeBodyFalse,
			}
			waitingQ := query.Query{
				View: query.QueryViewMessages,
				Messages: &query.MessageFilter{
					State:    []core.DeliveryState{core.DeliveryStatePending, core.DeliveryStateDelivered},
					AckState: []core.AckState{core.AckStateUnacked, core.AckStateAccepted, core.AckStateStarted},
				},
				Sort:        &ageDesc,
				Limit:       &maxLimit,
				IncludeBody: &includeBodyFalse,
			}

			recentResp, err := c.Query(cmd.Context(), recentQ)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			waitingResp, err := c.Query(cmd.Context(), waitingQ)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}

			if !recentResp.IsSuccess() {
				return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), recentResp, "activity", jsonOut, nil, nil, "", func(query.CommandEnvelope[query.QueryResponse]) string { return "" })
			}
			if !waitingResp.IsSuccess() {
				return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), waitingResp, "activity", jsonOut, nil, nil, "", func(query.CommandEnvelope[query.QueryResponse]) string { return "" })
			}

			byID := map[core.MessageId]query.MessageQueryRow{}
			for _, r := range recentResp.Data.Data.Messages {
				byID[r.ID] = r
			}
			for _, r := range waitingResp.Data.Data.Messages {
				if _, exists := byID[r.ID]; !exists {
					byID[r.ID] = r
				}
			}
			merged := make([]query.MessageQueryRow, 0, len(byID))
			for _, r := range byID {
				merged = append(merged, r)
			}

			fallbackNow, _ := core.NewTimestampMs(max(time.Now().UnixMilli(), 0))
			snap := projectActivitySnapshot(merged, aq, fallbackNow)
			snapResp := client.BrokerResponse[query.ActivitySnapshot]{
				URL:        recentResp.URL,
				StatusCode: recentResp.StatusCode,
				Data:       &snap,
			}
			return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), snapResp, "activity", jsonOut, nil, nil, "", func(s query.ActivitySnapshot) string {
				return formatActivitySnapshot(s, DetectTableColor())
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().Uint64Var(&windowSeconds, "window-seconds", query.DefaultActivityWindowSeconds, "Lookback window in seconds for active conversations")
	cmd.Flags().BoolVar(&waitingOnly, "waiting-only", false, "Show only waiting requests and omit the active conversations table")
	cmd.Flags().IntVar(&limit, "limit", query.DefaultActivityLimit, "Maximum number of rows returned per section (1..=200)")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output pretty-formatted ActivitySnapshot JSON")
	return cmd
}

func rowActivityAt(r query.MessageQueryRow) core.TimestampMs {
	latest := r.CreatedAt
	if r.DeliveredAt != nil && r.DeliveredAt.Int64() > latest.Int64() {
		latest = *r.DeliveredAt
	}
	if r.RevokedAt != nil && r.RevokedAt.Int64() > latest.Int64() {
		latest = *r.RevokedAt
	}
	if r.AckUpdatedAtMs != nil && r.AckUpdatedAtMs.Int64() > latest.Int64() {
		latest = *r.AckUpdatedAtMs
	}
	return latest
}

func projectActivitySnapshot(rows []query.MessageQueryRow, aq query.ActivityQuery, fallbackNow core.TimestampMs) query.ActivitySnapshot {
	now := fallbackNow
	for _, r := range rows {
		candMs := r.CreatedAt.Int64() + int64(r.AgeSeconds)*1000
		if ts, err := core.NewTimestampMs(candMs); err == nil && ts.Int64() > now.Int64() {
			now = ts
		}
		if act := rowActivityAt(r); act.Int64() > now.Int64() {
			now = act
		}
	}
	limit := aq.EffectiveLimit()
	snap := query.ActivitySnapshot{
		GeneratedAt:     now,
		WindowSeconds:   aq.WindowSeconds,
		WaitingOnly:     aq.WaitingOnly,
		Conversations:   []query.ConversationActivityRow{},
		WaitingRequests: []query.WaitingRequestRow{},
	}
	if limit == 0 {
		return snap
	}

	if !aq.WaitingOnly {
		cutoff := aq.Cutoff(now)
		type convKey struct {
			from   core.SessionId
			to     core.SessionId
			thread string
			hasThr bool
		}
		type acc struct {
			count      int
			latestAt   core.TimestampMs
			latestID   core.MessageId
			latestStat core.DeliveryState
			threadPtr  *string
		}
		groups := map[convKey]*acc{}
		for _, r := range rows {
			act := rowActivityAt(r)
			if act.Int64() < cutoff.Int64() {
				continue
			}
			k := convKey{from: r.FromSession, to: r.ToSession}
			if r.ThreadID != nil {
				k.thread = *r.ThreadID
				k.hasThr = true
			}
			g, ok := groups[k]
			if !ok {
				groups[k] = &acc{count: 1, latestAt: act, latestID: r.ID, latestStat: r.State, threadPtr: r.ThreadID}
			} else {
				g.count++
				if act.Int64() > g.latestAt.Int64() || (act.Int64() == g.latestAt.Int64() && r.ID.Int64() > g.latestID.Int64()) {
					g.latestAt = act
					g.latestID = r.ID
					g.latestStat = r.State
				}
			}
		}
		for k, g := range groups {
			idle := uint64(max(now.Int64()-g.latestAt.Int64(), 0))
			snap.Conversations = append(snap.Conversations, query.ConversationActivityRow{
				FromSession:    k.from,
				ToSession:      k.to,
				ThreadID:       g.threadPtr,
				MessageCount:   g.count,
				LatestStatus:   g.latestStat,
				LastActivityAt: g.latestAt,
				IdleMs:         idle,
			})
		}
		sort.Slice(snap.Conversations, func(i, j int) bool {
			if snap.Conversations[i].LastActivityAt.Int64() != snap.Conversations[j].LastActivityAt.Int64() {
				return snap.Conversations[i].LastActivityAt.Int64() > snap.Conversations[j].LastActivityAt.Int64()
			}
			return snap.Conversations[i].FromSession.String() < snap.Conversations[j].FromSession.String()
		})
		if len(snap.Conversations) > limit {
			snap.Conversations = snap.Conversations[:limit]
		}
	}

	for _, r := range rows {
		waiting := false
		switch r.State {
		case core.DeliveryStateQueuedForPeer, core.DeliveryStatePending:
			waiting = true
		case core.DeliveryStateDelivered:
			if !r.AckState.IsTerminal() {
				if r.RequireAck {
					waiting = true
				} else if r.ThreadID != nil {
					replied := false
					for _, cand := range rows {
						if cand.ID.Int64() > r.ID.Int64() && cand.FromSession == r.ToSession && cand.ToSession == r.FromSession &&
							cand.ThreadID != nil && *cand.ThreadID == *r.ThreadID &&
							cand.State != core.DeliveryStateRevoked && cand.CreatedAt.Int64() >= r.CreatedAt.Int64() {
							replied = true
							break
						}
					}
					waiting = !replied
				}
			}
		}
		if !waiting {
			continue
		}
		recip := core.RecipientStatusStale
		if r.RecipientStatus != nil {
			recip = *r.RecipientStatus
		}
		snap.WaitingRequests = append(snap.WaitingRequests, query.WaitingRequestRow{
			MessageID:        r.ID,
			FromSession:      r.FromSession,
			ToSession:        r.ToSession,
			ThreadID:         r.ThreadID,
			DeliveryState:    r.State,
			AckState:         r.AckState,
			AckExpired:       r.AckExpired,
			DeliveryAttempts: r.DeliveryAttempts,
			WaitingMs:        uint64(max(now.Int64()-r.CreatedAt.Int64(), 0)),
			RecipientStatus:  recip,
		})
	}
	sort.Slice(snap.WaitingRequests, func(i, j int) bool {
		if snap.WaitingRequests[i].WaitingMs != snap.WaitingRequests[j].WaitingMs {
			return snap.WaitingRequests[i].WaitingMs > snap.WaitingRequests[j].WaitingMs
		}
		return snap.WaitingRequests[i].MessageID.Int64() < snap.WaitingRequests[j].MessageID.Int64()
	})
	if len(snap.WaitingRequests) > limit {
		snap.WaitingRequests = snap.WaitingRequests[:limit]
	}
	return snap
}

func formatActivitySnapshot(s query.ActivitySnapshot, color bool) string {
	var sections []string
	if !s.WaitingOnly {
		cols := []display.TableColumn{
			{Label: "FROM", Align: display.ColumnAlignLeft},
			{Label: "TO", Align: display.ColumnAlignLeft},
			{Label: "THREAD", Align: display.ColumnAlignLeft},
			{Label: "MSGS", Align: display.ColumnAlignRight},
			{Label: "LATEST", Align: display.ColumnAlignLeft},
			{Label: "IDLE", Align: display.ColumnAlignRight},
		}
		var rows [][]StyledCell
		for _, c := range s.Conversations {
			thr := "-"
			if c.ThreadID != nil && strings.TrimSpace(*c.ThreadID) != "" {
				thr = strings.TrimSpace(*c.ThreadID)
			}
			rows = append(rows, []StyledCell{
				{Text: c.FromSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
				{Text: c.ToSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
				{Text: thr, Align: display.ColumnAlignLeft},
				{Text: strconv.Itoa(c.MessageCount), Align: display.ColumnAlignRight},
				{Text: string(c.LatestStatus), Align: display.ColumnAlignLeft, Tone: deliveryStateTone(c.LatestStatus)},
				{Text: display.FormatDurationSeconds(c.IdleMs / 1000), Align: display.ColumnAlignRight},
			})
		}
		sections = append(sections, "Active conversations\n"+RenderQueryTable(QueryTableIR{
			EmptyMessage: "No active conversations.",
			Columns:      cols,
			Rows:         rows,
		}, color))
	}

	wCols := []display.TableColumn{
		{Label: "ID", Align: display.ColumnAlignRight},
		{Label: "FROM", Align: display.ColumnAlignLeft},
		{Label: "TO", Align: display.ColumnAlignLeft},
		{Label: "THREAD", Align: display.ColumnAlignLeft},
		{Label: "STATE", Align: display.ColumnAlignLeft},
		{Label: "ACK", Align: display.ColumnAlignLeft},
		{Label: "WAITING", Align: display.ColumnAlignRight},
		{Label: "RECIPIENT", Align: display.ColumnAlignLeft},
	}
	var wRows [][]StyledCell
	for _, w := range s.WaitingRequests {
		thr := "-"
		if w.ThreadID != nil && strings.TrimSpace(*w.ThreadID) != "" {
			thr = strings.TrimSpace(*w.ThreadID)
		}
		ackLabel := string(w.AckState)
		ackTone := ToneDefault
		if w.AckExpired {
			ackLabel += " (EXPIRED)"
			ackTone = ToneDanger
		}
		wRows = append(wRows, []StyledCell{
			{Text: strconv.FormatInt(w.MessageID.Int64(), 10), Align: display.ColumnAlignRight},
			{Text: w.FromSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: w.ToSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: thr, Align: display.ColumnAlignLeft},
			{Text: string(w.DeliveryState), Align: display.ColumnAlignLeft, Tone: deliveryStateTone(w.DeliveryState)},
			{Text: ackLabel, Align: display.ColumnAlignLeft, Tone: ackTone},
			{Text: display.FormatDurationSeconds(w.WaitingMs / 1000), Align: display.ColumnAlignRight},
			{Text: string(w.RecipientStatus), Align: display.ColumnAlignLeft, Tone: recipientStatusTone(w.RecipientStatus)},
		})
	}
	sections = append(sections, "Waiting requests\n"+RenderQueryTable(QueryTableIR{
		EmptyMessage: "No waiting requests.",
		Columns:      wCols,
		Rows:         wRows,
	}, color))
	return strings.Join(sections, "\n\n")
}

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

			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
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
			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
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
			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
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
			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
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

			isLegacyCallerFrom := sessionID == "" && secret != "" && !filter.NoBody &&
				from != "" && !strings.ContainsAny(from, "*?")
			usesUniformQuery := filter.To != "" ||
				(from != "" && !isLegacyCallerFrom && peer == "" && !cmd.Flags().Changed("since-id")) ||
				len(state) > 0 || len(filter.Status) > 0 || len(filter.SenderStatus) > 0 ||
				len(filter.AckState) > 0 || cmd.Flags().Changed("ack-expired") ||
				filter.MinAge != "" || filter.MaxAge != "" || filter.CreatedAfter != "" ||
				filter.CreatedBefore != "" || filter.Sort != "" || filter.NoBody

			includeArchivePtr, err := filter.EffectiveIncludeArchive(cmd.Flags())
			if err != nil {
				return err
			}

			if usesUniformQuery {
				fromFilter := from
				callerSID := sessionID
				if isLegacyCallerFrom {
					fromFilter = ""
					callerSID = from
				}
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
					From:           fromFilter,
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
					SessionID:      callerSID,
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
			if !isLegacyCallerFrom && strings.TrimSpace(from) != "" {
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

			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
			if err != nil {
				return err
			}
			callerID := sessionID
			if isLegacyCallerFrom {
				callerID = from
			}
			creds := client.ResolveCredentialsFromEnv(callerID, secret)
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
	cmd.Flags().StringVar(&from, "from", "", "Sender filter glob in query mode, or caller session ID in legacy history mode")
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

// --- cancel-waiter ---

func newCancelWaiterCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		all        bool
		secret     string
		adminToken string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "cancel-waiter [session_id]",
		Short: "Cancel parked wait_for_message listeners on the local broker",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			if all && len(args) > 0 {
				return fmt.Errorf("cannot combine <session_id> with --all")
			}
			if !all && len(args) == 0 {
				return fmt.Errorf("cancel-waiter error: pass <session_id> or --all")
			}
			if all && cmd.Flags().Changed("secret") {
				return fmt.Errorf("--secret cannot be combined with --all")
			}
			if !all && cmd.Flags().Changed("admin-token") {
				return fmt.Errorf("--admin-token requires --all")
			}

			effective, c, err := openBrokerClient(&brokerArgs, client.DefaultClientTimeout)
			if err != nil {
				return err
			}

			var target protocol.CancelTarget
			var sessSecret, admTok string
			if all {
				target = protocol.CancelTarget{Kind: protocol.CancelTargetAll}
				admTok = strings.TrimSpace(adminToken)
				if admTok == "" {
					admTok = client.ReadNonEmptyEnv("AGENTELEGRAPH_ADMIN_TOKEN")
				}
				if admTok == "" {
					home, _ := os.UserHomeDir()
					if resolved, err := server.ResolveAdminToken(effective.Config.Server, home); err == nil && resolved != nil {
						admTok = resolved.Expose()
					}
				}
			} else {
				sid, err := core.ParseSessionId(args[0])
				if err != nil {
					return fmt.Errorf("cancel-waiter error: %w", err)
				}
				target = protocol.CancelTarget{Kind: protocol.CancelTargetSession, SessionID: sid}
				resolved := client.ResolveCredentialsFromEnv(sid.String(), secret)
				sessSecret = resolved.SessionSecret
			}

			resp, err := c.CancelWaitersWithAuth(cmd.Context(), target, sessSecret, admTok)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "cancel-waiter", jsonOut, nil, nil, "", func(payload protocol.CancelWaitersResponse) string {
				return fmt.Sprintf("Cancelled %d parked wait listener(s).", payload.Cancelled)
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().BoolVar(&all, "all", false, "Cancel all parked wait listeners across all sessions (requires admin token)")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret for scoped cancellation")
	cmd.Flags().StringVar(&adminToken, "admin-token", "", "Operator admin token for --all")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /waiters/cancel")
	return cmd
}
