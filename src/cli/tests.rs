#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;

use super::args::{QueryViewArg, SetupClientArg};
use super::*;

#[test]
fn cli_scopes_server_overrides_per_subcommand() {
    assert!(Cli::try_parse_from(["agentelegraph", "--port", "8080"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "serve", "--port", "8080"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "status", "--port", "8080"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "sessions"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "list"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "query"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "query",
            "sessions",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "query",
            "sessions",
            "--session",
            "agy-*",
            "--conversation-id",
            "conv-*",
            "--vendor",
            "antigravity,codex",
            "--workspace",
            "*/agentelegraph",
            "--mode",
            "listen,on-demand",
            "--status",
            "listening,idle",
            "--last-seen-within",
            "5m",
            "--exclude-self",
            "--exclude-session",
            "old-1",
            "--sort",
            "last-seen-desc",
            "--limit",
            "25",
            "--verbose"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "query", "-v"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "query",
            "messages",
            "--from",
            "hank",
            "--to",
            "agnes*",
            "--thread",
            "Deploy*",
            "--state",
            "pending,delivered",
            "--status",
            "idle,stale",
            "--sender-status",
            "listening",
            "--ack-state",
            "unacked,started",
            "--ack-expired",
            "--min-age",
            "30s",
            "--max-age",
            "1h",
            "--created-after",
            "2026-01-01T00:00:00Z",
            "--created-before",
            "2026-01-02T00:00:00Z",
            "--sort",
            "age_desc",
            "--limit",
            "50",
            "--no-body",
            "--session-id",
            "hank",
            "--session-secret",
            "sec-hank",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from(["agentelegraph", "query", "threads", "--thread", "Deploy*"]).is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "query",
            "summary",
            "--group-by",
            "unread-by-recipient"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "query",
            "summary",
            "--group-by",
            "counts_by_vendor"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "query", "bogus"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "unread"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "unread",
            "--from",
            "hank",
            "--to",
            "agnes",
            "--min-age",
            "60s",
            "--no-body",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "cancel-waiter",
            "agy-main",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "peer-1",
            "hello",
            "--idempotency-key",
            "req-42",
            "--notify-if-unread-after-seconds",
            "60",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "peer-1",
            "fire-and-forget",
            "--notify-if-unread-after-seconds",
            "0"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            "--filter-conversation-id",
            "conv-*",
            "--max-recipients",
            "2"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            "--filter-mode",
            "listen,on-demand",
            "--filter-status",
            "listening,idle",
            "--max-recipients",
            "2"
        ])
        .is_ok()
    );
    for flag in ["--exclude-session", "--exclude-sessions"] {
        let parsed = Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            flag,
            "a,b",
            "--max-recipients",
            "2",
        ])
        .unwrap();
        let Some(Command::Send(send_cmd)) = parsed.command else {
            panic!("expected send command");
        };
        assert_eq!(send_cmd.exclude_sessions, vec!["a", "b"]);
    }
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            "--filter-mode",
            "invalid",
            "--max-recipients",
            "2"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            "--filter-status",
            "offline",
            "--max-recipients",
            "2"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from(["agentelegraph", "cancel-waiter", "--all", "--port", "8080"]).is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "cancel-waiter"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "cancel-waiter", "agy-main", "--all"]).is_err());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "setup",
            "--port",
            "8080",
            "--mcp-path",
            "/custom",
            "--direct-http"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "setup",
            "--clients",
            "claude-desktop",
            "--dry-run"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "setup",
            "--clients",
            "agents-window,claude,claude-desktop,agy,codex,opencode"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--port", "8080"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "launch",
            "agy",
            "--bin",
            "/opt/wrappers/agy-env",
            "--check-broker",
            "--healthz-timeout-ms",
            "250",
            "--port",
            "8080",
            "--dry-run"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--require-broker"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "launch",
            "agy",
            "--session-title",
            "My Task"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "launch",
            "agy",
            "--healthz-timeout-ms",
            "0"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from(["agentelegraph", "launch", "agy", "--db-path", ":memory:"]).is_err()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--prompt-name"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-prompt-name"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-agentelegraph"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-register"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "launch",
            "agy",
            "--prompt-name",
            "--no-prompt-name"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-session-start"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-prompt-submit"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-post-register"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "antigravity-session-start"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "antigravity-prompt-submit"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "antigravity-post-register"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "hook", "antigravity-stop"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "peer-1",
            "hello",
            "--thread",
            "Greeting",
            "--wait-reply",
            "15",
            "--from",
            "me",
            "--secret",
            "sec",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "peer-1",
            "hello",
            "--idempotency-key",
            "req-42",
            "--notify-if-unread-after-seconds",
            "60",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "peer-1",
            "fire-and-forget",
            "--notify-if-unread-after-seconds",
            "0"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "hello",
            "--filter-conversation-id",
            "conv-*",
            "--max-recipients",
            "2"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "send",
            "--filter-vendor",
            "codex",
            "--max-recipients",
            "3",
            "--dry-run",
            "--stdin"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "wait",
            "--session",
            "me",
            "--timeout",
            "-1",
            "--secret",
            "sec",
            "--json"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "wait"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "revoke",
            "42",
            "--from",
            "me",
            "--secret",
            "sec",
            "--json"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "revoke"]).is_err());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "hook",
            "claude-pre-register",
            "--port",
            "8080"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "mcp-proxy"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "mcp-proxy",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--mcp-path",
            "/custom",
            "--reconnect-timeout-seconds",
            "15"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "mcp-proxy",
            "--reconnect-timeout-seconds",
            "0"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "preview"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "markdown"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "preview",
            "--format",
            "terminal",
            "--config",
            "/tmp/config.yaml"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "invalid"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "config", "show"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "config",
            "show",
            "--system-config",
            "/etc/agentelegraph/config.yaml",
            "--config",
            "/tmp/config.yaml",
            "--storage-backend",
            "sqlite",
            "--db-path",
            ":memory:"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "config", "check"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "config",
            "check",
            "--system-config",
            "/etc/agentelegraph/config.yaml",
            "--config",
            "/tmp/config.yaml",
            "--storage-backend",
            "datalevin"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "serve",
            "--system-config",
            "/etc/agentelegraph/config.yaml",
            "--storage-backend",
            "sqlite"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "launch",
            "agy",
            "--storage-backend",
            "sqlite"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "config", "print-default"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "config", "schema"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "session-title"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "session-title",
            "--ensure",
            "agentelegraph"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "session-title",
            "--set",
            "agy-main",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "session-title",
            "--set",
            "a",
            "--ensure",
            "b"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "push-bridge",
            "--harness",
            "antigravity-app"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "push-bridge",
            "--harness",
            "antigravity-app",
            "--port",
            "8080",
            "--poll-interval-ms",
            "250",
            "--agentapi-timeout-ms",
            "5000",
            "--once"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "push-bridge", "--harness", "unknown"]).is_err());
    assert!(
        Cli::try_parse_from(["agentelegraph", "push-bridge", "--poll-interval-ms", "5"]).is_err()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "messages",
            "--peer",
            "agnes",
            "--thread",
            "Deploy",
            "--since-id",
            "12",
            "--limit",
            "25",
            "--from",
            "hank",
            "--secret",
            "sec-hank",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "messages"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "ack",
            "42",
            "accepted",
            "--note",
            "on it",
            "--from",
            "agnes",
            "--secret",
            "sec-agnes",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "started"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "finished"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "failed"]).is_ok());
    assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "unacked"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "ack", "42"]).is_err());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "status",
            "--message",
            "42",
            "--from",
            "hank",
            "--secret",
            "sec-hank",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
    assert!(Cli::try_parse_from(["agentelegraph", "status", "--from", "hank"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "activity"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "messages",
            "--from",
            "hank",
            "--to",
            "agnes",
            "--session-id",
            "agnes",
            "--session-secret",
            "sec-agnes",
            "--state",
            "pending",
            "--no-body",
            "--sort",
            "age-desc",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "messages",
            "--peer",
            "agnes",
            "--state",
            "pending"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "agentelegraph",
            "activity",
            "--window-seconds",
            "300",
            "--waiting-only",
            "--limit",
            "25",
            "--port",
            "8080",
            "--json"
        ])
        .is_ok()
    );
}

