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
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	defaultLeafReconnectInterval = 100 * time.Millisecond
	defaultServerReadyTimeout    = 5 * time.Second
	consumerBindTimeout          = 2 * time.Second
	consumerFetchTimeout         = 500 * time.Millisecond
	consumerRetryInitialBackoff  = 20 * time.Millisecond
	consumerRetryMaxBackoff      = 100 * time.Millisecond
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
	connected    atomic.Bool
	enqueued     atomic.Uint64
	ingested     atomic.Uint64
	deadLettered atomic.Uint64
	peerRejected atomic.Uint64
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

	// Watch FED_OUT ack/term advisories locally to promote queued_for_peer -> pending.
	e.wg.Add(1)
	go func() {
		defer e.wg.Done()
		e.watchFedOutAdvisories(runCtx)
	}()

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
					true,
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
						false,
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
					true,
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

// PublishMessage implements broker.FederationTransport by publishing a typed message envelope
// to local JetStream stream FED_OUT (`ag.fed.<origin>.<target>.message`) with MsgID `<origin>:<envelope_id>`.
func (e *Engine) PublishMessage(ctx context.Context, msg broker.OutboundFederatedMessage) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	payloadBytes, err := json.Marshal(MessagePayload{
		FromSession:       msg.FromSession.String(),
		ToSession:         msg.ToSession.String(),
		ThreadID:          msg.ThreadID,
		Body:              msg.Body,
		Metadata:          msg.Metadata,
		RequireAck:        msg.RequireAck,
		AckTimeoutSeconds: msg.AckTimeoutSeconds,
	})
	if err != nil {
		return fmt.Errorf("marshal message payload: %w", err)
	}
	origMsgID := msg.OriginMessageID.Int64()
	env := Envelope{
		OriginNode:      msg.OriginNode.String(),
		TargetNode:      msg.TargetNode.String(),
		EnvelopeID:      msg.EnvelopeID.String(),
		Kind:            KindMessage,
		OriginMessageID: &origMsgID,
		CreatedAtMs:     msg.CreatedAt.Int64(),
		Payload:         payloadBytes,
	}
	pubAck, err := e.publishToFedOut(ctx, msg.OriginNode, msg.TargetNode, msg.EnvelopeID, KindMessage, env)
	if err != nil {
		return err
	}
	e.seqMu.Lock()
	e.envelopeToSeq[msg.EnvelopeID] = pubAck.Sequence
	e.seqToOutbound[pubAck.Sequence] = outboundRef{
		originNode: msg.OriginNode,
		envelopeID: msg.EnvelopeID,
		seq:        pubAck.Sequence,
	}
	e.seqMu.Unlock()

	if m := e.peerMetricsFor(msg.TargetNode); m != nil {
		m.enqueued.Add(1)
	}
	return nil
}

// PublishDeliveryReceipt implements broker.FederationTransport.
func (e *Engine) PublishDeliveryReceipt(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	deliveredAt core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(deliveredAt)
	if err != nil {
		return err
	}
	payloadBytes, err := json.Marshal(DeliveryReceiptPayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		DeliveredAtMs:      deliveredAt.Int64(),
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindDeliveryReceipt,
		CreatedAtMs: deliveredAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindDeliveryReceipt, env)
	return err
}

// PublishAck implements broker.FederationTransport.
func (e *Engine) PublishAck(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	status core.AckStatus,
	note *string,
	updatedAt core.TimestampMs,
	deliveredAt *core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(updatedAt)
	if err != nil {
		return err
	}
	var delMs *int64
	if deliveredAt != nil {
		v := deliveredAt.Int64()
		delMs = &v
	}
	payloadBytes, err := json.Marshal(AckPayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		Status:             string(status),
		Note:               note,
		UpdatedAtMs:        updatedAt.Int64(),
		DeliveredAtMs:      delMs,
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindAck,
		CreatedAtMs: updatedAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindAck, env)
	return err
}

