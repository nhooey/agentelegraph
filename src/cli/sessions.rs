use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::protocol::http::SessionSummaryDto;

pub async fn run(config_path: Option<&Path>, flags: &FlagOverrides, json_output: bool) -> ExitCode {
    let effective = match load_from_environment(config_path, flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.sessions().await {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("{err}");
            if err.is_connectivity_error() {
                eprintln!(
                    "hint: start the broker with `agentelegraph serve` (or pass --host/--port)"
                );
            }
            return ExitCode::FAILURE;
        }
    };

    let success = resp.is_success();
    match (json_output, &resp.body) {
        (true, Ok(payload)) => match serde_json::to_string_pretty(payload) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("sessions error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("sessions error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            println!("{}", format_sessions_table(&payload.sessions));
        }
        (false, Err(api_err)) => {
            eprintln!(
                "sessions error (HTTP {}): {}",
                resp.status_code, api_err.error
            );
        }
    }

    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn format_sessions_table(sessions: &[SessionSummaryDto]) -> String {
    if sessions.is_empty() {
        return "No active sessions.".to_owned();
    }

    let rows: Vec<[String; 5]> = sessions
        .iter()
        .map(|s| {
            let description = s
                .description
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .unwrap_or("-");
            [
                s.session_id.as_str().to_owned(),
                s.vendor.clone(),
                s.unread_count.to_string(),
                s.workspace.clone(),
                description.to_owned(),
            ]
        })
        .collect();

    let headers = ["SESSION", "VENDOR", "UNREAD", "WORKSPACE", "DESCRIPTION"];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    let format_row = |cells: &[&str; 5]| -> String {
        format!(
            "{:<w0$}  {:<w1$}  {:>w2$}  {:<w3$}  {}",
            cells[0],
            cells[1],
            cells[2],
            cells[3],
            cells[4],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
        )
        .trim_end()
        .to_owned()
    };

    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(format_row(&headers));
    for row in &rows {
        let refs = [
            row[0].as_str(),
            row[1].as_str(),
            row[2].as_str(),
            row[3].as_str(),
            row[4].as_str(),
        ];
        lines.push(format_row(&refs));
    }
    lines.join("\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use agentelegraph::core::{SessionId, TimestampMs};

    use super::*;

    #[test]
    fn format_sessions_table_renders_empty_and_populated_rows() {
        assert_eq!(format_sessions_table(&[]), "No active sessions.");
        let rows = vec![
            SessionSummaryDto {
                session_id: SessionId::parse("agy-main").unwrap(),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("broker work".to_owned()),
                mode: None,
                status: None,
                unread_count: 2,
                last_seen_at: TimestampMs::new(1000).unwrap(),
                expires_at: TimestampMs::new(2000).unwrap(),
            },
            SessionSummaryDto {
                session_id: SessionId::parse("claude-review").unwrap(),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                mode: None,
                status: None,
                unread_count: 0,
                last_seen_at: TimestampMs::new(1000).unwrap(),
                expires_at: TimestampMs::new(2000).unwrap(),
            },
        ];
        let table = format_sessions_table(&rows);
        assert!(table.contains("SESSION"));
        assert!(table.contains("agy-main"));
        assert!(table.contains("antigravity"));
        assert!(table.contains("claude-review"));
        assert!(table.contains("broker work"));
    }
}
