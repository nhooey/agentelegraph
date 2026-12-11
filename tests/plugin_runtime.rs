//! Integration tests for `SupervisedPluginClient` and `OneShotPluginClient` using a
//! lightweight POSIX `/bin/sh` mock plugin fixture (no external language runtimes required).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agentelegraph::core::{DomainError, SessionId};
use agentelegraph::plugins::{
    HealthStatus, OneShotPluginClient, PLUGIN_STDERR_TARGET, PluginError, PluginProcessConfig,
    RestartPolicy, StartupPolicy, SupervisedPluginClient,
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MOCK_PLUGIN_SCRIPT: &str = r#"#!/bin/sh
set -u

if [ "${MOCK_TRAP_IGNORE_TERM:-0}" = "1" ]; then
  trap '' TERM
elif [ -n "${MOCK_SIGNAL_FILE:-}" ]; then
  trap '[ -n "${sleep_pid:-}" ] && kill "$sleep_pid" 2>/dev/null || true; printf "sigterm\n" > "$MOCK_SIGNAL_FILE"; exit 0' TERM
fi

while IFS= read -r line; do
  [ -z "$line" ] && continue

  q='"'
  rest=${line#*"${q}id${q}:"}
  id=${rest%%,*}
  id=${id%%"}"*}

  mrest=${line#*"${q}method${q}:${q}"}
  method=${mrest%%"${q}"*}

  case "$method" in
    initialize)
      if [ -n "${MOCK_INIT_LOG:-}" ]; then
        printf '%s\n' "$line" >> "$MOCK_INIT_LOG"
      fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol_version":1,"name":"mock-sh-plugin","version":"0.1.0","capabilities":{"storage":{"revoke_message":true},"multiplexer":{"detect":true,"set_title":true}}}}\n' "$id"
      ;;
    health_check)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"status":"ok"}}\n' "$id"
      ;;
    echo)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"pid":%s,"custom_env":"%s","has_home":%s}}\n' \
        "$id" "$$" "${MOCK_CUSTOM_ENV:-}" "${HOME:+true}"
      ;;
    emit_stderr)
      printf 'mock plugin diagnostic 1\n' >&2
      printf 'mock plugin diagnostic 2\n' >&2
      printf '{"jsonrpc":"2.0","id":%s,"result":{"logged":true}}\n' "$id"
      ;;
    domain_error)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32010,"message":"target session peer-missing is not registered","data":{"kind":"domain","variant":"UnknownTargetSession","target":"peer-missing"}}}\n' "$id"
      ;;
    storage_error)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32020,"message":"database is locked","data":{"kind":"storage","retryable":true,"message":"database is locked"}}}\n' "$id"
      ;;
    multiplexer_error)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32030,"message":"cmux binary not found","data":{"kind":"multiplexer","retryable":false,"message":"cmux binary not found"}}}\n' "$id"
      ;;
    plugin_error)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32040,"message":"invalid option: sync_workspace","data":{"kind":"plugin","retryable":false,"message":"invalid option: sync_workspace","code":"INVALID_OPTIONS"}}}\n' "$id"
      ;;
    corrupt_stdout)
      printf 'this is definitely not valid json\n'
      ;;
    wrong_id)
      printf '{"jsonrpc":"2.0","id":999999,"result":{"ok":true}}\n'
      ;;
    hang)
      sleep 30
      ;;
    crash)
      exit 42
      ;;
    shutdown)
      if [ "${MOCK_IGNORE_SHUTDOWN:-0}" = "1" ]; then
        sleep 30 &
        sleep_pid=$!
        wait "$sleep_pid"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
        exit 0
      fi
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"method not found"}}\n' "$id"
      ;;
  esac
done

if [ "${MOCK_IGNORE_SHUTDOWN:-0}" = "1" ]; then
  sleep 30 &
  sleep_pid=$!
  wait "$sleep_pid"
fi
"#;

fn write_mock_plugin(dir: &TempDir) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = dir.path().join("mock-plugin.sh");
    fs::write(&path, MOCK_PLUGIN_SCRIPT)?;
    let mut perms = fs::metadata(&path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms)?;
    Ok(path)
}

