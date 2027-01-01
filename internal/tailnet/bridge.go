package tailnet

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"sync"
	"time"
)

const (
	// DefaultBridgeMaxConnections bounds concurrent spliced TCP connections per bridge.
	DefaultBridgeMaxConnections = 64

	// DefaultBridgeWhoIsTimeout bounds Tailscale WhoIs inspection on inbound LeafNode connections.
	DefaultBridgeWhoIsTimeout = 5 * time.Second

	// DefaultBridgeDialTimeout bounds loopback or tailnet upstream TCP dials.
	DefaultBridgeDialTimeout = 5 * time.Second

	defaultAcceptBackoffInitial = 5 * time.Millisecond
	defaultAcceptBackoffMax     = 1 * time.Second
)

// BridgeOptions configures bounded concurrency and timeouts for NATS LeafNode splice bridges.
type BridgeOptions struct {
	MaxConnections int
	WhoIsTimeout   time.Duration
	DialTimeout    time.Duration
	Logger         *slog.Logger
}

func (o BridgeOptions) withDefaults() BridgeOptions {
	if o.MaxConnections <= 0 {
		o.MaxConnections = DefaultBridgeMaxConnections
	}
	if o.WhoIsTimeout <= 0 {
		o.WhoIsTimeout = DefaultBridgeWhoIsTimeout
	}
	if o.DialTimeout <= 0 {
		o.DialTimeout = DefaultBridgeDialTimeout
	}
	if o.Logger == nil {
		o.Logger = slog.Default()
	}
	return o
}

// DialFunc dials a remote network address (satisfied by TailnetProvider.Dial).
type DialFunc func(ctx context.Context, network, addr string) (net.Conn, error)

type peerDialer func(ctx context.Context, conn net.Conn) (net.Conn, bool)

// tcpSpliceBridge implements the shared bounded-concurrency accept, backoff, tracking,
// channel-signaled Close, and bidirectional splice lifecycle for both inbound and outbound bridges.
type tcpSpliceBridge struct {
	name           string
	listener       net.Listener
	opts           BridgeOptions
	remoteAttr     string
	dialPeer       peerDialer
	backoffInitial time.Duration
	backoffMax     time.Duration

	sem      chan struct{}
	closedCh chan struct{}
	closeCtx context.Context
	cancel   context.CancelFunc

	mu     sync.Mutex
	closed bool
	conns  map[net.Conn]struct{}
	wg     sync.WaitGroup
}

func newTCPSpliceBridge(
	name string,
	listener net.Listener,
	opts BridgeOptions,
	remoteAttr string,
	dialPeer peerDialer,
) *tcpSpliceBridge {
	resolved := opts.withDefaults()
	closeCtx, cancel := context.WithCancel(context.Background())
	return &tcpSpliceBridge{
		name:           name,
		listener:       listener,
		opts:           resolved,
		remoteAttr:     remoteAttr,
		dialPeer:       dialPeer,
		backoffInitial: defaultAcceptBackoffInitial,
		backoffMax:     defaultAcceptBackoffMax,
		sem:            make(chan struct{}, resolved.MaxConnections),
		closedCh:       make(chan struct{}),
		closeCtx:       closeCtx,
		cancel:         cancel,
		conns:          make(map[net.Conn]struct{}),
	}
}

func (b *tcpSpliceBridge) Serve(ctx context.Context) error {
	if ctx == nil {
		ctx = context.Background()
	}
	if b.isClosed() || ctx.Err() != nil {
		_ = b.Close()
		return nil
	}

	serveCtx, cancelServe := context.WithCancel(ctx)
	defer cancelServe()

	stopCloseWatch := context.AfterFunc(b.closeCtx, cancelServe)
	defer stopCloseWatch()
	stopCtxWatch := context.AfterFunc(ctx, func() {
		_ = b.Close()
	})
	defer stopCtxWatch()

	var backoff time.Duration
	for {
		conn, err := b.listener.Accept()
		if err != nil {
			if b.isClosed() || errors.Is(err, net.ErrClosed) || ctx.Err() != nil {
				b.wg.Wait()
				return nil
			}
			if backoff == 0 {
				backoff = b.backoffInitial
			} else {
				backoff = min(backoff*2, b.backoffMax)
			}
			b.logAcceptError(err, backoff)
			if !b.waitBackoff(ctx, backoff) {
				b.wg.Wait()
				return nil
			}
			continue
		}
		backoff = 0

		select {
		case b.sem <- struct{}{}:
		default:
			b.logLimitReached(conn)
			_ = conn.Close()
			continue
		}

		if !b.trackConnAndAdd(conn) {
			<-b.sem
			_ = conn.Close()
			b.wg.Wait()
			return nil
		}

		go func(c net.Conn) {
			defer b.wg.Done()
			defer func() { <-b.sem }()
			defer b.untrackConn(c)
			b.handleConn(serveCtx, c)
		}(conn)
	}
}

