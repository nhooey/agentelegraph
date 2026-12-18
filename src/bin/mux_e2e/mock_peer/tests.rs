#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::json;

use super::*;

#[test]
fn validate_tool_definitions_detects_missing_tools() {
    let complete: Vec<McpToolDefinitionDto> = EXPECTED_MCP_TOOLS
        .iter()
        .map(|name| McpToolDefinitionDto {
            name: (*name).to_owned(),
            description: Some(format!("desc for {name}")),
            input_schema: Some(ToolInputSchemaDto {
                schema_type: Some("object".to_owned()),
            }),
        })
        .collect();
    let res = validate_tool_definitions(&complete);
    assert!(res.ok);
    assert!(res.missing.is_empty());
    assert!(res.error.is_none());

    let incomplete: Vec<McpToolDefinitionDto> = complete
        .into_iter()
        .filter(|t| t.name != "revoke_message")
        .collect();
    let res2 = validate_tool_definitions(&incomplete);
    assert!(!res2.ok);
    assert_eq!(res2.missing, vec!["revoke_message"]);
    assert!(res2.error.unwrap().contains("revoke_message"));
}

#[test]
fn typed_mcp_dtos_deserialize_expected_broker_payloads() {
    let tools = extract_tools_list(json!({
        "tools": [{
            "name": "register",
            "description": "Register session",
            "inputSchema": { "type": "object" }
        }]
    }))
    .unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "register");

    let reg: RegisterToolResultDto = serde_json::from_value(json!({
        "session_secret": "sec-1",
        "created": true,
        "active_peers": [{ "session_id": "peer-a" }]
    }))
    .unwrap();
    assert_eq!(reg.session_secret.as_deref(), Some("sec-1"));
    assert!(reg.created);
    assert_eq!(reg.active_peers[0].session_id.as_deref(), Some("peer-a"));

    let wait: WaitForMessageToolResultDto = serde_json::from_value(json!({
        "cancelled": false,
        "timed_out": false,
        "messages": [{ "id": 7, "from_session": "peer-a", "body": "PING" }]
    }))
    .unwrap();
    assert_eq!(
        format_received_lines_with_prefix("RECV", &wait.messages),
        vec!["[RECV] id=7 from=peer-a body=PING"]
    );
}

#[test]
fn parse_peer_command_and_revoke_resolution() {
    assert_eq!(
        parse_peer_command("wait 30 tag-1"),
        PeerCommand::Wait {
            timeout_arg: "30".to_owned(),
            tag: "tag-1".to_owned()
        }
    );
    assert_eq!(
        parse_peer_command("bg-wait 45 park-1"),
        PeerCommand::BgWait {
            timeout_arg: "45".to_owned(),
            tag: "park-1".to_owned()
        }
    );
    assert_eq!(
        parse_peer_command("send peer-b hello world"),
        PeerCommand::Send {
            target: "peer-b".to_owned(),
            body: "hello world".to_owned()
        }
    );
    assert_eq!(
        parse_peer_command("send-sync peer-b 20 SYNC_PING nonce-1"),
        PeerCommand::SendSync {
            target: "peer-b".to_owned(),
            wait_reply_seconds: 20,
            body: "SYNC_PING nonce-1".to_owned()
        }
    );
    assert!(matches!(
        parse_peer_command("send-sync peer-b 0 body"),
        PeerCommand::Error(_)
    ));
    assert!(matches!(
        parse_peer_command("send-sync peer-b abc body"),
        PeerCommand::Error(_)
    ));
    assert_eq!(
        parse_peer_command("revoke last"),
        PeerCommand::Revoke {
            arg: "last".to_owned()
        }
    );
    assert_eq!(resolve_revoke_message_id("last", Some(42)), Some(42));
    assert_eq!(resolve_revoke_message_id("17", Some(42)), Some(17));
    assert_eq!(resolve_revoke_message_id("not-a-number", Some(42)), None);
}