#[tokio::test]
async fn supervised_eager_options_env_and_health_check() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;
    let init_log = dir.path().join("init.log");

    let mut options = Map::new();
    options.insert(
        "db_path".to_owned(),
        Value::String("/tmp/example".to_owned()),
    );
    options.insert("sync_workspace".to_owned(), Value::Bool(false));

    let config = PluginProcessConfig::new("mock-storage", script.to_string_lossy())
        .with_domain("storage")
        .with_env("MOCK_INIT_LOG", init_log.to_string_lossy())
        .with_env("MOCK_CUSTOM_ENV", "overlay-value")
        .with_options(options)
        .with_startup(StartupPolicy::Eager);

    let client = SupervisedPluginClient::new(config).await?;
    assert!(client.pid().await.is_some());

    let init = client
        .initialize_result()
        .await
        .ok_or("expected initialize_result for eager startup")?;
    assert_eq!(init.name, "mock-sh-plugin");
    assert!(init.capabilities.supports_storage());
    assert!(init.capabilities.supports_multiplexer());

    let health = client.health_check().await?;
    assert_eq!(health.status, HealthStatus::Ok);

    let echo: Value = client.call("echo", &json!({})).await?;
    assert_eq!(echo["custom_env"], "overlay-value");
    assert_eq!(echo["has_home"], true);

    let logged = fs::read_to_string(&init_log)?;
    let init_frame: Value = serde_json::from_str(logged.trim())?;
    assert_eq!(init_frame["params"]["mode"], "long-lived");
    assert_eq!(init_frame["params"]["options"]["db_path"], "/tmp/example");
    assert_eq!(init_frame["params"]["options"]["sync_workspace"], false);

    client.shutdown().await?;
    assert!(client.pid().await.is_none());

    let after_shutdown = client.call::<Value, Value>("echo", &json!({})).await;
    assert!(matches!(after_shutdown, Err(PluginError::ShutDown { .. })));
    Ok(())
}

#[tokio::test]
async fn supervised_lazy_defers_spawn_until_first_call() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;

    let config = PluginProcessConfig::new("mock-lazy", script.to_string_lossy())
        .with_startup(StartupPolicy::Lazy);
    let client = SupervisedPluginClient::new(config).await?;

    assert!(client.pid().await.is_none());
    assert!(client.initialize_result().await.is_none());

    let health = client.health_check().await?;
    assert!(health.is_ok());
    assert!(client.pid().await.is_some());
    assert!(client.initialize_result().await.is_some());

    client.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn supervised_domain_and_structured_errors_preserve_session() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;

    let config = PluginProcessConfig::new("mock-errors", script.to_string_lossy());
    let client = SupervisedPluginClient::new(config).await?;
    let initial_pid = client.pid().await.ok_or("missing pid")?;

    let domain_res = client
        .call::<Value, Value>("domain_error", &json!({}))
        .await;
    assert!(matches!(
        domain_res,
        Err(PluginError::Domain(DomainError::UnknownTargetSession { target }))
            if target == SessionId::parse("peer-missing")?
    ));

    let storage_res = client
        .call::<Value, Value>("storage_error", &json!({}))
        .await;
    assert!(matches!(
        storage_res,
        Err(PluginError::Storage {
            retryable: true,
            ref message,
            ..
        }) if message == "database is locked"
    ));

    let mux_res = client
        .call::<Value, Value>("multiplexer_error", &json!({}))
        .await;
    assert!(matches!(
        mux_res,
        Err(PluginError::Multiplexer {
            retryable: false,
            ref message,
            ..
        }) if message == "cmux binary not found"
    ));

    let plugin_res = client
        .call::<Value, Value>("plugin_error", &json!({}))
        .await;
    assert!(matches!(
        plugin_res,
        Err(PluginError::Plugin {
            retryable: false,
            ref message,
            code: Some(ref code),
            ..
        }) if message == "invalid option: sync_workspace" && code == "INVALID_OPTIONS"
    ));

    // Application/domain errors preserve framing and must not recycle the child process.
    assert_eq!(client.pid().await, Some(initial_pid));
    client.shutdown().await?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct CapturedEvent {
    target: String,
    fields: Vec<(String, String)>,
}

struct CaptureLayer {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

struct FieldCollector(Vec<(String, String)>);

impl Visit for FieldCollector {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }
}

impl<S: tracing::Subscriber> Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut collector = FieldCollector(Vec::new());
        event.record(&mut collector);
        if let Ok(mut guard) = self.events.lock() {
            guard.push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                fields: collector.0,
            });
        }
    }
}