#[test]
fn query_subcommand_defaults_to_sessions_view_and_clap_spec_is_valid() {
    use clap::CommandFactory;
    Cli::command().debug_assert();

    let cli = Cli::try_parse_from(["agentelegraph", "query", "--json"]).unwrap();
    let Some(Command::Query(args)) = cli.command else {
        panic!("expected Command::Query");
    };
    assert_eq!(args.view, QueryViewArg::Sessions);
    assert!(args.auth.json);
}

#[test]
fn top_level_serve_overrides_are_rejected_on_subcommands() {
    let bare_serve = Cli::try_parse_from(["agentelegraph", "--port", "9090"]).unwrap();
    assert!(validate_top_level_overrides(&bare_serve).is_ok());

    let explicit_serve = Cli::try_parse_from(["agentelegraph", "serve", "--port", "9090"]).unwrap();
    assert!(validate_top_level_overrides(&explicit_serve).is_ok());

    let subcommand_clean =
        Cli::try_parse_from(["agentelegraph", "status", "--port", "9090"]).unwrap();
    assert!(validate_top_level_overrides(&subcommand_clean).is_ok());

    let bad_port = Cli::try_parse_from(["agentelegraph", "--port", "9090", "status"]).unwrap();
    let err = validate_top_level_overrides(&bad_port).unwrap_err();
    assert!(err.contains("--port"), "unexpected error: {err}");

    let bad_multi = Cli::try_parse_from([
        "agentelegraph",
        "--host",
        "127.0.0.1",
        "--config",
        "/tmp/c.yaml",
        "query",
    ])
    .unwrap();
    let err = validate_top_level_overrides(&bad_multi).unwrap_err();
    assert!(err.contains("--host") && err.contains("--config"), "{err}");
}