// PublishRevoke implements broker.FederationTransport by publishing a post-handoff revoke
// tombstone envelope to FED_OUT (`ag.fed.<origin>.<target>.revoke`).
func (e *Engine) PublishRevoke(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	revokedAt core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(revokedAt)
	if err != nil {
		return err
	}
	payloadBytes, err := json.Marshal(RevokePayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		RevokedAtMs:        revokedAt.Int64(),
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindRevoke,
		CreatedAtMs: revokedAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindRevoke, env)
	return err
}

// CancelLocalOutbound implements broker.FederationTransport by removing a pre-handoff message
// from local FED_OUT via JetStream stream.DeleteMsg.
func (e *Engine) CancelLocalOutbound(ctx context.Context, envelopeID core.EnvelopeId) (bool, error) {
	if !e.natsActive || e.fedOut == nil {
		return false, nil
	}
	e.seqMu.Lock()
	seq, ok := e.envelopeToSeq[envelopeID]
	if ok {
		delete(e.envelopeToSeq, envelopeID)
		delete(e.seqToOutbound, seq)
	}
	e.seqMu.Unlock()
	if !ok {
		return false, nil
	}
	if err := e.fedOut.DeleteMsg(ctx, seq); err != nil {
		if errors.Is(err, jetstream.ErrMsgNotFound) {
			return false, nil
		}
		return false, fmt.Errorf("delete FED_OUT seq %d for envelope %s: %w", seq, envelopeID, err)
	}
	return true, nil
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
			ps.Connected = m.connected.Load()
			ps.Enqueued = m.enqueued.Load()
			ps.Ingested = m.ingested.Load()
			ps.DeadLettered = m.deadLettered.Load()
			ps.PeerRejected = m.peerRejected.Load()
		}
		st.Peers = append(st.Peers, ps)
	}

	return st
}

func (e *Engine) publishToFedOut(
	ctx context.Context,
	origin core.NodeId,
	target core.NodeId,
	envelopeID core.EnvelopeId,
	kind EnvelopeKind,
	env Envelope,
) (*jetstream.PubAck, error) {
	data, err := json.Marshal(env)
	if err != nil {
		return nil, fmt.Errorf("marshal federation envelope: %w", err)
	}
	subj := Subject(origin, target, kind)
	pubAck, err := e.js.Publish(ctx, subj, data, jetstream.WithMsgID(MsgID(origin, envelopeID)))
	if err != nil {
		return nil, fmt.Errorf("publish %s envelope to %s: %w", kind, subj, err)
	}
	return pubAck, nil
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

type jsAdvisory struct {
	StreamSeq uint64 `json:"stream_seq"`
}

func (e *Engine) watchFedOutAdvisories(ctx context.Context) {
	if e.nc == nil {
		return
	}
	ackedCh := make(chan *nats.Msg, 128)
	ackedSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSMetricConsumerAckPre, StreamFedOut), ackedCh)
	if err != nil {
		e.logger.Warn("failed to subscribe to FED_OUT ack metrics", "error", err)
		return
	}
	defer func() { _ = ackedSub.Unsubscribe() }()

	termCh := make(chan *nats.Msg, 64)
	termSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSAdvisoryConsumerMsgTerminatedPre, StreamFedOut), termCh)
	if err != nil {
		e.logger.Warn("failed to subscribe to FED_OUT terminated advisories", "error", err)
		return
	}
	defer func() { _ = termSub.Unsubscribe() }()

	for {
		select {
		case <-ctx.Done():
			return
		case m := <-ackedCh:
			var adv jsAdvisory
			if json.Unmarshal(m.Data, &adv) != nil || adv.StreamSeq == 0 {
				continue
			}
			ref, ok := e.takeOutboundRef(adv.StreamSeq)
			if ok {
				if svc := e.brokerService(); svc != nil {
					if _, err := svc.PromoteFederatedOutboundToPending(ref.originNode, ref.envelopeID); err != nil {
						e.logger.Warn("failed to promote federated outbound message to pending", "envelope_id", ref.envelopeID.String(), "error", err)
					}
				}
			}
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, adv.StreamSeq)
			}
		case m := <-termCh:
			var adv jsAdvisory
			if json.Unmarshal(m.Data, &adv) != nil || adv.StreamSeq == 0 {
				continue
			}
			_, _ = e.takeOutboundRef(adv.StreamSeq)
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, adv.StreamSeq)
			}
		}
	}
}

