package muxe2e

import (
	"fmt"
	"path/filepath"
	"strings"
)

// PaneTitleFor returns the run-scoped pane title for role.
func PaneTitleFor(prefix, role string) string {
	return prefix + ":" + role
}

// ComputeDesiredSpec purely derives the declarative target spec from cfg and brokerBin.
func ComputeDesiredSpec(cfg *RunConfig, brokerBin string) DesiredSpec {
	prefix := cfg.Prefix()
	runDir := cfg.RunDir

	mux := DesiredMuxSpec{
		SocketName:  prefix,
		SessionName: prefix,
		Target:      "tmux:" + prefix,
	}

	broker := DesiredBrokerSpec{
		Role:         "broker",
		WindowName:   "broker",
		PaneTitle:    PaneTitleFor(prefix, "broker"),
		WorkDir:      filepath.Join(runDir, "work-"+prefix+"-broker"),
		LauncherPath: filepath.Join(runDir, "bin", prefix+"-broker"),
		PIDFile:      filepath.Join(runDir, "pids", "broker.pid"),
	}

	peers := make([]DesiredPeerSpec, len(cfg.Peers))
	for i, p := range cfg.Peers {
		peers[i] = DesiredPeerSpec{
			Role:         p.Role,
			Harness:      p.Harness,
			Vendor:       p.Vendor,
			SessionID:    prefix + "-" + p.Role,
			WindowName:   p.Role,
			PaneTitle:    PaneTitleFor(prefix, p.Role),
			WorkDir:      filepath.Join(runDir, "work-"+prefix+"-"+p.Role),
			LauncherPath: filepath.Join(runDir, "bin", prefix+"-"+p.Role),
			PIDFile:      filepath.Join(runDir, "pids", p.Role+".pid"),
			ConfigMarker: filepath.Join(runDir, "config", "ready-"+p.Role+".json"),
		}
	}

	checkpoints := cfg.Checkpoints
	if checkpoints == nil {
		checkpoints = []CheckpointSpec{}
	}

	return DesiredSpec{
		RunID:          cfg.RunID,
		Prefix:         prefix,
		Backend:        cfg.Backend,
		Scenario:       cfg.Scenario,
		Transport:      cfg.Transport,
		Workflows:      cfg.Workflows.Kinds(),
		RunDir:         runDir,
		BboltPath:      filepath.Join(runDir, "broker.bbolt"),
		Host:           "127.0.0.1",
		TimeoutSeconds: cfg.TimeoutSeconds,
		Checkpoints:    checkpoints,
		BrokerBin:      brokerBin,
		Mux:            mux,
		Broker:         broker,
		Peers:          peers,
	}
}

type opSpec struct {
	id            string
	target        string
	dependsOn     []string
	precondition  string
	postcondition string
	satisfied     bool
	createSummary string
	repairNeeded  bool
}

func makeOp(spec opSpec) PlanOperation {
	status := OpStatusPending
	kind := OpKindCreate
	summary := spec.createSummary
	if spec.satisfied {
		status = OpStatusSatisfied
		kind = OpKindNoop
		summary = "Already converged"
	} else if spec.repairNeeded {
		kind = OpKindRepair
	}
	deps := spec.dependsOn
	if deps == nil {
		deps = []string{}
	}
	return PlanOperation{
		ID:            spec.id,
		Target:        spec.target,
		DependsOn:     deps,
		Precondition:  spec.precondition,
		Postcondition: spec.postcondition,
		Status:        status,
		Kind:          kind,
		Summary:       summary,
	}
}

