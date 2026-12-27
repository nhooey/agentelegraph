use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use agentelegraph::broker::{BrokerOptions, BrokerService, Clock, WakeEndpoint};
use agentelegraph::client::BrokerClient;
use agentelegraph::config::{AppConfig, FlagOverrides, load_config, load_shipped_defaults};
use agentelegraph::server::{
    DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive, serve_with_unread_alert_sweeper,
};
use agentelegraph::storage::sqlite::SqliteStore;

pub(crate) fn localhost_http_client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

/// Polls an async readiness condition until it returns `true` or `timeout` elapses.
pub(crate) async fn wait_until<F, Fut>(timeout: Duration, description: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if condition().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) struct TestServer {
    pub(crate) addr: SocketAddr,
    pub(crate) base_url: String,
    pub(crate) broker: BrokerService,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    pub(crate) fn default_broker_options() -> BrokerOptions {
        let config = load_shipped_defaults().unwrap().config;
        BrokerOptions::new(config.sessions, config.display)
            .with_messages_config(config.messages)
            .with_timing_dir(None)
    }

    pub(crate) fn port(&self) -> u16 {
        self.addr.port()
    }

    pub(crate) async fn start_in_memory() -> Self {
        Self::start_in_memory_with_sse_keep_alive(Some(DEFAULT_SSE_KEEP_ALIVE)).await
    }

    pub(crate) async fn start_in_memory_with_sse_keep_alive(
        sse_keep_alive: Option<Duration>,
    ) -> Self {
        Self::start_in_memory_with_options(sse_keep_alive, None).await
    }

    pub(crate) async fn start_in_memory_with_timing_dir(timing_dir: &Path) -> Self {
        Self::start_in_memory_with_options(
            Some(DEFAULT_SSE_KEEP_ALIVE),
            Some(timing_dir.to_path_buf()),
        )
        .await
    }

    pub(crate) async fn start_in_memory_with_options(
        sse_keep_alive: Option<Duration>,
        timing_dir: Option<PathBuf>,
    ) -> Self {
        let broker_options = Self::default_broker_options().with_timing_dir(timing_dir);
        Self::start_in_memory_with_broker_options(sse_keep_alive, broker_options).await
    }

    pub(crate) async fn start_in_memory_with_broker_options(
        sse_keep_alive: Option<Duration>,
        broker_options: BrokerOptions,
    ) -> Self {
        let flags = FlagOverrides {
            host: Some("127.0.0.1".to_owned()),
            port: Some(7337),
            ..FlagOverrides::default()
        };
        let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
        Self::start_in_memory_with_config(config, sse_keep_alive, broker_options).await
    }

    pub(crate) async fn start_in_memory_with_config(
        config: AppConfig,
        sse_keep_alive: Option<Duration>,
        broker_options: BrokerOptions,
    ) -> Self {
        let store = SqliteStore::open_in_memory().unwrap();
        Self::start_on_addr(
            "127.0.0.1:0".parse().unwrap(),
            store,
            config,
            sse_keep_alive,
            broker_options,
            false,
        )
        .await
    }

    pub(crate) async fn start(db_path: &Path) -> Self {
        Self::start_with_sse_keep_alive(db_path, Some(DEFAULT_SSE_KEEP_ALIVE)).await
    }

    pub(crate) async fn start_with_sse_keep_alive(
        db_path: &Path,
        sse_keep_alive: Option<Duration>,
    ) -> Self {
        Self::start_with_options(db_path, sse_keep_alive, None).await
    }

    pub(crate) async fn start_with_timing_dir(db_path: &Path, timing_dir: &Path) -> Self {
        Self::start_with_options(
            db_path,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            Some(timing_dir.to_path_buf()),
        )
        .await
    }

    pub(crate) async fn start_with_options(
        db_path: &Path,
        sse_keep_alive: Option<Duration>,
        timing_dir: Option<PathBuf>,
    ) -> Self {
        let broker_options = Self::default_broker_options().with_timing_dir(timing_dir);
        Self::start_with_broker_options(db_path, sse_keep_alive, broker_options).await
    }

    pub(crate) async fn start_with_clock(db_path: &Path, clock: Arc<dyn Clock>) -> Self {
        let broker_options = Self::default_broker_options().with_clock(clock);
        Self::start_with_broker_options(db_path, Some(DEFAULT_SSE_KEEP_ALIVE), broker_options).await
    }

    pub(crate) async fn start_with_broker_options(
        db_path: &Path,
        sse_keep_alive: Option<Duration>,
        broker_options: BrokerOptions,
    ) -> Self {
        let flags = FlagOverrides {
            host: Some("127.0.0.1".to_owned()),
            port: Some(7337),
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        };
        let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
        Self::start_with_config(db_path, config, sse_keep_alive, broker_options, false).await
    }

    pub(crate) async fn start_with_config(
        db_path: &Path,
        config: AppConfig,
        sse_keep_alive: Option<Duration>,
        broker_options: BrokerOptions,
        with_sweeper: bool,
    ) -> Self {
        let store = SqliteStore::open(
            db_path,
            config.storage.busy_timeout_ms,
            config.storage.synchronous,
        )
        .unwrap();
        Self::start_on_addr(
            "127.0.0.1:0".parse().unwrap(),
            store,
            config,
            sse_keep_alive,
            broker_options,
            with_sweeper,
        )
        .await
    }

    pub(crate) async fn start_on_addr(
        bind_addr: SocketAddr,
        store: SqliteStore,
        config: AppConfig,
        sse_keep_alive: Option<Duration>,
        mut broker_options: BrokerOptions,
        with_sweeper: bool,
    ) -> Self {
        let listener = TcpListener::bind(bind_addr).await.unwrap();
        let addr = listener.local_addr().unwrap();
        if broker_options.wake_endpoint.is_none() {
            broker_options =
                broker_options.with_wake_endpoint(WakeEndpoint::from_socket_addr(addr));
        }
        let broker = BrokerService::with_options(Box::new(store), broker_options);
        let server_broker = broker.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn(async move {
            let shutdown = async {
                let _ = shutdown_rx.await;
            };
            if with_sweeper {
                serve_with_unread_alert_sweeper(
                    listener,
                    server_broker,
                    &config,
                    sse_keep_alive,
                    shutdown,
                )
                .await
                .unwrap();
            } else {
                serve_with_sse_keep_alive(
                    listener,
                    server_broker,
                    &config,
                    sse_keep_alive,
                    shutdown,
                )
                .await
                .unwrap();
            }
        });

        Self {
            addr,
            base_url: format!("http://{addr}"),
            broker,
            shutdown_tx: Some(shutdown_tx),
            handle,
        }
    }

    pub(crate) async fn drain_wake_tasks(&self) {
        self.broker.drain_wake_tasks().await;
    }

    pub(crate) async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
    }
}

