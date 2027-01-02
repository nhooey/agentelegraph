package natsfed

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/nats-io/nats-server/v2/server"
	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

const (
	defaultLeafReconnectInterval = 100 * time.Millisecond
	defaultServerReadyTimeout    = 5 * time.Second
)

// EngineOptions configures the embedded NATS JetStream Leaf Node federation engine.
type EngineOptions struct {
	Config                config.AppConfig
	HomeDir               string
	LeafHost              string
	LeafPortOverride      *int
	PeerLeafURLOverrides  map[core.NodeId]string
	LeafReconnectInterval time.Duration
	Logger                *slog.Logger
	ReadEnv               func(string) (string, bool)
	ReadFile              func(string) (string, error)
}

type peerMetrics struct {
	connectedConsumers atomic.Int32
	enqueued           atomic.Uint64
	ingested           atomic.Uint64
	deadLettered       atomic.Uint64
	peerRejected       atomic.Uint64
}

func (m *peerMetrics) isConnected() bool {
	return m.connectedConsumers.Load() > 0
}

type outboundRef struct {
	originNode core.NodeId
	envelopeID core.EnvelopeId
	seq        uint64
}

// Engine embeds nats-server/v2 with JetStream + Leaf Nodes and implements broker.FederationTransport.
type Engine struct {
	cfg             config.AppConfig
	mode            config.FederationMode
	localNode       core.NodeId
	defaultRelay    *core.NodeId
	peers           map[core.NodeId]resolvedPeer
	metrics         map[core.NodeId]*peerMetrics
	agEventsEnabled bool
	logger          *slog.Logger

	ns         *server.Server
	nc         *nats.Conn
	js         jetstream.JetStream
	fedOut     jetstream.Stream
	fedRelay   jetstream.Stream
	leafHost   string
	leafPort   int
	storeDir   string
	jsDomain   string
	natsActive bool

	seqMu         sync.Mutex
	envelopeToSeq map[core.EnvelopeId]uint64
	seqToOutbound map[uint64]outboundRef

	svcMu sync.RWMutex
	svc   *broker.BrokerService

	runMu     sync.Mutex
	runCancel context.CancelFunc
	wg        sync.WaitGroup
	closed    atomic.Bool
}

// NeedsNATS reports whether the configuration requires starting the embedded NATS server.
// When both federation.mode == disabled and event_log.sinks.nats.enabled == false, zero
// network ports are opened and zero JetStream directories are created.
func NeedsNATS(cfg config.AppConfig) bool {
	if cfg.Federation.Mode != config.FederationModeDisabled {
		return true
	}
	return cfg.EventLog.Enabled && cfg.EventLog.Sinks.NATS.Enabled
}