// BuildPlan computes the declarative reconciliation DAG from desired and observed state.
// For 2 peers this produces 8 operations: ensure-workspace, ensure-mux-session,
// ensure-pane-broker, ensure-broker-ready, plus ensure-config-<role> and ensure-pane-<role> per peer.
func BuildPlan(desired DesiredSpec, obs ObservedState) ReconcilePlan {
	wsOK := obs.Workspace.RunDirExists && obs.Workspace.BrokerLauncherExists && obs.Workspace.BrokerPort != nil
	muxOK := obs.Mux.SessionExists

	var brokerPane *MuxPane
	for i := range obs.Mux.Panes {
		if obs.Mux.Panes[i].Role == "broker" {
			brokerPane = &obs.Mux.Panes[i]
			break
		}
	}
	brokerPaneOK := brokerPane != nil &&
		brokerPane.Title == desired.Broker.PaneTitle &&
		brokerPane.Alive &&
		obs.Broker.PIDAlive
	brokerReadyOK := obs.Broker.HealthzOK && obs.Workspace.DBExists

	brokerHealthTarget := "http://127.0.0.1:<ephemeral>/healthz"
	if obs.Workspace.BrokerPort != nil {
		brokerHealthTarget = fmt.Sprintf("http://127.0.0.1:%d/healthz", *obs.Workspace.BrokerPort)
	}

	operations := []PlanOperation{
		makeOp(opSpec{
			id:            "ensure-workspace",
			target:        desired.RunDir,
			dependsOn:     []string{},
			precondition:  "Parent --state-dir is writable and broker binary resolves",
			postcondition: "Run workspace, subdirs, role symlinks, and broker.port exist",
			satisfied:     wsOK,
			createSummary: fmt.Sprintf("Create run workspace %s and allocate loopback port", desired.RunDir),
		}),
		makeOp(opSpec{
			id:            "ensure-mux-session",
			target:        desired.Mux.Target,
			dependsOn:     []string{"ensure-workspace"},
			precondition:  "Run workspace exists and mux binary is available",
			postcondition: fmt.Sprintf("Run-scoped %s target %s exists", desired.Backend, desired.Mux.Target),
			satisfied:     muxOK,
			createSummary: fmt.Sprintf("Create isolated %s target %s", desired.Backend, desired.Mux.Target),
		}),
		makeOp(opSpec{
			id:            "ensure-pane-broker",
			target:        "pane:broker",
			dependsOn:     []string{"ensure-mux-session"},
			precondition:  fmt.Sprintf("Run-scoped %s target exists", desired.Backend),
			postcondition: fmt.Sprintf("Pane %s is alive and broker PID is running", desired.Broker.PaneTitle),
			satisfied:     brokerPaneOK,
			createSummary: fmt.Sprintf("Start agentelegraph broker in pane %s", desired.Broker.PaneTitle),
			repairNeeded:  brokerPane != nil && !brokerPane.Alive,
		}),
		makeOp(opSpec{
			id:            "ensure-broker-ready",
			target:        brokerHealthTarget,
			dependsOn:     []string{"ensure-pane-broker"},
			precondition:  "Broker process is running in broker pane",
			postcondition: fmt.Sprintf("GET /healthz returns status=ok and broker store exists at %s", desired.BboltPath),
			satisfied:     brokerReadyOK,
			createSummary: "Wait for broker /healthz status=ok and store initialization",
		}),
	}

	for _, p := range desired.Peers {
		var po *PeerObserved
		for i := range obs.Peers {
			if obs.Peers[i].Role == p.Role {
				po = &obs.Peers[i]
				break
			}
		}
		var pane *MuxPane
		for i := range obs.Mux.Panes {
			if obs.Mux.Panes[i].Role == p.Role {
				pane = &obs.Mux.Panes[i]
				break
			}
		}

		cfgOK := po != nil && po.WorkDirExists && po.ConfigReady
		peerOK := pane != nil && pane.Alive && po != nil && po.PIDAlive && po.RegisteredInHTTP

		operations = append(operations,
			makeOp(opSpec{
				id:            "ensure-config-" + p.Role,
				target:        p.WorkDir,
				dependsOn:     []string{"ensure-broker-ready"},
				precondition:  "Broker port is allocated and GET /healthz returns ok",
				postcondition: fmt.Sprintf("Isolated git workdir and broker-scoped config exist for %s", p.Role),
				satisfied:     cfgOK,
				createSummary: fmt.Sprintf("Create isolated git workdir and config for %s", p.Role),
			}),
			makeOp(opSpec{
				id:            "ensure-pane-" + p.Role,
				target:        "pane:" + p.Role,
				dependsOn:     []string{"ensure-mux-session", "ensure-config-" + p.Role},
				precondition:  fmt.Sprintf("Mux session exists and isolated config exists for %s", p.Role),
				postcondition: fmt.Sprintf("Pane %s is alive and session %s is registered", p.PaneTitle, p.SessionID),
				satisfied:     peerOK,
				createSummary: fmt.Sprintf("Ensure mux pane and start interactive peer %s", p.SessionID),
				repairNeeded:  pane != nil && !pane.Alive,
			}),
		)
	}

	satisfiedOps := 0
	for _, op := range operations {
		if op.Status == OpStatusSatisfied {
			satisfiedOps++
		}
	}
	totalOps := len(operations)
	pendingOps := totalOps - satisfiedOps

	return ReconcilePlan{
		RunID:       desired.RunID,
		Backend:     desired.Backend,
		Scenario:    desired.Scenario,
		Transport:   desired.Transport,
		Workflows:   desired.Workflows,
		Checkpoints: desired.Checkpoints,
		Operations:  operations,
		Summary: PlanSummary{
			TotalOps:     totalOps,
			SatisfiedOps: satisfiedOps,
			PendingOps:   pendingOps,
			Converged:    pendingOps == 0,
		},
	}
}