func (b *tcpSpliceBridge) handleConn(ctx context.Context, inbound net.Conn) {
	defer func() { _ = inbound.Close() }()

	upstream, ok := b.dialPeer(ctx, inbound)
	if !ok || upstream == nil {
		return
	}
	if !b.trackConn(upstream) {
		_ = upstream.Close()
		return
	}
	defer b.untrackConn(upstream)
	defer func() { _ = upstream.Close() }()

	spliceBidirectional(inbound, upstream)
}

func (b *tcpSpliceBridge) waitBackoff(ctx context.Context, d time.Duration) bool {
	if d <= 0 {
		select {
		case <-ctx.Done():
			return false
		case <-b.closedCh:
			return false
		default:
			return true
		}
	}
	timer := time.NewTimer(d)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return false
	case <-b.closedCh:
		return false
	case <-timer.C:
		return true
	}
}

func (b *tcpSpliceBridge) logAcceptError(err error, backoff time.Duration) {
	if b.remoteAttr != "" {
		b.opts.Logger.Warn(b.name+" accept failed", "remote", b.remoteAttr, "backoff", backoff, "error", err)
		return
	}
	b.opts.Logger.Warn(b.name+" accept failed", "backoff", backoff, "error", err)
}

func (b *tcpSpliceBridge) logLimitReached(conn net.Conn) {
	if b.remoteAttr != "" {
		b.opts.Logger.Warn(b.name+" connection limit reached; rejecting connection", "remote", b.remoteAttr)
		return
	}
	b.opts.Logger.Warn(b.name+" connection limit reached; rejecting connection", "remote", remoteAddrString(conn))
}

func (b *tcpSpliceBridge) isClosed() bool {
	select {
	case <-b.closedCh:
		return true
	default:
		return false
	}
}

func (b *tcpSpliceBridge) trackConnAndAdd(c net.Conn) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return false
	}
	b.conns[c] = struct{}{}
	b.wg.Add(1)
	return true
}

func (b *tcpSpliceBridge) trackConn(c net.Conn) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return false
	}
	b.conns[c] = struct{}{}
	return true
}

func (b *tcpSpliceBridge) untrackConn(c net.Conn) {
	b.mu.Lock()
	delete(b.conns, c)
	b.mu.Unlock()
}

// Close signals teardown via closedCh, cancels in-flight connection setup contexts,
// closes the listener and all active spliced connections, and returns without blocking
// on handler goroutines (Serve drains wg before returning).
func (b *tcpSpliceBridge) Close() error {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return nil
	}
	b.closed = true
	close(b.closedCh)
	active := make([]net.Conn, 0, len(b.conns))
	for c := range b.conns {
		active = append(active, c)
	}
	b.mu.Unlock()

	b.cancel()
	err := b.listener.Close()
	for _, c := range active {
		_ = c.Close()
	}
	if errors.Is(err, net.ErrClosed) {
		return nil
	}
	return err
}

func remoteAddrString(c net.Conn) string {
	if c == nil || c.RemoteAddr() == nil {
		return ""
	}
	return c.RemoteAddr().String()
}

// InboundLeafBridge accepts inbound tailnet TCP connections for NATS Leaf Nodes,
// verifies each caller fail-closed via WhoIs + PeerCapMap, and splices authorized
// streams to the local embedded nats-server's ephemeral 127.0.0.1:0 LeafNode port.
type InboundLeafBridge struct {
	bridge *tcpSpliceBridge
}