// New initializes the embedded NATS JetStream server (only when NeedsNATS(cfg) is true),
// provisions FED_OUT (and FED_RELAY in relay mode), and rebuilds outbound sequence tracking
// from persisted JetStream FileStorage.
func New(opts EngineOptions) (*Engine, error) {
	logger := opts.Logger
	if logger == nil {
		logger = slog.Default()
	}
	cfg := opts.Config
	agEventsEnabled := cfg.EventLog.Enabled && cfg.EventLog.Sinks.NATS.Enabled

	e := &Engine{
		cfg:             cfg,
		mode:            cfg.Federation.Mode,
		peers:           map[core.NodeId]resolvedPeer{},
		metrics:         map[core.NodeId]*peerMetrics{},
		agEventsEnabled: agEventsEnabled,
		logger:          logger,
		envelopeToSeq:   map[core.EnvelopeId]uint64{},
		seqToOutbound:   map[uint64]outboundRef{},
	}

	if cfg.Node.ID != nil && strings.TrimSpace(*cfg.Node.ID) != "" {
		parsed, err := core.ParseNodeId(*cfg.Node.ID)
		if err != nil {
			return nil, fmt.Errorf("invalid node.id: %w", err)
		}
		e.localNode = parsed
	}

	if !NeedsNATS(cfg) {
		return e, nil
	}

	homeDir := opts.HomeDir
	if homeDir == "" {
		homeDir, _ = os.UserHomeDir()
	}

	federationEnabled := cfg.Federation.Mode != config.FederationModeDisabled
	if federationEnabled {
		if e.localNode.IsZero() {
			return nil, fmt.Errorf("node.id must be set when federation.mode is %q", cfg.Federation.Mode)
		}
		if cfg.Federation.DefaultRelay != nil {
			dr, err := core.ParseNodeId(*cfg.Federation.DefaultRelay)
			if err != nil {
				return nil, fmt.Errorf("invalid federation.default_relay: %w", err)
			}
			e.defaultRelay = &dr
		}
		peers, err := resolvePeers(cfg.Federation, homeDir, opts.ReadEnv, opts.ReadFile)
		if err != nil {
			return nil, err
		}
		for peerID, overrideURL := range opts.PeerLeafURLOverrides {
			if p, ok := peers[peerID]; ok && strings.TrimSpace(overrideURL) != "" {
				p.LeafURL = overrideURL
				peers[peerID] = p
			}
		}
		e.peers = peers
		for id := range peers {
			e.metrics[id] = &peerMetrics{}
		}
	}

	storeDir := config.ExpandTildePath(cfg.Federation.NATS.StoreDir, homeDir)
	if strings.TrimSpace(storeDir) == "" {
		return nil, errors.New("federation.nats.store_dir must not be empty when embedded NATS is enabled")
	}
	if err := os.MkdirAll(storeDir, 0o700); err != nil {
		return nil, fmt.Errorf("create JetStream store_dir %q: %w", storeDir, err)
	}
	if err := os.Chmod(storeDir, 0o700); err != nil {
		return nil, fmt.Errorf("chmod 0700 JetStream store_dir %q: %w", storeDir, err)
	}
	e.storeDir = storeDir

	jsDomain := "local"
	serverName := "agentelegraph-local"
	if !e.localNode.IsZero() {
		jsDomain = e.localNode.String()
		serverName = e.localNode.String()
	}
	e.jsDomain = jsDomain

	fedMaxBytes := int64(cfg.Federation.NATS.MaxBytes)
	if fedMaxBytes <= 0 {
		fedMaxBytes = int64(config.DefaultFederationNATSMaxBytes)
	}
	maxStore := fedMaxBytes * 2
	if agEventsEnabled {
		evBytes := int64(cfg.EventLog.Sinks.NATS.MaxBytes)
		if evBytes <= 0 {
			evBytes = eventlog.DefaultNATSMaxBytes
		}
		maxStore += evBytes
	}

	natsOpts := &server.Options{
		ServerName:        serverName,
		DontListen:        true,
		JetStream:         true,
		StoreDir:          storeDir,
		JetStreamDomain:   jsDomain,
		JetStreamMaxStore: maxStore,
		NoSigs:            true,
		NoLog:             true,
	}

	if federationEnabled {
		leafHost := strings.TrimSpace(opts.LeafHost)
		if leafHost == "" {
			leafHost = strings.TrimSpace(cfg.Server.Host)
		}
		if leafHost == "" {
			leafHost = "127.0.0.1"
		}
		leafPort := int(cfg.Federation.NATS.LeafPort)
		if opts.LeafPortOverride != nil {
			leafPort = *opts.LeafPortOverride
		}
		if leafPort == 0 {
			leafPort = int(config.DefaultFederationNATSLeafPort)
		}

		reconnectInterval := opts.LeafReconnectInterval
		if reconnectInterval <= 0 {
			reconnectInterval = defaultLeafReconnectInterval
		}

		users := BuildLeafNodeUsers(e.localNode, cfg.Federation.Mode, e.peers)
		remotes, err := BuildLeafNodeRemotes(e.localNode, cfg.Federation.Mode, e.peers, e.defaultRelay)
		if err != nil {
			return nil, err
		}

		natsOpts.LeafNode = server.LeafNodeOpts{
			Host:                    leafHost,
			Port:                    leafPort,
			Users:                   users,
			Remotes:                 remotes,
			ReconnectInterval:       reconnectInterval,
			DialTimeout:             2 * time.Second,
			IsolateLeafnodeInterest: true,
		}
		e.leafHost = leafHost
		e.leafPort = leafPort
	}

	ns, err := server.NewServer(natsOpts)
	if err != nil {
		return nil, fmt.Errorf("initialize embedded nats-server: %w", err)
	}
	go ns.Start()
	if !ns.ReadyForConnections(defaultServerReadyTimeout) {
		ns.Shutdown()
		ns.WaitForShutdown()
		return nil, errors.New("embedded nats-server did not become ready within timeout")
	}

	if federationEnabled && e.leafPort == server.RANDOM_PORT {
		vz, vzErr := ns.Varz(nil)
		if vzErr != nil || vz == nil || vz.LeafNode.Port <= 0 {
			ns.Shutdown()
			ns.WaitForShutdown()
			return nil, fmt.Errorf("resolve ephemeral NATS LeafNode port: %w", vzErr)
		}
		e.leafPort = vz.LeafNode.Port
	}

	nc, err := nats.Connect("", nats.InProcessServer(ns))
	if err != nil {
		ns.Shutdown()
		ns.WaitForShutdown()
		return nil, fmt.Errorf("connect in-process NATS client: %w", err)
	}

	js, err := jetstream.New(nc)
	if err != nil {
		nc.Close()
		ns.Shutdown()
		ns.WaitForShutdown()
		return nil, fmt.Errorf("create JetStream context: %w", err)
	}

	e.ns = ns
	e.nc = nc
	e.js = js
	e.natsActive = true

	if federationEnabled {
		if err := e.provisionStreams(context.Background(), fedMaxBytes); err != nil {
			_ = e.Close(context.Background())
			return nil, err
		}
		if err := e.rebuildOutboundIndex(context.Background()); err != nil {
			_ = e.Close(context.Background())
			return nil, err
		}
	}

	return e, nil
}