#[tokio::test]
async fn supervised_stderr_forwarding_logs_without_blocking_stdout() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;

    let events = Arc::new(Mutex::new(Vec::<CapturedEvent>::new()));
    let subscriber = tracing_subscriber::registry().with(CaptureLayer {
        events: Arc::clone(&events),
    });
    let _guard = tracing::subscriber::set_default(subscriber);

    let config =
        PluginProcessConfig::new("mock-stderr", script.to_string_lossy()).with_domain("storage");
    let client = SupervisedPluginClient::new(config).await?;

    let resp: Value = client.call("emit_stderr", &json!({})).await?;
    assert_eq!(resp["logged"], true);

    // Give the async stderr reader task a brief window to flush both lines to tracing.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    client.shutdown().await?;

    let recorded = events
        .lock()
        .map_err(|_| "mutex poisoned")?
        .iter()
        .filter(|e| e.target == PLUGIN_STDERR_TARGET)
        .cloned()
        .collect::<Vec<_>>();

    assert!(
        recorded.iter().any(|e| e
            .fields
            .iter()
            .any(|(k, v)| k == "plugin" && v == "mock-stderr")
            && e.fields
                .iter()
                .any(|(k, v)| k == "domain" && v == "storage")
            && e.fields
                .iter()
                .any(|(k, v)| k == "message" && v.contains("mock plugin diagnostic 1"))),
        "expected stderr diagnostic event under target {PLUGIN_STDERR_TARGET}, got {recorded:?}"
    );
    Ok(())
}

#[tokio::test]
async fn supervised_timeout_recycles_wedged_child() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;

    let config = PluginProcessConfig::new("mock-timeout", script.to_string_lossy())
        .with_timeout_ms(150)
        .with_backoff_ms(10, 50);
    let client = SupervisedPluginClient::new(config).await?;
    let pid_before = client.pid().await.ok_or("missing pid")?;

    let res = client.call::<Value, Value>("hang", &json!({})).await;
    assert!(matches!(
        res,
        Err(PluginError::Timeout {
            timeout_ms: 150,
            ..
        })
    ));

    // Subsequent call restarts a fresh child and succeeds.
    let echo: Value = client.call("echo", &json!({})).await?;
    let pid_after = client.pid().await.ok_or("missing restarted pid")?;
    assert_ne!(pid_before, pid_after);
    assert_eq!(echo["pid"], u64::from(pid_after));

    client.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn supervised_corrupt_stdout_and_wrong_id_recycle_child() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;

    let config =
        PluginProcessConfig::new("mock-corrupt", script.to_string_lossy()).with_backoff_ms(10, 50);
    let client = SupervisedPluginClient::new(config).await?;
    let pid_1 = client.pid().await.ok_or("missing pid 1")?;

    let corrupt = client
        .call::<Value, Value>("corrupt_stdout", &json!({}))
        .await;
    assert!(matches!(corrupt, Err(PluginError::Protocol { .. })));

    let _: Value = client.call("echo", &json!({})).await?;
    let pid_2 = client.pid().await.ok_or("missing pid 2")?;
    assert_ne!(pid_1, pid_2);

    let mismatch = client.call::<Value, Value>("wrong_id", &json!({})).await;
    assert!(matches!(mismatch, Err(PluginError::Protocol { .. })));

    let _: Value = client.call("echo", &json!({})).await?;
    let pid_3 = client.pid().await.ok_or("missing pid 3")?;
    assert_ne!(pid_2, pid_3);

    client.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn supervised_crash_restart_backoff_and_restart_never() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;
    let init_log = dir.path().join("init-restart.log");

    let mut options = Map::new();
    options.insert("reinit_marker".to_owned(), Value::String("kept".to_owned()));

    let config = PluginProcessConfig::new("mock-crash", script.to_string_lossy())
        .with_env("MOCK_INIT_LOG", init_log.to_string_lossy())
        .with_options(options)
        .with_restart_policy(RestartPolicy::OnFailure)
        .with_backoff_ms(60, 200);
    let client = SupervisedPluginClient::new(config).await?;
    let pid_1 = client.pid().await.ok_or("missing pid 1")?;

    let crashed = client.call::<Value, Value>("crash", &json!({})).await;
    assert!(matches!(crashed, Err(PluginError::Crashed { .. })));

    let start = Instant::now();
    let _: Value = client.call("echo", &json!({})).await?;
    assert!(
        start.elapsed().as_millis() >= 45,
        "expected bounded backoff delay before restart"
    );

    let pid_2 = client.pid().await.ok_or("missing pid 2")?;
    assert_ne!(pid_1, pid_2);

    // Verify `initialize` was re-run with the original `options` on restart.
    let lines: Vec<String> = fs::read_to_string(&init_log)?
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(lines.len(), 2);
    for line in &lines {
        let frame: Value = serde_json::from_str(line)?;
        assert_eq!(frame["params"]["options"]["reinit_marker"], "kept");
    }

    client.shutdown().await?;

    // RestartPolicy::Never refuses restart after a crash.
    let never_cfg = PluginProcessConfig::new("mock-never", script.to_string_lossy())
        .with_restart_policy(RestartPolicy::Never);
    let never_client = SupervisedPluginClient::new(never_cfg).await?;
    let first = never_client.call::<Value, Value>("crash", &json!({})).await;
    assert!(matches!(first, Err(PluginError::Crashed { .. })));
    let second = never_client.call::<Value, Value>("echo", &json!({})).await;
    assert!(matches!(second, Err(PluginError::RestartDisabled { .. })));
    Ok(())
}