#[test]
fn system_config_flag_is_accepted_on_client_and_daemon_subcommands() {
    for argv in [
        vec!["agentelegraph", "status", "--system-config", "/etc/a.yaml"],
        vec!["agentelegraph", "query", "--system-config", "/etc/a.yaml"],
        vec!["agentelegraph", "unread", "--system-config", "/etc/a.yaml"],
        vec![
            "agentelegraph",
            "activity",
            "--system-config",
            "/etc/a.yaml",
        ],
        vec![
            "agentelegraph",
            "mcp-proxy",
            "--system-config",
            "/etc/a.yaml",
        ],
        vec![
            "agentelegraph",
            "push-bridge",
            "--system-config",
            "/etc/a.yaml",
        ],
        vec!["agentelegraph", "setup", "--system-config", "/etc/a.yaml"],
        vec!["agentelegraph", "preview", "--system-config", "/etc/a.yaml"],
    ] {
        let parsed = Cli::try_parse_from(&argv);
        assert!(parsed.is_ok(), "failed to parse {argv:?}: {parsed:?}");
    }
}

#[test]
fn unread_defaults_to_metadata_only_with_opt_in_include_body() {
    let default_unread = Cli::try_parse_from(["agentelegraph", "unread"]).unwrap();
    let Some(Command::Unread(args)) = default_unread.command else {
        panic!("expected Command::Unread");
    };
    assert!(!args.include_body);

    let with_body = Cli::try_parse_from(["agentelegraph", "unread", "--include-body"]).unwrap();
    let Some(Command::Unread(args)) = with_body.command else {
        panic!("expected Command::Unread");
    };
    assert!(args.include_body);

    // --include-body conflicts with --no-body.
    assert!(
        Cli::try_parse_from(["agentelegraph", "unread", "--include-body", "--no-body"]).is_err()
    );
}

#[test]
fn activity_rejects_zero_limit_at_cli_parse() {
    assert!(Cli::try_parse_from(["agentelegraph", "activity", "--limit", "0"]).is_err());
    assert!(Cli::try_parse_from(["agentelegraph", "activity", "--limit", "1"]).is_ok());
}

#[test]
fn setup_clients_parses_agents_window_and_grok_desktop_alias() {
    use agentelegraph::setup::SetupClient;

    for raw in ["agents-window", "grok-desktop"] {
        let parsed =
            Cli::try_parse_from(["agentelegraph", "setup", "--clients", raw, "--direct-http"])
                .unwrap();
        let Some(Command::Setup {
            clients,
            direct_http,
            ..
        }) = parsed.command
        else {
            panic!("expected Command::Setup for --clients {raw}");
        };
        assert!(direct_http);
        let clients = clients.expect("expected explicit --clients list");
        assert_eq!(clients, vec![SetupClientArg::AgentsWindow]);
        assert_eq!(SetupClient::from(clients[0]), SetupClient::AgentsWindow);
    }

    let combined = Cli::try_parse_from([
        "agentelegraph",
        "setup",
        "--clients",
        "grok-desktop,claude-desktop",
    ])
    .unwrap();
    let Some(Command::Setup { clients, .. }) = combined.command else {
        panic!("expected Command::Setup");
    };
    let resolved: Vec<SetupClient> = clients
        .unwrap()
        .into_iter()
        .map(SetupClient::from)
        .collect();
    assert_eq!(
        resolved,
        vec![SetupClient::AgentsWindow, SetupClient::ClaudeDesktop]
    );
}

#[test]
fn query_and_messages_state_flag_accepts_queued_for_peer_kebab_and_snake_case() {
    use super::args::DeliveryStateArg;
    use agentelegraph::core::DeliveryState;

    for raw in ["queued-for-peer", "queued_for_peer"] {
        let parsed =
            Cli::try_parse_from(["agentelegraph", "query", "messages", "--state", raw]).unwrap();
        let Some(Command::Query(args)) = parsed.command else {
            panic!("expected Command::Query for --state {raw}");
        };
        assert_eq!(args.state, vec![DeliveryStateArg::QueuedForPeer]);
        assert_eq!(
            DeliveryState::from(args.state[0]),
            DeliveryState::QueuedForPeer
        );

        let parsed_msgs =
            Cli::try_parse_from(["agentelegraph", "messages", "--state", raw]).unwrap();
        let Some(Command::Messages(msg_args)) = parsed_msgs.command else {
            panic!("expected Command::Messages for --state {raw}");
        };
        assert_eq!(msg_args.state, vec![DeliveryStateArg::QueuedForPeer]);
    }
}