// RenderPlanHuman formats a ReconcilePlan for human terminal output.
func RenderPlanHuman(plan ReconcilePlan, checkpointsRaw string) string {
	wfNames := make([]string, len(plan.Workflows))
	for i, w := range plan.Workflows {
		wfNames[i] = string(w)
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Plan: agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s, transport: %s, workflows: %s)\n",
		plan.RunID, plan.Backend, plan.Scenario, plan.Transport, strings.Join(wfNames, ","))
	if checkpointsRaw != "" {
		fmt.Fprintf(&b, "Checkpoints: 0s (initial), %s\n", checkpointsRaw)
	}
	fmt.Fprintf(&b, "Summary: total=%d satisfied=%d pending=%d converged=%v\n\n",
		plan.Summary.TotalOps, plan.Summary.SatisfiedOps, plan.Summary.PendingOps, plan.Summary.Converged)
	for _, op := range plan.Operations {
		fmt.Fprintf(&b, "  - [%s/%s] %s (%s)\n", op.Status, op.Kind, op.ID, op.Target)
		fmt.Fprintf(&b, "      action:       %s\n", op.Summary)
		if len(op.DependsOn) > 0 {
			fmt.Fprintf(&b, "      depends_on:   %s\n", strings.Join(op.DependsOn, ", "))
		}
		fmt.Fprintf(&b, "      precondition: %s\n", op.Precondition)
		fmt.Fprintf(&b, "      postcondition: %s\n", op.Postcondition)
	}
	return b.String()
}

// RenderObserveHuman formats ObservedState for human terminal output.
func RenderObserveHuman(obs ObservedState) string {
	portDisplay := "none"
	if obs.Workspace.BrokerPort != nil {
		portDisplay = fmt.Sprintf("%d", *obs.Workspace.BrokerPort)
	}
	brokerPID := "none"
	if obs.Broker.PID != nil {
		brokerPID = fmt.Sprintf("%d", *obs.Broker.PID)
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Observed: agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s)\n",
		obs.RunID, obs.Backend, obs.Scenario)
	fmt.Fprintf(&b, "  run_dir:    %s (exists=%v)\n", obs.RunDir, obs.Workspace.RunDirExists)
	fmt.Fprintf(&b, "  mux:        %s (server_alive=%v, session_exists=%v)\n",
		obs.Mux.Target, obs.Mux.ServerAlive, obs.Mux.SessionExists)
	fmt.Fprintf(&b, "  broker:     port=%s healthz_ok=%v pid=%s alive=%v\n",
		portDisplay, obs.Broker.HealthzOK, brokerPID, obs.Broker.PIDAlive)
	for _, peer := range obs.Peers {
		pidDisplay := "none"
		if peer.PID != nil {
			pidDisplay = fmt.Sprintf("%d", *peer.PID)
		}
		fmt.Fprintf(&b, "  peer %-10s session=%s pane_alive=%v pid=%s http=%v listening=%v\n",
			peer.Role, peer.SessionID, peer.PaneAlive, pidDisplay, peer.RegisteredInHTTP, peer.ListeningInHTTP)
	}
	return b.String()
}