#[tokio::test]
async fn supervised_shutdown_escalates_to_sigterm_and_sigkill() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;
    let signal_file = dir.path().join("signal.txt");

    // 1. Stubborn plugin ignoring `shutdown` RPC and stdin EOF receives SIGTERM.
    let term_cfg = PluginProcessConfig::new("mock-sigterm", script.to_string_lossy())
        .with_env("MOCK_IGNORE_SHUTDOWN", "1")
        .with_env("MOCK_SIGNAL_FILE", signal_file.to_string_lossy())
        .with_shutdown_timeout_ms(120);
    let term_client = SupervisedPluginClient::new(term_cfg).await?;
    let term_pid = term_client.pid().await.ok_or("missing sigterm pid")?;
    term_client.shutdown().await?;

    let signal_seen = fs::read_to_string(&signal_file)?;
    assert_eq!(signal_seen.trim(), "sigterm");
    assert!(
        !process_is_alive(term_pid),
        "expected SIGTERM-handled child {term_pid} to be exited"
    );

    // 2. Ultra-stubborn plugin ignoring SIGTERM is terminated via SIGKILL escalation.
    let kill_cfg = PluginProcessConfig::new("mock-sigkill", script.to_string_lossy())
        .with_env("MOCK_IGNORE_SHUTDOWN", "1")
        .with_env("MOCK_TRAP_IGNORE_TERM", "1")
        .with_shutdown_timeout_ms(100);
    let kill_client = SupervisedPluginClient::new(kill_cfg).await?;
    let kill_pid = kill_client.pid().await.ok_or("missing sigkill pid")?;
    kill_client.shutdown().await?;

    assert!(
        !process_is_alive(kill_pid),
        "expected SIGKILL-escalated child {kill_pid} to be exited"
    );
    Ok(())
}

#[tokio::test]
async fn one_shot_execution_options_errors_and_timeout() -> TestResult {
    let dir = TempDir::new()?;
    let script = write_mock_plugin(&dir)?;
    let init_log = dir.path().join("oneshot-init.log");

    let mut options = Map::new();
    options.insert("sync_workspace".to_owned(), Value::Bool(true));

    let config = PluginProcessConfig::new_one_shot("mock-oneshot", script.to_string_lossy())
        .with_domain("multiplexer")
        .with_env("MOCK_INIT_LOG", init_log.to_string_lossy())
        .with_env("MOCK_CUSTOM_ENV", "oneshot-env")
        .with_options(options);

    let client = OneShotPluginClient::new(config.clone());
    let (init, echo): (_, Value) = client.call_with_init("echo", &json!({})).await?;
    assert_eq!(init.name, "mock-sh-plugin");
    assert_eq!(echo["custom_env"], "oneshot-env");

    let logged = fs::read_to_string(&init_log)?;
    let init_frame: Value = serde_json::from_str(logged.trim())?;
    assert_eq!(init_frame["params"]["mode"], "one-shot");
    assert_eq!(init_frame["params"]["options"]["sync_workspace"], true);

    // Structured domain error round-trip in one-shot mode.
    let domain_res = client
        .call::<Value, Value>("domain_error", &json!({}))
        .await;
    assert!(matches!(
        domain_res,
        Err(PluginError::Domain(DomainError::UnknownTargetSession { target }))
            if target == SessionId::parse("peer-missing")?
    ));

    // Tight timeout aborts and reaps a hanging one-shot child.
    let fast_timeout = OneShotPluginClient::new(config.with_timeout_ms(120));
    let timed_out = fast_timeout.call::<Value, Value>("hang", &json!({})).await;
    assert!(matches!(
        timed_out,
        Err(PluginError::Timeout {
            timeout_ms: 120,
            ..
        })
    ));
    Ok(())
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(rpid) = rustix::process::Pid::from_raw(raw) else {
        return false;
    };
    rustix::process::test_kill_process(rpid).is_ok()
}