func (e *Engine) takeOutboundRef(seq uint64) (outboundRef, bool) {
	e.seqMu.Lock()
	defer e.seqMu.Unlock()
	ref, ok := e.seqToOutbound[seq]
	if ok {
		delete(e.seqToOutbound, seq)
		delete(e.envelopeToSeq, ref.envelopeID)
	}
	return ref, ok
}

func (e *Engine) runRemoteConsumer(
	ctx context.Context,
	sourcePeer resolvedPeer,
	streamName string,
	consumerName string,
	filterSubject string,
	sampleAck bool,
) {
	remoteJS, err := jetstream.NewWithDomain(e.nc, sourcePeer.NodeID.String())
	if err != nil {
		e.logger.Warn("failed to construct remote JetStream domain client", "peer", sourcePeer.NodeID.String(), "error", err)
		return
	}

	backoff := consumerRetryInitialBackoff
	for {
		if ctx.Err() != nil {
			return
		}

		bindCtx, cancelBind := context.WithTimeout(ctx, consumerBindTimeout)
		cfg := jetstream.ConsumerConfig{
			Durable:       consumerName,
			FilterSubject: filterSubject,
			AckPolicy:     jetstream.AckExplicitPolicy,
			DeliverPolicy: jetstream.DeliverAllPolicy,
			AckWait:       10 * time.Second,
		}
		if sampleAck {
			cfg.SampleFrequency = "100%"
		}
		cons, err := remoteJS.CreateOrUpdateConsumer(bindCtx, streamName, cfg)
		cancelBind()
		if err != nil {
			if m := e.metrics[sourcePeer.NodeID]; m != nil {
				m.connected.Store(false)
			}
			select {
			case <-ctx.Done():
				return
			case <-time.After(backoff):
			}
			backoff = min(backoff*2, consumerRetryMaxBackoff)
			continue
		}

		backoff = consumerRetryInitialBackoff
		if m := e.metrics[sourcePeer.NodeID]; m != nil {
			m.connected.Store(true)
		}

		e.consumeLoop(ctx, sourcePeer, cons)

		if m := e.metrics[sourcePeer.NodeID]; m != nil {
			m.connected.Store(false)
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(backoff):
		}
	}
}

func (e *Engine) consumeLoop(ctx context.Context, sourcePeer resolvedPeer, cons jetstream.Consumer) {
	for {
		if ctx.Err() != nil {
			return
		}
		batch, err := cons.Fetch(16, jetstream.FetchMaxWait(consumerFetchTimeout))
		if err != nil {
			return
		}
		var fetchErr error
		for msg := range batch.Messages() {
			e.handleInboundMsg(ctx, sourcePeer, msg)
		}
		fetchErr = batch.Error()
		if fetchErr != nil && !errors.Is(fetchErr, context.DeadlineExceeded) && !errors.Is(fetchErr, nats.ErrTimeout) {
			return
		}
	}
}

