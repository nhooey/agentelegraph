package main

import (
	"fmt"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// StoredSessionRow is the minimal session telemetry projection used for benchmark reporting.
type StoredSessionRow struct {
	SessionID      string
	Vendor         string
	RegisteredAtMs int64
	LastSeenAtMs   int64
}

// StoredMessageRow is the minimal message telemetry projection used for benchmark reporting.
type StoredMessageRow struct {
	ID            int64
	FromSession   string
	ToSession     string
	Body          string
	DeliveryState string
	CreatedAtMs   int64
	DeliveredAtMs *int64
}

// AgentBenchmark holds per-agent registration and wall-time metrics.
type AgentBenchmark struct {
	Agent          string    `json:"agent"`
	SessionID      string    `json:"session_id"`
	Vendor         string    `json:"vendor"`
	Role           AgentRole `json:"role"`
	SpawnEpochMs   int64     `json:"spawn_epoch_ms"`
	RegisteredAtMs int64     `json:"registered_at_ms"`
	RegistrationMs int64     `json:"registration_ms"`
	ExitEpochMs    int64     `json:"exit_epoch_ms"`
	WallMs         uint64    `json:"wall_ms"`
	ExitCode       *int      `json:"exit_code"`
	Success        bool      `json:"success"`
}

// HopBenchmark holds per-hop broker delivery and agent turn latency metrics.
type HopBenchmark struct {
	HopIndex         int    `json:"hop_index"`
	FromSession      string `json:"from_session"`
	ToSession        string `json:"to_session"`
	MessageID        int64  `json:"message_id"`
	CreatedAtMs      int64  `json:"created_at_ms"`
	DeliveredAtMs    int64  `json:"delivered_at_ms"`
	BrokerDeliveryMs int64  `json:"broker_delivery_ms"`
	HopTurnMs        *int64 `json:"hop_turn_ms"`
}

// ContinueResumeBenchmark holds `--continue` resume timing metrics for one agent.
type ContinueResumeBenchmark struct {
	Agent              string  `json:"agent"`
	SessionID          string  `json:"session_id"`
	Supported          bool    `json:"supported"`
	SkippedReason      *string `json:"skipped_reason,omitempty"`
	RelaunchRegisterMs *int64  `json:"relaunch_register_ms,omitempty"`
	WallMs             *uint64 `json:"wall_ms,omitempty"`
	SessionIDPreserved *bool   `json:"session_id_preserved,omitempty"`
	ExitCode           *int    `json:"exit_code,omitempty"`
	Success            bool    `json:"success"`
}

// BenchmarkReport is the complete JSON-serializable benchmark report for `agentelegraph-live-test`.
type BenchmarkReport struct {
	Nonce                   string                    `json:"nonce"`
	BrokerStartupMs         uint64                    `json:"broker_startup_ms"`
	PeerRegistrationPhaseMs uint64                    `json:"peer_registration_phase_ms"`
	RingRoundTripMs         *int64                    `json:"ring_round_trip_ms"`
	TotalWallMs             uint64                    `json:"total_wall_ms"`
	Agents                  []AgentBenchmark          `json:"agents"`
	Hops                    []HopBenchmark            `json:"hops"`
	ContinueResume          []ContinueResumeBenchmark `json:"continue_resume,omitempty"`
}

// BenchmarkInputs bundles pure inputs for BuildBenchmarkReport.
type BenchmarkInputs struct {
	Nonce                   string
	AgentsOrder             []harness.Harness
	BrokerStartupMs         uint64
	PeerRegistrationPhaseMs uint64
	TotalWallMs             uint64
	RunOutputs              []AgentRunOutput
	Sessions                []StoredSessionRow
	Messages                []StoredMessageRow
	ContinueResume          []ContinueResumeBenchmark
}

func saturatingSubI64(a, b int64) int64 {
	if a <= b {
		return 0
	}
	return a - b
}

// BuildBenchmarkReport validates ring delivery completeness and computes per-agent and per-hop latencies.
func BuildBenchmarkReport(in BenchmarkInputs) (BenchmarkReport, error) {
	sessionByID := make(map[string]StoredSessionRow, len(in.Sessions))
	for _, s := range in.Sessions {
		sessionByID[s.SessionID] = s
	}
	outputByHarness := make(map[harness.Harness]AgentRunOutput, len(in.RunOutputs))
	for _, o := range in.RunOutputs {
		outputByHarness[o.Harness] = o
	}

	agents := make([]AgentBenchmark, 0, len(in.AgentsOrder))
	for _, h := range in.AgentsOrder {
		adapter, _ := harness.Lookup(h)
		sid := testSessionID(h)
		sess, ok := sessionByID[sid]
		if !ok {
			return BenchmarkReport{}, fmt.Errorf("missing registered session %q", sid)
		}
		out, ok := outputByHarness[h]
		if !ok {
			return BenchmarkReport{}, fmt.Errorf("missing run timing for agent %q", adapter.BinaryName)
		}
		agents = append(agents, AgentBenchmark{
			Agent:          adapter.BinaryName,
			SessionID:      sess.SessionID,
			Vendor:         sess.Vendor,
			Role:           out.Role,
			SpawnEpochMs:   out.SpawnEpochMs,
			RegisteredAtMs: sess.RegisteredAtMs,
			RegistrationMs: saturatingSubI64(sess.RegisteredAtMs, out.SpawnEpochMs),
			ExitEpochMs:    out.ExitEpochMs,
			WallMs:         out.WallMs,
			ExitCode:       out.ExitCode,
			Success:        out.Success,
		})
	}

	hops := make([]HopBenchmark, 0, len(in.AgentsOrder))
	var prevDeliveredAt *int64
	for i := range in.AgentsOrder {
		from := testSessionID(in.AgentsOrder[i])
		to := testSessionID(in.AgentsOrder[(i+1)%len(in.AgentsOrder)])
		var matched *StoredMessageRow
		for idx := range in.Messages {
			m := &in.Messages[idx]
			if m.FromSession == from &&
				m.ToSession == to &&
				strings.Contains(m.Body, in.Nonce) &&
				m.DeliveryState == "delivered" &&
				m.DeliveredAtMs != nil {
				matched = m
				break
			}
		}
		if matched == nil {
			return BenchmarkReport{}, fmt.Errorf(
				"missing delivered hop %q -> %q containing nonce %q; recorded messages: %+v",
				from, to, in.Nonce, in.Messages,
			)
		}
		deliveredAt := *matched.DeliveredAtMs
		brokerDelivery := saturatingSubI64(deliveredAt, matched.CreatedAtMs)
		var hopTurn *int64
		if prevDeliveredAt != nil {
			v := saturatingSubI64(matched.CreatedAtMs, *prevDeliveredAt)
			hopTurn = &v
		}
		hops = append(hops, HopBenchmark{
			HopIndex:         i + 1,
			FromSession:      from,
			ToSession:        to,
			MessageID:        matched.ID,
			CreatedAtMs:      matched.CreatedAtMs,
			DeliveredAtMs:    deliveredAt,
			BrokerDeliveryMs: brokerDelivery,
			HopTurnMs:        hopTurn,
		})
		prevDeliveredAt = &deliveredAt
	}

	var ringRoundTrip *int64
	if len(hops) > 0 {
		v := saturatingSubI64(hops[len(hops)-1].DeliveredAtMs, hops[0].CreatedAtMs)
		ringRoundTrip = &v
	}

	cont := make([]ContinueResumeBenchmark, len(in.ContinueResume))
	copy(cont, in.ContinueResume)

	return BenchmarkReport{
		Nonce:                   in.Nonce,
		BrokerStartupMs:         in.BrokerStartupMs,
		PeerRegistrationPhaseMs: in.PeerRegistrationPhaseMs,
		RingRoundTripMs:         ringRoundTrip,
		TotalWallMs:             in.TotalWallMs,
		Agents:                  agents,
		Hops:                    hops,
		ContinueResume:          cont,
	}, nil
}

var agentTableColumns = []display.TableColumn{
	{Label: "Agent", Align: display.ColumnAlignLeft},
	{Label: "Role", Align: display.ColumnAlignLeft},
	{Label: "Session", Align: display.ColumnAlignLeft},
	{Label: "Register", Align: display.ColumnAlignRight},
	{Label: "Wall Time", Align: display.ColumnAlignRight},
	{Label: "Exit", Align: display.ColumnAlignRight},
}

var hopTableColumns = []display.TableColumn{
	{Label: "Hop", Align: display.ColumnAlignRight},
	{Label: "Route", Align: display.ColumnAlignLeft},
	{Label: "Broker Delivery", Align: display.ColumnAlignRight},
	{Label: "Agent Turn", Align: display.ColumnAlignRight},
}

var continueTableColumns = []display.TableColumn{
	{Label: "Agent", Align: display.ColumnAlignLeft},
	{Label: "Session", Align: display.ColumnAlignLeft},
	{Label: "Status", Align: display.ColumnAlignLeft},
	{Label: "Re-Register", Align: display.ColumnAlignRight},
	{Label: "Wall Time", Align: display.ColumnAlignRight},
	{Label: "Preserved", Align: display.ColumnAlignLeft},
	{Label: "Detail", Align: display.ColumnAlignLeft},
}

func formatMsI64(ms int64) string  { return fmt.Sprintf("%d ms", ms) }
func formatMsU64(ms uint64) string { return fmt.Sprintf("%d ms", ms) }
func formatOptI64(ms *int64) string {
	if ms == nil {
		return "-"
	}
	return formatMsI64(*ms)
}
func formatOptU64(ms *uint64) string {
	if ms == nil {
		return "-"
	}
	return formatMsU64(*ms)
}

// FormatBenchmarkTables renders the plain UTF8_FULL box-drawn benchmark summary tables.
func FormatBenchmarkTables(report BenchmarkReport) string {
	agentRows := make([][]string, len(report.Agents))
	for i, a := range report.Agents {
		exitStr := "-"
		if a.ExitCode != nil {
			exitStr = strconv.Itoa(*a.ExitCode)
		}
		agentRows[i] = []string{
			a.Agent,
			string(a.Role),
			a.SessionID,
			formatMsI64(a.RegistrationMs),
			formatMsU64(a.WallMs),
			exitStr,
		}
	}
	agentsTable := display.RenderPlainUTF8Table(agentTableColumns, agentRows)

	hopRows := make([][]string, len(report.Hops))
	for i, h := range report.Hops {
		hopRows[i] = []string{
			strconv.Itoa(h.HopIndex),
			fmt.Sprintf("%s -> %s", h.FromSession, h.ToSession),
			formatMsI64(h.BrokerDeliveryMs),
			formatOptI64(h.HopTurnMs),
		}
	}
	hopsTable := display.RenderPlainUTF8Table(hopTableColumns, hopRows)

	continueSection := ""
	if len(report.ContinueResume) > 0 {
		contRows := make([][]string, len(report.ContinueResume))
		for i, row := range report.ContinueResume {
			status := "ok"
			detail := "-"
			if row.SkippedReason != nil {
				status = "skipped"
				detail = *row.SkippedReason
			} else if !row.Success {
				status = "fail"
			}
			preserved := "-"
			if row.SessionIDPreserved != nil {
				if *row.SessionIDPreserved {
					preserved = "yes"
				} else {
					preserved = "no"
				}
			}
			contRows[i] = []string{
				row.Agent,
				row.SessionID,
				status,
				formatOptI64(row.RelaunchRegisterMs),
				formatOptU64(row.WallMs),
				preserved,
				detail,
			}
		}
		contTable := display.RenderPlainUTF8Table(continueTableColumns, contRows)
		continueSection = "\nContinue / Resume Timings\n" + contTable + "\n"
	}

	return fmt.Sprintf(
		"Benchmark Summary (nonce: %s)\n"+
			"  Broker startup:          %9s\n"+
			"  Peer registration phase: %9s\n"+
			"  Ring round-trip:         %9s\n"+
			"  Total wall time:         %9s\n\n"+
			"Per-Agent Timings\n%s\n\n"+
			"Ring Relay Hops\n%s\n%s",
		report.Nonce,
		formatMsU64(report.BrokerStartupMs),
		formatMsU64(report.PeerRegistrationPhaseMs),
		formatOptI64(report.RingRoundTripMs),
		formatMsU64(report.TotalWallMs),
		agentsTable,
		hopsTable,
		continueSection,
	)
}