func (e *Engine) provisionStreams(ctx context.Context, maxBytes int64) error {
	dupSecs := e.cfg.Federation.NATS.DupWindowSeconds
	if dupSecs == 0 {
		dupSecs = config.DefaultFederationNATSDupWindowSeconds
	}
	dupWindow := time.Duration(dupSecs) * time.Second

	fedOutSubjects := []string{fmt.Sprintf("%s.%s.>", SubjectPrefix, e.localNode.String())}
	fedOut, err := e.js.CreateOrUpdateStream(ctx, jetstream.StreamConfig{
		Name:       StreamFedOut,
		Subjects:   fedOutSubjects,
		Retention:  jetstream.LimitsPolicy,
		Storage:    jetstream.FileStorage,
		MaxBytes:   maxBytes,
		Duplicates: dupWindow,
	})
	if err != nil {
		return fmt.Errorf("provision JetStream stream %s: %w", StreamFedOut, err)
	}
	e.fedOut = fedOut

	if e.mode == config.FederationModeRelay {
		relaySubjects := buildRelaySubjects(e.localNode, e.peers)
		if len(relaySubjects) > 0 {
			fedRelay, err := e.js.CreateOrUpdateStream(ctx, jetstream.StreamConfig{
				Name:       StreamFedRelay,
				Subjects:   relaySubjects,
				Retention:  jetstream.LimitsPolicy,
				Storage:    jetstream.FileStorage,
				MaxBytes:   maxBytes,
				Duplicates: dupWindow,
			})
			if err != nil {
				return fmt.Errorf("provision JetStream stream %s: %w", StreamFedRelay, err)
			}
			e.fedRelay = fedRelay
		}
	}
	return nil
}

func (e *Engine) rebuildOutboundIndex(ctx context.Context) error {
	if e.fedOut == nil {
		return nil
	}
	info, err := e.fedOut.Info(ctx)
	if err != nil {
		return fmt.Errorf("inspect %s stream: %w", StreamFedOut, err)
	}
	if info.State.Msgs == 0 || info.State.LastSeq < info.State.FirstSeq {
		return nil
	}
	e.seqMu.Lock()
	defer e.seqMu.Unlock()
	for seq := info.State.FirstSeq; seq <= info.State.LastSeq; seq++ {
		rawMsg, err := e.fedOut.GetMsg(ctx, seq)
		if err != nil {
			continue
		}
		var env Envelope
		if err := json.Unmarshal(rawMsg.Data, &env); err != nil {
			continue
		}
		if env.Kind != KindMessage {
			continue
		}
		orig, err := core.ParseNodeId(env.OriginNode)
		if err != nil {
			continue
		}
		envID, err := core.ParseEnvelopeId(env.EnvelopeID)
		if err != nil {
			continue
		}
		e.envelopeToSeq[envID] = seq
		e.seqToOutbound[seq] = outboundRef{
			originNode: orig,
			envelopeID: envID,
			seq:        seq,
		}
	}
	return nil
}