func (e *Engine) handleInboundMsg(ctx context.Context, sourcePeer resolvedPeer, msg jetstream.Msg) {
	var rawEnv Envelope
	if err := json.Unmarshal(msg.Data(), &rawEnv); err != nil {
		e.terminateRejected(ctx, sourcePeer, msg, nil, "invalid_json", fmt.Sprintf("unmarshal federation envelope: %v", err))
		return
	}

	validated, err := ValidateEnvelopeAgainstSubject(msg.Subject(), rawEnv)
	if err != nil {
		reason, _ := IsPermanentRejection(err)
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
		return
	}

	if err := ValidateOriginAuthority(e.localNode, sourcePeer, validated.OriginNode); err != nil {
		reason, _ := IsPermanentRejection(err)
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
		return
	}

	if validated.TargetNode == e.localNode {
		if err := e.handleLocalDestinationEnvelope(ctx, validated); err != nil {
			if reason, permanent := IsPermanentRejection(err); permanent {
				e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
				return
			}
			// Transient error: Nak with short delay for retry.
			_ = msg.NakWithDelay(100 * time.Millisecond)
			return
		}
		if m := e.metrics[sourcePeer.NodeID]; m != nil {
			m.ingested.Add(1)
		}
		_ = msg.Ack()
		return
	}

	// Relay custody path: only active when federation.mode == relay.
	if e.mode != config.FederationModeRelay || e.fedRelay == nil {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "unroutable_target", "target_node does not match local node and relay mode is disabled")
		return
	}
	if validated.TargetNode == sourcePeer.NodeID {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "relay_self_loop", "relay refused self-loop envelope targeting submitting peer")
		return
	}
	if _, ok := e.peers[validated.TargetNode]; !ok {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "unknown_target_node", "target_node is not a configured downstream peer")
		return
	}

	// Buffer in durable FileStorage stream FED_RELAY without writing into local messages.
	if _, err := e.js.Publish(
		ctx,
		msg.Subject(),
		msg.Data(),
		jetstream.WithMsgID(MsgID(validated.OriginNode, validated.EnvelopeID)),
	); err != nil {
		_ = msg.NakWithDelay(100 * time.Millisecond)
		return
	}

	if svc := e.brokerService(); svc != nil && validated.Kind == KindMessage {
		var mp MessagePayload
		if json.Unmarshal(validated.Payload, &mp) == nil {
			svc.EmitFederationRelayed(ctx, eventlog.FederationRelayedInput{
				OriginNode:      validated.OriginNode.String(),
				RelayNode:       e.localNode.String(),
				TargetNode:      validated.TargetNode.String(),
				FromSession:     mp.FromSession,
				ToSession:       mp.ToSession,
				RemoteMessageID: validated.EnvelopeID.String(),
				ThreadID:        mp.ThreadID,
				Attempt:         1,
				Body:            mp.Body,
			})
		}
	}

	if m := e.metrics[sourcePeer.NodeID]; m != nil {
		m.ingested.Add(1)
	}
	_ = msg.Ack()
}

