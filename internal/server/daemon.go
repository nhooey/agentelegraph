package server

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"net/netip"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/natsfed"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/migrate"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
)

// BackgroundTask is a named, context-scoped daemon goroutine supervised by RunDaemonWithOptions.
// Tasks start in slice order and drain in reverse (LIFO) order during graceful shutdown.
type BackgroundTask struct {
	Name string
	Run  func(ctx context.Context)
}

// DaemonOptions configures optional overrides and extension hooks for RunDaemonWithOptions
// so Domains 04 (embedded NATS + tsnet) and 06 (CLI serve) can extend RunDaemon cleanly.
type DaemonOptions struct {
	Listener             net.Listener
	Version              string
	SSEKeepAlive         *time.Duration
	SSEDropGraceWindow   *time.Duration
	AdminToken           *core.SessionSecret
	Clock                broker.Clock
	WakeExecutor         broker.WakeExecutor
	Logger               *slog.Logger
	ExtraEventSinks      []eventlog.Sink
	ExtraBackgroundTasks []BackgroundTask
	OnReady              func(addr net.Addr)
}

// RunDaemon starts the local agentelegraph broker daemon wired onto Plan 19's
// TieredStore(BboltStore, ArchiveReader), running optional SQLite-to-bbolt auto-migration,
// archive.Sweeper, AlertSweeper, and configured event-log sinks until ctx is cancelled.
func RunDaemon(ctx context.Context, cfg config.AppConfig) error {
	return RunDaemonWithOptions(ctx, cfg, DaemonOptions{})
}

