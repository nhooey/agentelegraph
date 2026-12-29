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

// InboundLeafBridge accepts inbound tailnet TCP connections for NATS Leaf Nodes,
// verifies each caller fail-closed via WhoIs + PeerCapMap, and splices authorized
// streams to the local embedded nats-server's ephemeral 127.0.0.1:0 LeafNode port.
type InboundLeafBridge struct {
	listener        net.Listener
	lookup          WhoIsLookup
	targetLoopback  string
	grantCapability string
	opts            BridgeOptions

	sem    chan struct{}
	mu     sync.Mutex
	closed bool
	conns  map[net.Conn]struct{}
	wg     sync.WaitGroup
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
	return &InboundLeafBridge{
		listener:        listener,
		lookup:          lookup,
		targetLoopback:  targetLoopback,
		grantCapability: grantCapability,
		opts:            resolved,
		sem:             make(chan struct{}, resolved.MaxConnections),
		conns:           make(map[net.Conn]struct{}),
	}
}

// Serve accepts and splices inbound connections until ctx is cancelled or Close is called.
func (b *InboundLeafBridge) Serve(ctx context.Context) error {
	stopCancel := context.AfterFunc(ctx, func() {
		_ = b.Close()
	})
	defer stopCancel()

	for {
		conn, err := b.listener.Accept()
		if err != nil {
			b.mu.Lock()
			isClosed := b.closed
			b.mu.Unlock()
			if isClosed || errors.Is(err, net.ErrClosed) || ctx.Err() != nil {
				b.wg.Wait()
				return nil
			}
			b.opts.Logger.Warn("inbound leaf bridge accept failed", "error", err)
			continue
		}

		select {
		case b.sem <- struct{}{}:
		default:
			b.opts.Logger.Warn("inbound leaf bridge connection limit reached; rejecting connection", "remote", conn.RemoteAddr().String())
			_ = conn.Close()
			continue
		}

		if !b.trackConnAndAdd(conn) {
			<-b.sem
			_ = conn.Close()
			continue
		}

		go func(c net.Conn) {
			defer b.wg.Done()
			defer func() { <-b.sem }()
			defer b.untrackConn(c)
			b.handleConn(ctx, c)
		}(conn)
	}
}

func (b *InboundLeafBridge) handleConn(ctx context.Context, inbound net.Conn) {
	defer func() { _ = inbound.Close() }()

	remoteAddr := ""
	if inbound.RemoteAddr() != nil {
		remoteAddr = inbound.RemoteAddr().String()
	}

	whoIsCtx, cancelWhoIs := context.WithTimeout(ctx, b.opts.WhoIsTimeout)
	id, err := Authorize(whoIsCtx, b.lookup, remoteAddr, b.grantCapability)
	cancelWhoIs()
	if err != nil {
		b.opts.Logger.Warn(
			"rejecting unauthorized inbound tailnet NATS LeafNode connection",
			"remote", remoteAddr,
			"error", err,
		)
		return
	}

	dialCtx, cancelDial := context.WithTimeout(ctx, b.opts.DialTimeout)
	var d net.Dialer
	upstream, err := d.DialContext(dialCtx, "tcp", b.targetLoopback)
	cancelDial()
	if err != nil {
		b.opts.Logger.Warn(
			"failed to dial loopback NATS LeafNode port for authorized tailnet peer",
			"peer", id.NodeName,
			"remote", remoteAddr,
			"target", b.targetLoopback,
			"error", err,
		)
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

func (b *InboundLeafBridge) trackConnAndAdd(c net.Conn) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return false
	}
	b.conns[c] = struct{}{}
	b.wg.Add(1)
	return true
}

func (b *InboundLeafBridge) trackConn(c net.Conn) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return false
	}
	b.conns[c] = struct{}{}
	return true
}

func (b *InboundLeafBridge) untrackConn(c net.Conn) {
	b.mu.Lock()
	delete(b.conns, c)
	b.mu.Unlock()
}

// Close closes the tailnet listener, tears down all active spliced connections, and waits
// for all bridge goroutines to exit.
func (b *InboundLeafBridge) Close() error {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		b.wg.Wait()
		return nil
	}
	b.closed = true
	active := make([]net.Conn, 0, len(b.conns))
	for c := range b.conns {
		active = append(active, c)
	}
	b.mu.Unlock()

	err := b.listener.Close()
	for _, c := range active {
		_ = c.Close()
	}
	b.wg.Wait()
	if errors.Is(err, net.ErrClosed) {
		return nil
	}
	return err
}