func (e *Engine) handleLocalDestinationEnvelope(ctx context.Context, env ValidatedEnvelope) error {
	svc := e.brokerService()
	if svc == nil {
		return errors.New("broker service not attached")
	}

	switch env.Kind {
	case KindMessage:
		var mp MessagePayload
		if err := json.Unmarshal(env.Payload, &mp); err != nil {
			return permanentReject("invalid_payload", "unmarshal message payload: %v", err)
		}
		bareFrom, err := core.ParseSessionId(mp.FromSession)
		if err != nil {
			return permanentReject("forbidden_session", "invalid from_session: %v", err)
		}
		bareTo, err := core.ParseSessionId(mp.ToSession)
		if err != nil {
			return permanentReject("forbidden_session", "invalid to_session: %v", err)
		}
		_, err = svc.IngestFederatedMessage(ctx, broker.IngestFederatedMessageParams{
			OriginNode:        env.OriginNode,
			OriginMessageID:   env.OriginMessageID,
			EnvelopeID:        env.EnvelopeID,
			BareFromSession:   bareFrom,
			BareToSession:     bareTo,
			ThreadID:          mp.ThreadID,
			Body:              mp.Body,
			Metadata:          mp.Metadata,
			RequireAck:        mp.RequireAck,
			AckTimeoutSeconds: mp.AckTimeoutSeconds,
		})
		return err

	case KindDeliveryReceipt:
		var rp DeliveryReceiptPayload
		if err := json.Unmarshal(env.Payload, &rp); err != nil {
			return permanentReject("invalid_payload", "unmarshal delivery_receipt payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(rp.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		deliveredAt, err := core.NewTimestampMs(rp.DeliveredAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid delivered_at_ms: %v", err)
		}
		_, err = svc.ApplyFederatedDeliveryReceipt(ctx, storage.ApplyFederatedDeliveryReceiptInput{
			OriginNode:  e.localNode,
			EnvelopeID:  origEnvID,
			DeliveredAt: deliveredAt,
		})
		return err

	case KindAck:
		var ap AckPayload
		if err := json.Unmarshal(env.Payload, &ap); err != nil {
			return permanentReject("invalid_payload", "unmarshal ack payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(ap.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		ackStatus, err := core.ParseAckStatus(ap.Status)
		if err != nil {
			return permanentReject("invalid_payload", "invalid ack status: %v", err)
		}
		updatedAt, err := core.NewTimestampMs(ap.UpdatedAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid updated_at_ms: %v", err)
		}
		var deliveredAt *core.TimestampMs
		if ap.DeliveredAtMs != nil {
			ts, tsErr := core.NewTimestampMs(*ap.DeliveredAtMs)
			if tsErr != nil {
				return permanentReject("invalid_payload", "invalid delivered_at_ms: %v", tsErr)
			}
			deliveredAt = &ts
		}
		_, err = svc.ApplyFederatedAck(ctx, storage.ApplyFederatedAckInput{
			OriginNode:  e.localNode,
			EnvelopeID:  origEnvID,
			AckStatus:   ackStatus,
			AckNote:     ap.Note,
			UpdatedAt:   updatedAt,
			DeliveredAt: deliveredAt,
		})
		return err

	case KindRevoke:
		var rp RevokePayload
		if err := json.Unmarshal(env.Payload, &rp); err != nil {
			return permanentReject("invalid_payload", "unmarshal revoke payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(rp.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		revokedAt, err := core.NewTimestampMs(rp.RevokedAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid revoked_at_ms: %v", err)
		}
		_, err = svc.ApplyFederatedRevoke(ctx, storage.ApplyFederatedRevokeInput{
			OriginNode: env.OriginNode,
			EnvelopeID: origEnvID,
			RevokedAt:  revokedAt,
		})
		return err

	default:
		return permanentReject("invalid_kind", "unsupported envelope kind %q", env.Kind)
	}
}

func (e *Engine) terminateRejected(
	ctx context.Context,
	sourcePeer resolvedPeer,
	msg jetstream.Msg,
	rawEnv *Envelope,
	reasonCode string,
	detail string,
) {
	e.logger.Warn(
		"dead-lettering rejected federated envelope",
		"peer", sourcePeer.NodeID.String(),
		"subject", msg.Subject(),
		"reason_code", reasonCode,
		"detail", detail,
	)

	if m := e.metrics[sourcePeer.NodeID]; m != nil {
		m.deadLettered.Add(1)
		if reasonCode == "spoofed_origin_node" || reasonCode == "forged_subject" || reasonCode == "unroutable_target" || reasonCode == "relay_self_loop" {
			m.peerRejected.Add(1)
		}
	}

	if svc := e.brokerService(); svc != nil {
		if reasonCode == "spoofed_origin_node" || reasonCode == "forged_subject" || reasonCode == "unroutable_target" || reasonCode == "relay_self_loop" {
			svc.EmitFederationPeerRejected(ctx, eventlog.FederationPeerRejectedData{
				PeerNode:   sourcePeer.NodeID.String(),
				Direction:  "inbound",
				ReasonCode: reasonCode,
			})
		}
		if rawEnv != nil && rawEnv.Kind == KindMessage {
			var mp MessagePayload
			if json.Unmarshal(rawEnv.Payload, &mp) == nil {
				origNode := rawEnv.OriginNode
				if origNode == "" {
					origNode = sourcePeer.NodeID.String()
				}
				targetNode := rawEnv.TargetNode
				if targetNode == "" {
					targetNode = e.localNode.String()
				}
				remID := rawEnv.EnvelopeID
				if remID == "" {
					remID = "unknown"
				}
				svc.EmitFederationDeadLettered(ctx, eventlog.FederationDeadLetteredInput{
					OriginNode:      origNode,
					TargetNode:      targetNode,
					FromSession:     mp.FromSession,
					ToSession:       mp.ToSession,
					RemoteMessageID: remID,
					ThreadID:        mp.ThreadID,
					Attempts:        1,
					ReasonCode:      reasonCode,
					Body:            mp.Body,
				})
			}
		}
	}

	// Permanent rejection: Term() immediately with zero retry loops.
	_ = msg.TermWithReason(reasonCode)
}

func sanitizeConsumerToken(s string) string {
	return strings.ReplaceAll(s, "-", "_")
}