// RunDaemonWithOptions starts the local agentelegraph broker daemon with optional test/extension hooks.
func RunDaemonWithOptions(ctx context.Context, cfg config.AppConfig, opts DaemonOptions) error {
	if ctx == nil {
		ctx = context.Background()
	}
	logger := opts.Logger
	if logger == nil {
		logger = slog.Default()
	}
	homeDir, _ := os.UserHomeDir()

	if inertKeys := config.OverriddenInertFederationKeys(cfg.Federation); len(inertKeys) > 0 {
		logger.Warn(
			"Plan 17 HTTP-outbox federation tuning keys are inert under embedded NATS Leaf Node federation",
			"keys", inertKeys,
		)
	}

	// 1. Optional one-shot SQLite-to-bbolt auto-migration when configured.
	migRes, err := migrate.AutoMigrateIfNeeded(cfg.Storage)
	if err != nil {
		return fmt.Errorf("auto-migrate sqlite to bbolt: %w", err)
	}
	if migRes.Migrated && migRes.Summary != nil {
		logger.Info(
			"migrated legacy SQLite database to bbolt",
			"source", migRes.Summary.SourcePath,
			"destination", migRes.Summary.DestinationPath,
			"sessions", migRes.Summary.Sessions,
			"messages", migRes.Summary.Messages,
			"mcp_sessions", migRes.Summary.McpSessions,
		)
	}

	// 2. Open active BboltStore and wrap with manifest-pruned ArchiveReader in TieredStore.
	bboltPath := config.ExpandTildePath(cfg.Storage.BboltPath, homeDir)
	activeStore, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		return fmt.Errorf("open bbolt store %q: %w", bboltPath, err)
	}
	defer func() {
		if closeErr := activeStore.Close(); closeErr != nil {
			logger.Warn("failed to close bbolt store", "path", bboltPath, "error", closeErr)
		}
	}()

	staticIdentities, err := broker.ResolveStaticIdentities(cfg.Sessions.Identities, homeDir)
	if err != nil {
		return fmt.Errorf("resolve static identities: %w", err)
	}
	if len(staticIdentities) > 0 {
		protected := make(map[core.SessionId]struct{}, len(staticIdentities))
		for sid := range staticIdentities {
			protected[sid] = struct{}{}
		}
		activeStore.WithProtectedSessions(protected)
	}

	archiveDir := config.ExpandTildePath(cfg.Storage.Archive.Dir, homeDir)
	archiveReader := tiered.NewArchiveReader(archiveDir)
	tieredStore, err := tiered.New(tiered.Options{
		Active:           activeStore,
		Archive:          archiveReader,
		IncludeInQueries: cfg.Storage.Archive.IncludeInQueries,
	})
	if err != nil {
		return fmt.Errorf("initialize tiered store: %w", err)
	}

	// 3. Initialize embedded NATS JetStream Leaf Node federation engine (only when federation or NATS event_log sink is enabled).
	fedEngine, err := natsfed.New(natsfed.EngineOptions{
		Config:  cfg,
		HomeDir: homeDir,
		Logger:  logger,
	})
	if err != nil {
		return fmt.Errorf("initialize embedded NATS federation engine: %w", err)
	}
	defer func() {
		if closeErr := fedEngine.Close(context.Background()); closeErr != nil {
			logger.Warn("failed to close embedded NATS federation engine", "error", closeErr)
		}
	}()

	extraSinks := make([]eventlog.Sink, 0, len(opts.ExtraEventSinks)+1)
	if cfg.EventLog.Enabled && cfg.EventLog.Sinks.NATS.Enabled && fedEngine.JetStream() != nil {
		natsSink, sinkErr := eventlog.NewNATSSink(ctx, eventlog.NATSSinkOptions{
			JS:       fedEngine.JetStream(),
			Stream:   cfg.EventLog.Sinks.NATS.Stream,
			MaxAge:   time.Duration(cfg.EventLog.Sinks.NATS.MaxAgeHours) * time.Hour,
			MaxBytes: int64(cfg.EventLog.Sinks.NATS.MaxBytes),
		})
		if sinkErr != nil {
			return fmt.Errorf("initialize event log NATS sink: %w", sinkErr)
		}
		extraSinks = append(extraSinks, natsSink)
	}
	extraSinks = append(extraSinks, opts.ExtraEventSinks...)

	// 4. Build CloudEvents event-log dispatcher (file + stdout + embedded NATS AG_EVENTS + optional extension sinks).
	dispatcher, err := buildEventDispatcher(cfg.EventLog, extraSinks, logger)
	if err != nil {
		return fmt.Errorf("initialize event log dispatcher: %w", err)
	}

	// 4. Bind TCP listener before starting BrokerService so WakeEndpoint reflects the bound address.
	ln := opts.Listener
	if ln == nil {
		addr := net.JoinHostPort(cfg.Server.Host, strconv.Itoa(int(cfg.Server.Port)))
		ln, err = net.Listen("tcp", addr)
		if err != nil {
			_ = dispatcher.Close(context.Background())
			return fmt.Errorf("listen on %s: %w", addr, err)
		}
	}
	defer func() { _ = ln.Close() }()

	wakeEndpoint := buildWakeEndpoint(ln.Addr())
	nodeID := ""
	if cfg.Node.ID != nil {
		nodeID = *cfg.Node.ID
	}

	// 5. Construct BrokerService on TieredStore.
	brokerOpts := broker.DefaultBrokerOptions()
	brokerOpts.SessionsConfig = cfg.Sessions
	brokerOpts.MessagesConfig = cfg.Messages
	brokerOpts.Display = broker.DisplayFormatFromConfig(cfg.Display)
	brokerOpts.StaticIdentities = staticIdentities
	brokerOpts.Policy = cfg.Policy
	brokerOpts.NodeID = nodeID
	brokerOpts.EventDispatcher = dispatcher
	brokerOpts.EventLogIncludeBody = cfg.EventLog.IncludeBody
	brokerOpts.WakeEndpoint = wakeEndpoint
	brokerOpts.Federation = fedEngine
	if opts.Clock != nil {
		brokerOpts.Clock = opts.Clock
	}
	if opts.WakeExecutor != nil {
		brokerOpts.WakeExecutor = opts.WakeExecutor
	}
	svc := broker.NewBrokerService(tieredStore, brokerOpts)

	// 6. Prepare supervised background tasks (AlertSweeper, optional archive.Sweeper, extras).
	bgTasks := make([]BackgroundTask, 0, 2+len(opts.ExtraBackgroundTasks))
	bgTasks = append(bgTasks, BackgroundTask{
		Name: "alert-sweeper",
		Run: func(taskCtx context.Context) {
			sweeper := svc.StartAlertSweeper(taskCtx)
			<-taskCtx.Done()
			sweeper.Stop()
		},
	})

	if cfg.Storage.Archive.Enabled {
		policy, err := config.CompileRetentionPolicy(cfg.Storage.Archive)
		if err != nil {
			_ = svc.Shutdown(context.Background())
			return fmt.Errorf("compile archive retention policy: %w", err)
		}
		sweepInterval, err := config.ParseRetentionDuration(cfg.Storage.Archive.SweepInterval)
		if err != nil {
			_ = svc.Shutdown(context.Background())
			return fmt.Errorf("parse archive sweep_interval: %w", err)
		}
		archiveSweeper, err := archive.NewSweeper(archive.SweeperOptions{
			Store:                  activeStore,
			ArchiveDir:             archiveDir,
			Policy:                 policy,
			CompactAfterArchive:    cfg.Storage.Archive.CompactAfterArchive,
			CompactMinReclaimRatio: cfg.Storage.Archive.CompactMinReclaimRatio,
		})
		if err != nil {
			_ = svc.Shutdown(context.Background())
			return fmt.Errorf("initialize archive sweeper: %w", err)
		}
		bgTasks = append(bgTasks, BackgroundTask{
			Name: "archive-sweeper",
			Run: func(taskCtx context.Context) {
				archiveSweeper.Run(taskCtx, sweepInterval, func(res archive.SweepResult, sweepErr error) {
					if sweepErr != nil {
						logger.Warn("archive sweep failed", "error", sweepErr)
						return
					}
					if res.ArchivedCount > 0 {
						logger.Info(
							"archive sweep sealed terminal messages",
							"archived", res.ArchivedCount,
							"deleted", res.DeletedCount,
							"compacted", res.Compacted,
						)
					}
				})
			},
		})
	}
	if cfg.Federation.Mode != config.FederationModeDisabled {
		bgTasks = append(bgTasks, BackgroundTask{
			Name: "nats-federation",
			Run: func(taskCtx context.Context) {
				fedEngine.Start(taskCtx, svc)
				<-taskCtx.Done()
			},
		})
	}
	bgTasks = append(bgTasks, opts.ExtraBackgroundTasks...)

	runningTasks := startBackgroundTasks(bgTasks)

	// 7. Build stdlib net/http router & server.
	router := NewRouter(svc, cfg, RouterOptions{
		Version:            opts.Version,
		SSEKeepAlive:       opts.SSEKeepAlive,
		SSEDropGraceWindow: opts.SSEDropGraceWindow,
		AdminToken:         opts.AdminToken,
		ResolveAdminToken:  opts.AdminToken == nil,
		Logger:             logger,
	})

	httpServer := &http.Server{
		Handler:           router,
		ReadHeaderTimeout: 10 * time.Second,
	}

	serveErrCh := make(chan error, 1)
	go func() {
		if err := httpServer.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
			serveErrCh <- err
			return
		}
		serveErrCh <- nil
	}()

	if opts.OnReady != nil {
		opts.OnReady(ln.Addr())
	}

	var serveErr error
	select {
	case serveErr = <-serveErrCh:
	case <-ctx.Done():
		// Graceful shutdown: drain parked waiters with broker_restarting: true first.
		drained := svc.BeginShutdown()
		logger.Info("broker shutdown requested; draining parked listeners", "drained_waiters", drained)
		if drained > 0 {
			deadline := time.Now().Add(ShutdownWaiterDrainTimeout)
			for svc.ActiveWaiterCount() > 0 && time.Now().Before(deadline) {
				time.Sleep(5 * time.Millisecond)
			}
			time.Sleep(25 * time.Millisecond)
		}

		router.Close()
		shutdownCtx, cancelShutdown := context.WithTimeout(context.Background(), 5*time.Second)
		if err := httpServer.Shutdown(shutdownCtx); err != nil && !errors.Is(err, context.Canceled) {
			logger.Warn("HTTP server graceful shutdown returned error", "error", err)
		}
		cancelShutdown()
		serveErr = <-serveErrCh
	}

	router.Close()
	stopBackgroundTasksLIFO(runningTasks)

	shutdownCtx, cancelShutdown := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancelShutdown()
	if err := svc.Shutdown(shutdownCtx); err != nil {
		logger.Warn("broker shutdown returned error", "error", err)
	}

	return serveErr
}

