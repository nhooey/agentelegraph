package cli

import (
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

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

			_, c, err := openBrokerClient(&brokerArgs)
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