// OutboundLeafForwarder binds a local 127.0.0.1:0 loopback TCP listener and forwards
// connections from embedded nats-server's RemoteLeafOpts over TailnetProvider.Dial to
// a remote tailnet LeafNode address (zero nats-server fork).
type OutboundLeafForwarder struct {
	listener   net.Listener
	dial       DialFunc
	remoteAddr string
	opts       BridgeOptions

	sem    chan struct{}
	mu     sync.Mutex
	closed bool
	conns  map[net.Conn]struct{}
	wg     sync.WaitGroup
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
	return &OutboundLeafForwarder{
		listener:   ln,
		dial:       dial,
		remoteAddr: remoteAddr,
		opts:       resolved,
		sem:        make(chan struct{}, resolved.MaxConnections),
		conns:      make(map[net.Conn]struct{}),
	}, nil
}

// LocalAddr returns the bound 127.0.0.1:<ephemeral_port> address for RemoteLeafOpts.
func (f *OutboundLeafForwarder) LocalAddr() string {
	return f.listener.Addr().String()
}

// Serve accepts loopback connections and forwards them via Dial until ctx is cancelled or Close is called.
func (f *OutboundLeafForwarder) Serve(ctx context.Context) error {
	stopCancel := context.AfterFunc(ctx, func() {
		_ = f.Close()
	})
	defer stopCancel()

	for {
		conn, err := f.listener.Accept()
		if err != nil {
			f.mu.Lock()
			isClosed := f.closed
			f.mu.Unlock()
			if isClosed || errors.Is(err, net.ErrClosed) || ctx.Err() != nil {
				f.wg.Wait()
				return nil
			}
			f.opts.Logger.Warn("outbound leaf forwarder accept failed", "remote", f.remoteAddr, "error", err)
			continue
		}

		select {
		case f.sem <- struct{}{}:
		default:
			f.opts.Logger.Warn("outbound leaf forwarder connection limit reached; rejecting connection", "remote", f.remoteAddr)
			_ = conn.Close()
			continue
		}

		if !f.trackConnAndAdd(conn) {
			<-f.sem
			_ = conn.Close()
			continue
		}

		go func(c net.Conn) {
			defer f.wg.Done()
			defer func() { <-f.sem }()
			defer f.untrackConn(c)
			f.handleConn(ctx, c)
		}(conn)
	}
}

func (f *OutboundLeafForwarder) handleConn(ctx context.Context, localConn net.Conn) {
	defer func() { _ = localConn.Close() }()

	dialCtx, cancelDial := context.WithTimeout(ctx, f.opts.DialTimeout)
	remoteConn, err := f.dial(dialCtx, "tcp", f.remoteAddr)
	cancelDial()
	if err != nil {
		f.opts.Logger.Debug(
			"outbound leaf forwarder tailnet dial failed",
			"remote", f.remoteAddr,
			"error", err,
		)
		return
	}
	if !f.trackConn(remoteConn) {
		_ = remoteConn.Close()
		return
	}
	defer f.untrackConn(remoteConn)
	defer func() { _ = remoteConn.Close() }()

	spliceBidirectional(localConn, remoteConn)
}

func (f *OutboundLeafForwarder) trackConnAndAdd(c net.Conn) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.closed {
		return false
	}
	f.conns[c] = struct{}{}
	f.wg.Add(1)
	return true
}

func (f *OutboundLeafForwarder) trackConn(c net.Conn) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.closed {
		return false
	}
	f.conns[c] = struct{}{}
	return true
}

func (f *OutboundLeafForwarder) untrackConn(c net.Conn) {
	f.mu.Lock()
	delete(f.conns, c)
	f.mu.Unlock()
}

// Close closes the loopback listener, tears down all active spliced connections, and waits
// for all forwarder goroutines to exit.
func (f *OutboundLeafForwarder) Close() error {
	f.mu.Lock()
	if f.closed {
		f.mu.Unlock()
		f.wg.Wait()
		return nil
	}
	f.closed = true
	active := make([]net.Conn, 0, len(f.conns))
	for c := range f.conns {
		active = append(active, c)
	}
	f.mu.Unlock()

	err := f.listener.Close()
	for _, c := range active {
		_ = c.Close()
	}
	f.wg.Wait()
	if errors.Is(err, net.ErrClosed) {
		return nil
	}
	return err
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
