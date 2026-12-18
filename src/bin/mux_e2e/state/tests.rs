#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use agentelegraph::core::Harness;
use serde_json::{Value, json};

use crate::cli::PeerHarness;

use super::types::{MuxPane, PaneLiveness, PeerObserved, ProcessStatus};

#[test]
fn pane_liveness_and_process_status_preserve_wire_json_contract() {
    let alive_pane = MuxPane {
        pane_id: "%0".to_owned(),
        window_name: "broker".to_owned(),
        title: "run:broker".to_owned(),
        role: "broker".to_owned(),
        pid: Some(42),
        liveness: PaneLiveness::Alive,
    };
    let alive_val = serde_json::to_value(&alive_pane).unwrap();
    assert_eq!(alive_val["alive"], true);
    assert_eq!(alive_val["dead_status"], Value::Null);
    let decoded_alive: MuxPane = serde_json::from_value(alive_val).unwrap();
    assert_eq!(decoded_alive.liveness, PaneLiveness::Alive);

    let dead_pane = MuxPane {
        liveness: PaneLiveness::Dead {
            exit_status: Some(137),
        },
        ..alive_pane
    };
    let dead_val = serde_json::to_value(&dead_pane).unwrap();
    assert_eq!(dead_val["alive"], false);
    assert_eq!(dead_val["dead_status"], 137);
    let decoded_dead: MuxPane = serde_json::from_value(dead_val).unwrap();
    assert_eq!(
        decoded_dead.liveness,
        PaneLiveness::Dead {
            exit_status: Some(137)
        }
    );

    let running = ProcessStatus::Running {
        pid: 99,
        matches_run: true,
        command: Some("agentelegraph serve".to_owned()),
    };
    let running_val = serde_json::to_value(&running).unwrap();
    assert_eq!(
        running_val,
        json!({
            "pid": 99,
            "pid_alive": true,
            "pid_matches_run": true,
            "command": "agentelegraph serve"
        })
    );
    assert_eq!(
        serde_json::from_value::<ProcessStatus>(running_val).unwrap(),
        running
    );

    let peer = PeerObserved {
        role: "peer-alpha".to_owned(),
        session_id: "run-peer-alpha".to_owned(),
        work_dir_exists: true,
        config_ready: true,
        pane: Some(PaneLiveness::Alive),
        process: ProcessStatus::Exited { pid: 55 },
        registered_in_http: true,
        listening_in_http: false,
        registered_in_sqlite: true,
    };
    let peer_val = serde_json::to_value(&peer).unwrap();
    assert_eq!(peer_val["pane_exists"], true);
    assert_eq!(peer_val["pane_alive"], true);
    assert_eq!(peer_val["pid"], 55);
    assert_eq!(peer_val["pid_alive"], false);
    assert_eq!(peer_val["pid_matches_run"], false);

    // PeerHarness wire representation matches Harness binary names and "mock".
    assert_eq!(serde_json::to_value(PeerHarness::Mock).unwrap(), "mock");
    assert_eq!(
        serde_json::to_value(PeerHarness::Live(Harness::Antigravity)).unwrap(),
        "agy"
    );
    assert_eq!(
        serde_json::from_value::<PeerHarness>(json!("claude")).unwrap(),
        PeerHarness::Live(Harness::ClaudeCode)
    );
}
