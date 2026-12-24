#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use agentelegraph::broker::{BrokerOptions, BrokerService, Clock, WakeEndpoint};
use agentelegraph::client::mcp::McpHttpClient as SharedMcpHttpClient;
use agentelegraph::config::{FlagOverrides, load_config, load_shipped_defaults};
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
use agentelegraph::storage::sqlite::SqliteStore;

pub(crate) struct TestServer {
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
        config: agentelegraph::config::AppConfig,
        sse_keep_alive: Option<Duration>,
        broker_options: BrokerOptions,
    ) -> Self {
        let store = SqliteStore::open_in_memory().unwrap();
        Self::start_with_store(store, config, sse_keep_alive, broker_options).await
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
        let effective = load_config(None, &BTreeMap::new(), &flags).unwrap();
        let config = effective.config;
        let store = SqliteStore::open(
            db_path,
            config.storage.busy_timeout_ms,
            config.storage.synchronous,
        )
        .unwrap();
        Self::start_with_store(store, config, sse_keep_alive, broker_options).await
    }

    async fn start_with_store(
        store: SqliteStore,
        config: agentelegraph::config::AppConfig,
        sse_keep_alive: Option<Duration>,
        mut broker_options: BrokerOptions,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        if broker_options.wake_endpoint.is_none() {
            broker_options =
                broker_options.with_wake_endpoint(WakeEndpoint::from_socket_addr(addr));
        }
        let broker = BrokerService::with_options(Box::new(store), broker_options);
        let server_broker = broker.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn(async move {
            serve_with_sse_keep_alive(listener, server_broker, &config, sse_keep_alive, async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
        });

        Self {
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
        let _ = tokio::time::timeout(Duration::from_secs(2), self.handle).await;
    }
}

pub(crate) fn localhost_http_client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

/// Thin panic-on-error test wrapper around [`agentelegraph::client::mcp::McpHttpClient`].
#[derive(Clone)]
pub(crate) struct McpHttpClient {
    inner: SharedMcpHttpClient,
}

impl McpHttpClient {
    pub(crate) async fn connect(base_url: &str, client_name: &str) -> Self {
        let mcp_url = format!("{base_url}/mcp");
        let (inner, init_result) = SharedMcpHttpClient::connect(mcp_url, client_name)
            .await
            .unwrap();
        assert!(
            inner.session_id().is_some(),
            "server must return Mcp-Session-Id header"
        );
        assert_eq!(init_result["serverInfo"]["name"], "agentelegraph");
        assert!(
            init_result["capabilities"]["experimental"]["claude/channel"].is_object(),
            "server must advertise claude/channel capability"
        );
        Self { inner }
    }

    pub(crate) fn mcp_url(&self) -> &str {
        self.inner.mcp_url()
    }

    pub(crate) fn set_mcp_url(&mut self, mcp_url: impl Into<String>) {
        self.inner.set_mcp_url(mcp_url);
    }

    pub(crate) fn session_id(&self) -> &str {
        self.inner
            .session_id()
            .expect("initialized MCP client must have a session_id")
    }

    pub(crate) fn http_client(&self) -> &Client {
        self.inner.http_client()
    }

    pub(crate) fn next_request_id(&mut self) -> u64 {
        self.inner.next_request_id()
    }

    pub(crate) async fn list_tools(&mut self) -> Value {
        self.inner.list_tools().await.unwrap()
    }

    pub(crate) async fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.inner.call_tool_raw(name, arguments).await.unwrap()
    }

    pub(crate) async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.inner.call_tool(name, arguments).await.unwrap()
    }

    pub(crate) async fn send_cancelled(&self, request_id: u64, reason: &str) {
        self.inner.send_cancelled(request_id, reason).await.unwrap();
    }

    pub(crate) async fn delete_session(&self) -> reqwest::StatusCode {
        self.inner.delete_session().await.unwrap()
    }

    pub(crate) async fn open_sse_stream(&self) -> reqwest::Response {
        self.inner.open_sse_stream().await.unwrap()
    }

    pub(crate) async fn post_tool_call_stream(
        &self,
        request_id: u64,
        name: &str,
        arguments: Value,
    ) -> reqwest::Response {
        self.inner
            .post_tool_call_stream(request_id, name, arguments)
            .await
            .unwrap()
    }

    pub(crate) async fn wait_for_session_status(
        &mut self,
        session_id: &str,
        status: &str,
        expected_present: bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let listed = self
                .call_tool(
                    "query",
                    json!({
                        "view": "sessions",
                        "session_id": session_id,
                        "status": [status]
                    }),
                )
                .await;
            let present = !listed["items"].as_array().unwrap().is_empty();
            if present == expected_present {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for session {session_id} status={status} present={expected_present}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