/// Wrapper around [`TestServer`] that binds a specific [`SocketAddr`] (allowing port reuse across
/// restarts) and waits for `/healthz` readiness before returning.
pub(crate) struct RestartableBroker {
    pub(crate) addr: SocketAddr,
    pub(crate) broker: BrokerService,
    server: TestServer,
}

impl RestartableBroker {
    pub(crate) async fn start_in_memory() -> Self {
        Self::start_with_store(
            "127.0.0.1:0".parse().unwrap(),
            SqliteStore::open_in_memory().unwrap(),
            None,
        )
        .await
    }

    pub(crate) async fn start_on(addr: SocketAddr, db_path: &Path) -> Self {
        let flags = FlagOverrides {
            host: Some(addr.ip().to_string()),
            port: Some(if addr.port() == 0 { 7337 } else { addr.port() }),
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        };
        let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
        let store = SqliteStore::open(
            db_path,
            config.storage.busy_timeout_ms,
            config.storage.synchronous,
        )
        .unwrap();
        Self::start_with_store(addr, store, Some(config)).await
    }

    async fn start_with_store(
        addr: SocketAddr,
        store: SqliteStore,
        config_override: Option<AppConfig>,
    ) -> Self {
        let config = config_override.unwrap_or_else(|| {
            let flags = FlagOverrides {
                host: Some(addr.ip().to_string()),
                port: Some(if addr.port() == 0 { 7337 } else { addr.port() }),
                ..FlagOverrides::default()
            };
            load_config(None, &BTreeMap::new(), &flags).unwrap().config
        });
        let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_messages_config(config.messages.clone())
            .with_timing_dir(None);
        let server = TestServer::start_on_addr(
            addr,
            store,
            config,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            options,
            false,
        )
        .await;
        let bound_addr = server.addr;
        let client = BrokerClient::from_socket_addr(bound_addr, Duration::from_secs(2)).unwrap();
        client
            .wait_for_healthz(Duration::from_secs(3))
            .await
            .unwrap();

        Self {
            addr: bound_addr,
            broker: server.broker.clone(),
            server,
        }
    }

    pub(crate) async fn stop(self) {
        self.server.stop().await;
    }
}
