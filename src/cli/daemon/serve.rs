use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use agentelegraph::broker::{
    BrokerOptions, BrokerService, WakeEndpoint, resolve_static_identities,
};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::hooks::antigravity::{detect_agy_version, is_user_markdown_safe};
use agentelegraph::server::{
    DEFAULT_SSE_KEEP_ALIVE, resolve_admin_token, serve_with_unread_alert_sweeper,
};
use agentelegraph::storage::sqlite::SqliteStore;

use crate::cli::ServeOverrides;

pub async fn run(overrides: &ServeOverrides) -> ExitCode {
    let flags = FlagOverrides::from(overrides);
    match run_server(overrides.config.as_deref(), &flags).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("agentelegraph error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_server(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
) -> Result<(), Box<dyn std::error::Error>> {
    let effective = load_from_environment(config_path, flags)?;
    let config = effective.config;

    let filter = EnvFilter::try_new(config.logging.level.as_str())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let _ = resolve_admin_token(&config.server, home.as_deref())?;
    let static_identities =
        resolve_static_identities(&config.sessions.identities, home.as_deref())?;
    let static_identity_count = static_identities.len();
    let db_path = config.resolved_db_path(home.as_deref());
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )?
    .with_protected_sessions(static_identities.keys().cloned().collect());
    let agy_version = detect_agy_version();
    let antigravity_user_markdown_safe = is_user_markdown_safe(agy_version.as_deref());

    let bind_addr = config.bind_addr()?;
    let listener = TcpListener::bind(bind_addr).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::AddrInUse {
            std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!(
                    "address {bind_addr} is already in use; a broker may already be running (pass --port to override)"
                ),
            )
        } else {
            err
        }
    })?;
    let local_addr = listener.local_addr()?;

    let broker = BrokerService::with_options(
        Box::new(store),
        BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_messages_config(config.messages.clone())
            .with_antigravity_user_markdown_safe(antigravity_user_markdown_safe)
            .with_static_identities(static_identities)
            .with_policy(config.policy.clone())
            .with_wake_endpoint(WakeEndpoint::from_socket_addr(local_addr)),
    );
    tracing::info!(
        addr = %local_addr,
        mcp_path = %config.server.mcp_path,
        db_path = %db_path.display(),
        static_identities = static_identity_count,
        policy_enforce = config.policy.enforce,
        policy_grants = config.policy.grants.len(),
        default_unread_alert_after_seconds = config.messages.default_unread_alert_after_seconds,
        unread_alert_poll_interval_ms = config.messages.unread_alert_poll_interval_ms,
        agy_version = agy_version.as_deref().unwrap_or("unknown"),
        antigravity_user_markdown_safe,
        "agentelegraph broker listening"
    );

    serve_with_unread_alert_sweeper(
        listener,
        broker,
        &config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        shutdown_signal(),
    )
    .await?;
    tracing::info!("agentelegraph broker stopped");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