type runningBackgroundTask struct {
	name   string
	cancel context.CancelFunc
	wg     *sync.WaitGroup
}

func startBackgroundTasks(tasks []BackgroundTask) []runningBackgroundTask {
	running := make([]runningBackgroundTask, 0, len(tasks))
	for _, task := range tasks {
		if task.Run == nil {
			continue
		}
		taskCtx, cancel := context.WithCancel(context.Background())
		var wg sync.WaitGroup
		wg.Add(1)
		runFn := task.Run
		go func() {
			defer wg.Done()
			runFn(taskCtx)
		}()
		running = append(running, runningBackgroundTask{
			name:   task.Name,
			cancel: cancel,
			wg:     &wg,
		})
	}
	return running
}

func stopBackgroundTasksLIFO(tasks []runningBackgroundTask) {
	for i := len(tasks) - 1; i >= 0; i-- {
		tasks[i].cancel()
		tasks[i].wg.Wait()
	}
}

func buildEventDispatcher(
	cfg config.EventLogConfig,
	extraSinks []eventlog.Sink,
	logger *slog.Logger,
) (eventlog.EventDispatcher, error) {
	if !cfg.Enabled {
		return eventlog.NoopDispatcher{}, nil
	}

	durability := eventlog.DurabilityBestEffort
	if cfg.Durability == config.EventLogDurabilitySyncFile {
		durability = eventlog.DurabilitySyncFile
	}

	var sinks []eventlog.Sink
	if cfg.Sinks.File.Enabled {
		fs, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:       cfg.Sinks.File.Path,
			MaxSizeMB:  cfg.Sinks.File.MaxSizeMB,
			MaxBackups: int(cfg.Sinks.File.MaxBackups),
			MaxAgeDays: int(cfg.Sinks.File.MaxAgeDays),
			SyncWrite:  durability == eventlog.DurabilitySyncFile,
		})
		if err != nil {
			return nil, err
		}
		sinks = append(sinks, fs)
	}
	if cfg.Sinks.Stdout.Enabled {
		sinks = append(sinks, eventlog.NewStdoutSink(eventlog.StdoutSinkOptions{}))
	}
	sinks = append(sinks, extraSinks...)

	if len(sinks) == 0 {
		return eventlog.NoopDispatcher{}, nil
	}

	return eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
		Durability: durability,
		Sinks:      sinks,
		OnError: func(sinkName string, env eventlog.Envelope, err error) {
			logger.Warn("eventlog sink write failed", "sink", sinkName, "event_type", env.Type, "error", err)
		},
	})
}

func buildWakeEndpoint(addr net.Addr) *broker.WakeEndpoint {
	if addr == nil {
		return nil
	}
	tcpAddr, ok := addr.(*net.TCPAddr)
	if ok {
		ep := broker.WakeEndpointFromAddrPort(tcpAddr.AddrPort())
		return &ep
	}
	ap, err := netip.ParseAddrPort(addr.String())
	if err != nil {
		return nil
	}
	ep := broker.WakeEndpointFromAddrPort(ap)
	return &ep
}