// JetStream returns the local in-process JetStream client (nil when NeedsNATS is false).
func (e *Engine) JetStream() jetstream.JetStream {
	return e.js
}

// NATSConn returns the local in-process *nats.Conn (nil when NeedsNATS is false).
func (e *Engine) NATSConn() *nats.Conn {
	return e.nc
}

// Server returns the embedded *server.Server (nil when NeedsNATS is false).
func (e *Engine) Server() *server.Server {
	return e.ns
}

// LeafAddr returns the bound LeafNode host:port when federation is enabled, or empty string.
func (e *Engine) LeafAddr() string {
	if !e.natsActive || e.mode == config.FederationModeDisabled || e.leafPort <= 0 {
		return ""
	}
	return net.JoinHostPort(e.leafHost, strconv.Itoa(e.leafPort))
}

// LocalNode implements broker.FederationTransport.
func (e *Engine) LocalNode() core.NodeId {
	return e.localNode
}

// Mode implements broker.FederationTransport.
func (e *Engine) Mode() config.FederationMode {
	return e.mode
}

// CanRouteTo implements broker.FederationTransport.
func (e *Engine) CanRouteTo(target core.NodeId) (*core.NodeId, bool) {
	if e.mode == config.FederationModeDisabled || target == e.localNode {
		return nil, false
	}
	if peer, ok := e.peers[target]; ok {
		if peer.Via != nil {
			v := *peer.Via
			return &v, true
		}
		if e.defaultRelay != nil && *e.defaultRelay != target {
			v := *e.defaultRelay
			return &v, true
		}
		return nil, true
	}
	// Allow routing back to any origin allowed via a configured trusted_relay.
	for _, peer := range e.peers {
		if peer.allowsRelayOrigin(target) {
			v := peer.NodeID
			return &v, true
		}
	}
	return nil, false
}

// Start launches the local FED_OUT advisory watcher and remote peer/relay consumer loops.
func (e *Engine) Start(ctx context.Context, svc *broker.BrokerService) {
	if !e.natsActive || e.mode == config.FederationModeDisabled {
		return
	}
	e.svcMu.Lock()
	e.svc = svc
	e.svcMu.Unlock()

	e.runMu.Lock()
	defer e.runMu.Unlock()
	if e.runCancel != nil {
		return
	}
	runCtx, cancel := context.WithCancel(ctx)
	e.runCancel = cancel

	// Watch FED_OUT (and FED_RELAY in relay mode) ack/term advisories locally to promote
	// queued_for_peer -> pending and reclaim confirmed stream entries.
	e.startFedOutAdvisoryWatcher(runCtx)
	if e.fedRelay != nil {
		e.startFedRelayAdvisoryWatcher(runCtx)
	}

	peerIDs := sortedNodeIDs(e.peers)
	switch e.mode {
	case config.FederationModePeer:
		for _, peerID := range peerIDs {
			peer := e.peers[peerID]
			if !shouldDialPeer(peer, e.defaultRelay) {
				continue
			}
			// Consume direct envelopes from peer's FED_OUT targeting localNode.
			e.wg.Add(1)
			go func(p resolvedPeer) {
				defer e.wg.Done()
				e.runRemoteConsumer(
					runCtx,
					p,
					StreamFedOut,
					fmt.Sprintf("to_%s", sanitizeConsumerToken(e.localNode.String())),
					fmt.Sprintf("%s.%s.%s.>", SubjectPrefix, p.NodeID.String(), e.localNode.String()),
				)
			}(peer)

			// If this peer is a trusted_relay, also consume relayed envelopes from its FED_RELAY.
			if peer.TrustedRelay {
				e.wg.Add(1)
				go func(p resolvedPeer) {
					defer e.wg.Done()
					e.runRemoteConsumer(
						runCtx,
						p,
						StreamFedRelay,
						fmt.Sprintf("to_%s", sanitizeConsumerToken(e.localNode.String())),
						fmt.Sprintf("%s.*.%s.>", SubjectPrefix, e.localNode.String()),
					)
				}(peer)
			}
		}

	case config.FederationModeRelay:
		for _, peerID := range peerIDs {
			peer := e.peers[peerID]
			e.wg.Add(1)
			go func(p resolvedPeer) {
				defer e.wg.Done()
				e.runRemoteConsumer(
					runCtx,
					p,
					StreamFedOut,
					fmt.Sprintf("relay_%s_from_%s", sanitizeConsumerToken(e.localNode.String()), sanitizeConsumerToken(p.NodeID.String())),
					fmt.Sprintf("%s.%s.>", SubjectPrefix, p.NodeID.String()),
				)
			}(peer)
		}
	}
}

