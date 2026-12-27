#![allow(dead_code)]

use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use agentelegraph::client::mcp::McpHttpClient as SharedMcpHttpClient;

pub(crate) use crate::common::{TestServer, localhost_http_client};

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
