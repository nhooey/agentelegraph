package cli

import (
	"context"
	"fmt"
	"io"
	"strings"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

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

	effective, c, err := openBrokerClient(brokerArgs)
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
			noBody := true
			switch {
			case cmd.Flags().Changed("include-body"):
				noBody = !includeBody
			case cmd.Flags().Changed("no-body"):
				noBody = filter.NoBody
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
				NoBody:         noBody,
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