// NewInboundLeafBridge constructs an InboundLeafBridge over listener targeting targetLoopback.
func NewInboundLeafBridge(
	listener net.Listener,
	lookup WhoIsLookup,
	targetLoopback string,
	grantCapability string,
	opts BridgeOptions,
) *InboundLeafBridge {
	resolved := opts.withDefaults()
	bridge := newTCPSpliceBridge(
		"inbound leaf bridge",
		listener,
		resolved,
		"",
		func(ctx context.Context, inbound net.Conn) (net.Conn, bool) {
			remoteAddr := remoteAddrString(inbound)

			whoIsCtx, cancelWhoIs := context.WithTimeout(ctx, resolved.WhoIsTimeout)
			id, err := Authorize(whoIsCtx, lookup, remoteAddr, grantCapability)
			cancelWhoIs()
			if err != nil {
				resolved.Logger.Warn(
					"rejecting unauthorized inbound tailnet NATS LeafNode connection",
					"remote", remoteAddr,
					"error", err,
				)
				return nil, false
			}

			dialCtx, cancelDial := context.WithTimeout(ctx, resolved.DialTimeout)
			var d net.Dialer
			upstream, err := d.DialContext(dialCtx, "tcp", targetLoopback)
			cancelDial()
			if err != nil {
				resolved.Logger.Warn(
					"failed to dial loopback NATS LeafNode port for authorized tailnet peer",
					"peer", id.NodeName,
					"remote", remoteAddr,
					"target", targetLoopback,
					"error", err,
				)
				return nil, false
			}
			return upstream, true
		},
	)
	return &InboundLeafBridge{bridge: bridge}
}

// Serve accepts and splices inbound connections until ctx is cancelled or Close is called.
func (b *InboundLeafBridge) Serve(ctx context.Context) error {
	return b.bridge.Serve(ctx)
}

// Close closes the tailnet listener and active spliced connections without blocking.
func (b *InboundLeafBridge) Close() error {
	return b.bridge.Close()
}

// OutboundLeafForwarder binds a local 127.0.0.1:0 loopback TCP listener and forwards
// connections from embedded nats-server's RemoteLeafOpts over TailnetProvider.Dial to
// a remote tailnet LeafNode address (zero nats-server fork).
type OutboundLeafForwarder struct {
	bridge *tcpSpliceBridge
}

// NewOutboundLeafForwarder binds an ephemeral 127.0.0.1:0 TCP listener forwarding to remoteAddr via dial.
func NewOutboundLeafForwarder(
	dial DialFunc,
	remoteAddr string,
	opts BridgeOptions,
) (*OutboundLeafForwarder, error) {
	if dial == nil {
		return nil, errors.New("outbound leaf forwarder requires a non-nil dial function")
	}
	if remoteAddr == "" {
		return nil, errors.New("outbound leaf forwarder requires a non-empty remoteAddr")
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, fmt.Errorf("bind loopback outbound leaf forwarder for %s: %w", remoteAddr, err)
	}
	resolved := opts.withDefaults()
	bridge := newTCPSpliceBridge(
		"outbound leaf forwarder",
		ln,
		resolved,
		remoteAddr,
		func(ctx context.Context, _ net.Conn) (net.Conn, bool) {
			dialCtx, cancelDial := context.WithTimeout(ctx, resolved.DialTimeout)
			remoteConn, dialErr := dial(dialCtx, "tcp", remoteAddr)
			cancelDial()
			if dialErr != nil {
				resolved.Logger.Debug(
					"outbound leaf forwarder tailnet dial failed",
					"remote", remoteAddr,
					"error", dialErr,
				)
				return nil, false
			}
			return remoteConn, true
		},
	)
	return &OutboundLeafForwarder{bridge: bridge}, nil
}

// LocalAddr returns the bound 127.0.0.1:<ephemeral_port> address for RemoteLeafOpts.
func (f *OutboundLeafForwarder) LocalAddr() string {
	return f.bridge.listener.Addr().String()
}

// Serve accepts loopback connections and forwards them via Dial until ctx is cancelled or Close is called.
func (f *OutboundLeafForwarder) Serve(ctx context.Context) error {
	return f.bridge.Serve(ctx)
}

// Close closes the loopback listener and active spliced connections without blocking.
func (f *OutboundLeafForwarder) Close() error {
	return f.bridge.Close()
}

func spliceBidirectional(a, b net.Conn) {
	var wg sync.WaitGroup
	wg.Add(2)

	copyOne := func(dst, src net.Conn) {
		defer wg.Done()
		_, _ = io.Copy(dst, src)
		if cw, ok := dst.(interface{ CloseWrite() error }); ok {
			_ = cw.CloseWrite()
		} else {
			_ = dst.Close()
		}
	}

	go copyOne(b, a)
	go copyOne(a, b)
	wg.Wait()
}