// Close stops all consumer loops, drains the in-process NATS connection, and shuts down nats-server.
func (e *Engine) Close(_ context.Context) error {
	if !e.closed.CompareAndSwap(false, true) {
		return nil
	}
	e.runMu.Lock()
	cancel := e.runCancel
	e.runCancel = nil
	e.runMu.Unlock()
	if cancel != nil {
		cancel()
	}
	e.wg.Wait()

	if e.nc != nil {
		e.nc.Close()
	}
	if e.ns != nil {
		e.ns.Shutdown()
		e.ns.WaitForShutdown()
	}
	return nil
}

// Status implements broker.FederationTransport, returning read-only telemetry for GET /federation/status.
func (e *Engine) Status() broker.FederationStatus {
	st := broker.FederationStatus{
		Enabled: e.mode != config.FederationModeDisabled,
		Mode:    e.mode,
		NodeID:  e.localNode.String(),
		NATS: broker.FederationNATSStatus{
			Running:         e.natsActive,
			JetStreamDomain: e.jsDomain,
			LeafPort:        e.leafPort,
			AGEventsEnabled: e.agEventsEnabled,
		},
		Peers: make([]broker.FederationPeerStatus, 0, len(e.peers)),
	}

	if e.natsActive && e.ns != nil {
		if leafz, err := e.ns.Leafz(nil); err == nil && leafz != nil {
			st.NATS.LeafConnections = leafz.NumLeafs
		}
		ctx, cancel := context.WithTimeout(context.Background(), 250*time.Millisecond)
		defer cancel()
		if e.fedOut != nil {
			if info, err := e.fedOut.Info(ctx); err == nil && info != nil {
				st.NATS.FedOutMessages = info.State.Msgs
			}
		}
		if e.fedRelay != nil {
			if info, err := e.fedRelay.Info(ctx); err == nil && info != nil {
				st.NATS.FedRelayMessages = info.State.Msgs
			}
		}
	}

	for _, id := range sortedNodeIDs(e.peers) {
		p := e.peers[id]
		var viaStr *string
		if p.Via != nil {
			v := p.Via.String()
			viaStr = &v
		}
		ps := broker.FederationPeerStatus{
			NodeID:       id.String(),
			LeafURL:      p.LeafURL,
			Via:          viaStr,
			TrustedRelay: p.TrustedRelay,
		}
		if m := e.metrics[id]; m != nil {
			ps.Connected = m.isConnected()
			ps.Enqueued = m.enqueued.Load()
			ps.Ingested = m.ingested.Load()
			ps.DeadLettered = m.deadLettered.Load()
			ps.PeerRejected = m.peerRejected.Load()
		}
		st.Peers = append(st.Peers, ps)
	}

	return st
}

func (e *Engine) peerMetricsFor(node core.NodeId) *peerMetrics {
	if m, ok := e.metrics[node]; ok {
		return m
	}
	for _, p := range e.peers {
		if p.allowsRelayOrigin(node) {
			return e.metrics[p.NodeID]
		}
	}
	return nil
}

func (e *Engine) brokerService() *broker.BrokerService {
	e.svcMu.RLock()
	svc := e.svc
	e.svcMu.RUnlock()
	return svc
}
