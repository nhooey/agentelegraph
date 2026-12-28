use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use agentelegraph::broker::{
    BrokerOptions, BrokerService, WakeEndpoint, resolve_federation_config,
    resolve_static_identities,
};
use agentelegraph::config::{
    AppConfig, FlagOverrides, StorageBackendConfig, load_from_environment,
};
use agentelegraph::core::SessionId;
use agentelegraph::hooks::antigravity::{detect_agy_version, is_user_markdown_safe};
use agentelegraph::server::{
    DEFAULT_SSE_KEEP_ALIVE, federation_forwarder_task, resolve_admin_token,
    serve_with_background_tasks, unread_alert_sweeper_task,
};
use agentelegraph::storage::BrokerStore;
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

struct OpenedStorage {
    store: Box<dyn BrokerStore>,
    backend_alias: String,
    db_path: PathBuf,
}

fn open_configured_store(
    config: &AppConfig,
    home: Option<&Path>,
    protected_sessions: BTreeSet<SessionId>,
) -> Result<OpenedStorage, Box<dyn std::error::Error>> {
    let backend_alias = config.plugins.storage.backend.clone();
    let backend = config
        .plugins
        .storage
        .backends
        .get(&backend_alias)
        .ok_or_else(|| {
            format!(
                "active storage backend `{backend_alias}` is not defined in `plugins.storage.backends`"
            )
        })?;

    match backend {
        StorageBackendConfig::Sqlite { options } => {
            let db_path = options.resolved_db_path(home);
            let store = SqliteStore::open(&db_path, options.busy_timeout_ms, options.synchronous)?
                .with_protected_sessions(protected_sessions);
            Ok(OpenedStorage {
                store: Box::new(store),
                backend_alias,
                db_path,
            })
        }
        StorageBackendConfig::External(ext) => Err(format!(
            "storage backend `{backend_alias}` uses `kind: external` (command `{}`), which is not yet supported by `agentelegraph serve`; select a `kind: sqlite` backend via `plugins.storage.backend` or `--storage-backend`",
            ext.command
        )
        .into()),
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

    for warning in &effective.warnings {
        tracing::warn!(
            legacy_key = %warning.legacy_key,
            canonical_key = %warning.canonical_key,
            source = %warning.source,
            "{warning}"
        );
    }

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let _ = resolve_admin_token(&config.server, home.as_deref())?;
    let static_identities =
        resolve_static_identities(&config.sessions.identities, home.as_deref())?;
    let static_identity_count = static_identities.len();
    let federation = resolve_federation_config(&config.node, &config.federation, home.as_deref())?;
    let federation_node = federation
        .as_ref()
        .map(|cfg| cfg.local_node.as_str().to_owned());
    let federation_peers = federation.as_ref().map_or(0, |cfg| cfg.peers.len());
    let opened = open_configured_store(
        &config,
        home.as_deref(),
        static_identities.keys().cloned().collect(),
    )?;
    let agy_version = detect_agy_version();
    let antigravity_user_markdown_safe = is_user_markdown_safe(agy_version.as_deref());

    let bind_addr = config.bind_addr()?;
    if bind_addr.ip().is_unspecified() {
        tracing::warn!(
            addr = %bind_addr,
            "binding to wildcard address `{}`; the broker will be reachable on all network interfaces — prefer loopback (`127.0.0.1` / `::1`) or a specific private VPN interface address",
            bind_addr.ip()
        );
    }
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

    let broker_options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
        .with_messages_config(config.messages.clone())
        .with_antigravity_user_markdown_safe(antigravity_user_markdown_safe)
        .with_static_identities(static_identities)
        .with_policy(config.policy.clone())
        .with_wake_endpoint(WakeEndpoint::from_socket_addr(local_addr));
    let broker_options = match federation {
        Some(resolved) => broker_options.with_federation(resolved),
        None => broker_options,
    };
    let broker = BrokerService::with_options(opened.store, broker_options);
    tracing::info!(
        addr = %local_addr,
        mcp_path = %config.server.mcp_path,
        storage_backend = %opened.backend_alias,
        db_path = %opened.db_path.display(),
        static_identities = static_identity_count,
        policy_enforce = config.policy.enforce,
        policy_grants = config.policy.grants.len(),
        federation_mode = config.federation.mode.as_str(),
        federation_node = federation_node.as_deref().unwrap_or("none"),
        federation_peers,
        default_unread_alert_after_seconds = config.messages.default_unread_alert_after_seconds,
        unread_alert_poll_interval_ms = config.messages.unread_alert_poll_interval_ms,
        agy_version = agy_version.as_deref().unwrap_or("unknown"),
        antigravity_user_markdown_safe,
        "agentelegraph broker listening"
    );

    let mut background_tasks = vec![unread_alert_sweeper_task(&broker)];
    if broker.federation().is_some() {
        background_tasks.push(federation_forwarder_task(&broker));
    }
    serve_with_background_tasks(
        listener,
        broker,
        &config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        background_tasks,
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use agentelegraph::config::load_config;

    use super::*;

    #[test]
    fn open_configured_store_dispatches_custom_sqlite_alias_and_rejects_external() {
        let dir = tempfile::tempdir().unwrap();
        let custom_db = dir.path().join("custom.sqlite3");
        let sqlite_yaml = format!(
            r#"
plugins:
  storage:
    backend: custom-sqlite
    backends:
      custom-sqlite:
        kind: sqlite
        options:
          db_path: {:?}
          busy_timeout_ms: 2500
          synchronous: normal
"#,
            custom_db.display().to_string()
        );
        let sqlite_cfg = load_config(
            Some((Path::new("user.yaml"), &sqlite_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        let opened =
            open_configured_store(&sqlite_cfg.config, Some(dir.path()), BTreeSet::new()).unwrap();
        assert_eq!(opened.backend_alias, "custom-sqlite");
        assert_eq!(opened.db_path, custom_db);
        assert!(custom_db.exists());

        let external_yaml = r#"
plugins:
  storage:
    backend: datalevin
    backends:
      datalevin:
        kind: external
        command: "agentelegraph-storage-datalevin"
"#;
        let external_cfg = load_config(
            Some((Path::new("user.yaml"), external_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        let err = open_configured_store(&external_cfg.config, Some(dir.path()), BTreeSet::new())
            .err()
            .expect("external backend should return diagnostic error");
        let msg = err.to_string();
        assert!(msg.contains("datalevin"), "err: {msg}");
        assert!(msg.contains("kind: external"), "err: {msg}");
        assert!(
            msg.contains("agentelegraph-storage-datalevin"),
            "err: {msg}"
        );
    }
}
