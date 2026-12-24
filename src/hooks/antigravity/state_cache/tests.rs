#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use crate::core::env::{ENV_CMUX_SURFACE_ID, ENV_TMUX_PANE};

use super::*;

#[test]
fn conversation_state_atomic_write_permissions_and_merge() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("antigravity");

    // 1. Initial title write creates 0o700 dir and 0o600 file atomically.
    let first = record_conversation_title(&state_dir, "conv-abc-123", "agy-main", 1_000)
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        AntigravityConversationState {
            conversation_id: ConversationId::parse("conv-abc-123").unwrap(),
            title: Some("agy-main".to_owned()),
            session_id: None,
            session_secret: None,
            mode: None,
            last_resume_token: None,
            host_runtime: None,
            app_data_dir: None,
            updated_at_ms: 1_000,
        }
    );

    // 2. Credential update preserves cached title.
    let second = record_registration_credentials(
        &state_dir,
        "conv-abc-123",
        "agy-main",
        "sec-top-secret",
        2_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!(second.title.as_deref(), Some("agy-main"));
    assert_eq!(
        second.session_id.as_ref().map(SessionId::as_str),
        Some("agy-main")
    );
    assert_eq!(
        second.session_secret.as_ref().map(SessionSecret::as_str),
        Some("sec-top-secret")
    );
    assert_eq!(second.updated_at_ms, 2_000);

    // 3. Subsequent title rename preserves cached session_id and session_secret.
    let third = record_conversation_title(&state_dir, "conv-abc-123", "agy-renamed", 3_000)
        .unwrap()
        .unwrap();
    assert_eq!(third.title.as_deref(), Some("agy-renamed"));
    assert_eq!(
        third.session_id.as_ref().map(SessionId::as_str),
        Some("agy-main")
    );
    assert_eq!(
        third.session_secret.as_ref().map(SessionSecret::as_str),
        Some("sec-top-secret")
    );
    assert_eq!(third.updated_at_ms, 3_000);

    // No temporary files remain after atomic rename.
    let json_entries: Vec<String> = std::fs::read_dir(&state_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(json_entries, vec!["conv-abc-123.json".to_owned()]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(state_dir.join("conv-abc-123.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    // Unsafe characters in conversation_id are sanitized with a deterministic hash suffix inside state_dir.
    let sanitized_path = conversation_state_path(&state_dir, "../conv/1:2").unwrap();
    assert_eq!(sanitized_path.parent(), Some(state_dir.as_path()));
    let sanitized_name = sanitized_path.file_name().and_then(|n| n.to_str()).unwrap();
    assert!(
        sanitized_name.starts_with("___conv_1_2-") && sanitized_name.ends_with(".json"),
        "unexpected sanitized filename: {sanitized_name}"
    );
}

#[test]
fn conversation_state_concurrent_updates_preserve_distinct_fields_under_file_lock() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let state_dir = Arc::new(dir.path().join("antigravity"));
    let barrier = Arc::new(Barrier::new(3));

    let s1 = Arc::clone(&state_dir);
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        for i in 0..20 {
            record_conversation_title(&s1, "conv-concurrent", "agy-title", 1_000 + i).unwrap();
        }
    });

    let s2 = Arc::clone(&state_dir);
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        for i in 0..20 {
            record_registration_credentials(
                &s2,
                "conv-concurrent",
                "agy-session",
                "sec-concurrent",
                2_000 + i,
            )
            .unwrap();
        }
    });

    let s3 = Arc::clone(&state_dir);
    let b3 = Arc::clone(&barrier);
    let t3 = std::thread::spawn(move || {
        b3.wait();
        for i in 0..20 {
            record_resume_token_handled(&s3, "conv-concurrent", "resume-tok-1", 3_000 + i).unwrap();
        }
    });

    t1.join().unwrap();
    t2.join().unwrap();
    t3.join().unwrap();

    let final_state = load_conversation_state(&state_dir, "conv-concurrent").unwrap();
    assert_eq!(final_state.title.as_deref(), Some("agy-title"));
    assert_eq!(
        final_state.session_id.as_ref().map(SessionId::as_str),
        Some("agy-session")
    );
    assert_eq!(
        final_state
            .session_secret
            .as_ref()
            .map(SessionSecret::as_str),
        Some("sec-concurrent")
    );
    assert_eq!(
        final_state.last_resume_token.as_deref(),
        Some("resume-tok-1")
    );
}

#[test]
fn resolve_surface_key_prefers_cmux_over_tmux_and_ignores_blank_values() {
    let both = BTreeMap::from([
        (ENV_CMUX_SURFACE_ID, "  surface:7  ".to_owned()),
        (ENV_TMUX_PANE, "%42".to_owned()),
    ]);
    assert_eq!(
        resolve_surface_key_with(|k| both.get(k).cloned()),
        Some(SurfaceKey::Cmux("surface:7".to_owned()))
    );

    let tmux_only = BTreeMap::from([
        (ENV_CMUX_SURFACE_ID, "   ".to_owned()),
        (ENV_TMUX_PANE, " %42 ".to_owned()),
    ]);
    assert_eq!(
        resolve_surface_key_with(|k| tmux_only.get(k).cloned()),
        Some(SurfaceKey::Tmux("%42".to_owned()))
    );

    let none: BTreeMap<&str, String> = BTreeMap::new();
    assert_eq!(resolve_surface_key_with(|k| none.get(k).cloned()), None);
}

#[test]
fn surface_state_persists_with_owner_only_permissions_and_scopes_by_surface_and_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("antigravity");
    let ws_a = tempfile::tempdir().unwrap();
    let ws_b = tempfile::tempdir().unwrap();
    let cmux_1 = SurfaceKey::Cmux("surface:1".to_owned());
    let tmux_1 = SurfaceKey::Tmux("%1".to_owned());

    let rec_a = record_surface_conversation_state(
        &state_dir,
        &cmux_1,
        ws_a.path(),
        "conv-a-1",
        Some("sess-a"),
        1_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!(rec_a.conversation_id, "conv-a-1");
    assert_eq!(
        rec_a.session_id.as_ref().map(SessionId::as_str),
        Some("sess-a")
    );
    assert_eq!(rec_a.surface_key, cmux_1);
    assert_eq!(
        rec_a.cwd,
        std::fs::canonicalize(ws_a.path())
            .unwrap()
            .to_string_lossy()
    );
    assert_eq!(rec_a.updated_at_ms, 1_000);

    // Same surface + same cwd loads back; different cwd in same surface does NOT match;
    // different surface in same cwd does NOT match.
    assert_eq!(
        load_surface_conversation_state(&state_dir, &cmux_1, ws_a.path()),
        Some(rec_a.clone())
    );
    assert_eq!(
        load_surface_conversation_state(&state_dir, &cmux_1, ws_b.path()),
        None
    );
    assert_eq!(
        load_surface_conversation_state(&state_dir, &tmux_1, ws_a.path()),
        None
    );

    // Updating the same conversation without a session_id preserves the previous session_id.
    let updated_same = record_surface_conversation_state(
        &state_dir,
        &cmux_1,
        ws_a.path(),
        "conv-a-1",
        None,
        2_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        updated_same.session_id.as_ref().map(SessionId::as_str),
        Some("sess-a")
    );
    assert_eq!(updated_same.updated_at_ms, 2_000);

    // Switching to a new conversation clears stale session_id when none is provided.
    let switched = record_surface_conversation_state(
        &state_dir,
        &cmux_1,
        ws_a.path(),
        "conv-a-2",
        None,
        3_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!(switched.conversation_id, "conv-a-2");
    assert_eq!(switched.session_id, None);
    assert_eq!(switched.updated_at_ms, 3_000);

    // Verify directory layout, permissions, and absence of temp files.
    let surfaces_dir = state_dir.join("surfaces");
    let entries: Vec<String> = std::fs::read_dir(&surfaces_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].starts_with("cmux_surface_1-"));
    assert!(entries[0].ends_with(".json"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&surfaces_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(surfaces_dir.join(&entries[0]))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }
}

#[test]
fn display_queue_enqueues_owner_only_and_drains_atomically_without_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("antigravity");

    assert!(!enqueue_display_card(&state_dir, "conv-q", "   ", 1_000).unwrap());
    assert!(enqueue_display_card(&state_dir, "conv-q", "card-1", 1_000).unwrap());
    assert!(enqueue_display_card(&state_dir, "conv-q", "card-2", 1_010).unwrap());

    let qdir = display_queue_dir(&state_dir, "conv-q").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&qdir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        for entry in std::fs::read_dir(&qdir).unwrap().flatten() {
            let file_mode = std::fs::metadata(entry.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }

    let drained = drain_display_cards(&state_dir, "conv-q").unwrap();
    assert_eq!(drained, "card-1\n\ncard-2");
    assert_eq!(drain_display_cards(&state_dir, "conv-q"), None);
}

#[test]
fn record_registration_credentials_clearing_stale_title_drops_mismatched_title_only() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("antigravity");

    record_conversation_title(&state_dir, "conv-rename", "old-name", 1_000).unwrap();
    record_registration_credentials(&state_dir, "conv-rename", "old-name", "sec-old", 1_050)
        .unwrap();

    // Matching name keeps cached title intact.
    let same = record_registration_credentials_clearing_stale_title(
        &state_dir,
        "conv-rename",
        "old-name",
        "sec-old-2",
        1_100,
    )
    .unwrap()
    .unwrap();
    assert_eq!(same.title.as_deref(), Some("old-name"));
    assert_eq!(
        same.session_id.as_ref().map(SessionId::as_str),
        Some("old-name")
    );
    assert_eq!(
        same.session_secret.as_ref().map(SessionSecret::as_str),
        Some("sec-old-2")
    );

    // Explicit rename clears stale title while saving new credentials.
    let renamed = record_registration_credentials_clearing_stale_title(
        &state_dir,
        "conv-rename",
        "new-name",
        "sec-new",
        1_200,
    )
    .unwrap()
    .unwrap();
    assert_eq!(renamed.title, None);
    assert_eq!(
        renamed.session_id.as_ref().map(SessionId::as_str),
        Some("new-name")
    );
    assert_eq!(
        renamed.session_secret.as_ref().map(SessionSecret::as_str),
        Some("sec-new")
    );
}

#[test]
fn conversation_and_surface_state_preserve_legacy_json_compatibility() {
    let legacy_conv_json = r#"{
        "conversation_id": "conv-legacy-1",
        "title": "agy-legacy",
        "session_id": "agy-legacy",
        "session_secret": "sec-legacy",
        "host_runtime": "cli",
        "updated_at_ms": 4200
    }"#;
    let parsed_conv: AntigravityConversationState = serde_json::from_str(legacy_conv_json).unwrap();
    assert_eq!(parsed_conv.conversation_id, "conv-legacy-1");
    assert_eq!(
        parsed_conv.session_id.as_ref().map(SessionId::as_str),
        Some("agy-legacy")
    );
    assert_eq!(
        parsed_conv
            .session_secret
            .as_ref()
            .map(SessionSecret::as_str),
        Some("sec-legacy")
    );
    let round_tripped_conv: serde_json::Value = serde_json::to_value(&parsed_conv).unwrap();
    assert_eq!(round_tripped_conv["conversation_id"], "conv-legacy-1");
    assert_eq!(round_tripped_conv["session_id"], "agy-legacy");
    assert_eq!(round_tripped_conv["session_secret"], "sec-legacy");

    // Blank optional session_id/session_secret in legacy JSON normalize cleanly to None.
    let blank_optional_json = r#"{
        "conversation_id": "conv-blank-opt",
        "session_id": "   ",
        "session_secret": "",
        "updated_at_ms": 4300
    }"#;
    let parsed_blank: AntigravityConversationState =
        serde_json::from_str(blank_optional_json).unwrap();
    assert_eq!(parsed_blank.session_id, None);
    assert_eq!(parsed_blank.session_secret, None);

    // SurfaceKey preserves exact "cmux:..." / "tmux:..." wire representation.
    let legacy_surface_json = r#"{
        "conversation_id": "conv-surf-1",
        "session_id": "agy-surf",
        "cwd": "/repo",
        "surface_key": "cmux:surface:42",
        "updated_at_ms": 5000
    }"#;
    let parsed_surface: AntigravitySurfaceState =
        serde_json::from_str(legacy_surface_json).unwrap();
    assert_eq!(
        parsed_surface.surface_key,
        SurfaceKey::Cmux("surface:42".to_owned())
    );
    let serialized_surface: serde_json::Value = serde_json::to_value(&parsed_surface).unwrap();
    assert_eq!(serialized_surface["surface_key"], "cmux:surface:42");

    let tmux_key = SurfaceKey::Tmux("%7".to_owned());
    assert_eq!(serde_json::to_string(&tmux_key).unwrap(), "\"tmux:%7\"");
    assert_eq!(
        serde_json::from_str::<SurfaceKey>("\"tmux:%7\"").unwrap(),
        tmux_key
    );
    assert!(serde_json::from_str::<SurfaceKey>("\"unknown:1\"").is_err());
    assert!(serde_json::from_str::<SurfaceKey>("\"cmux:   \"").is_err());
}

#[test]
fn detect_antigravity_host_runtime_distinguishes_cli_app_and_ide() {
    assert_eq!(
        detect_antigravity_host_runtime(Some("cli-1.5.26"), None, None, None, None),
        Some(AntigravityHostRuntime::Cli)
    );
    assert_eq!(
        detect_antigravity_host_runtime(
            None,
            Some("/Users/dev/.gemini/antigravity-cli"),
            None,
            None,
            None,
        ),
        Some(AntigravityHostRuntime::Cli)
    );
    assert_eq!(
        detect_antigravity_host_runtime(
            None,
            None,
            Some(
                "/Users/dev/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript.jsonl"
            ),
            None,
            None,
        ),
        Some(AntigravityHostRuntime::Cli)
    );
    assert_eq!(
        detect_antigravity_host_runtime(None, None, None, Some("1"), None),
        Some(AntigravityHostRuntime::Cli)
    );
    assert_eq!(
        detect_antigravity_host_runtime(
            None,
            Some("/Users/dev/.gemini/antigravity-ide"),
            None,
            None,
            None,
        ),
        Some(AntigravityHostRuntime::Ide)
    );
    assert_eq!(
        detect_antigravity_host_runtime(
            Some("1.5.26"),
            Some("/Users/dev/.gemini/antigravity"),
            None,
            None,
            None,
        ),
        Some(AntigravityHostRuntime::App)
    );
    assert_eq!(
        detect_antigravity_host_runtime(None, None, None, None, None),
        None
    );
}

#[test]
fn transcript_tail_and_step_dedupe_suppress_non_user_wakeups_and_allow_new_user_turns() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("antigravity");
    let transcript = dir.path().join("transcript.jsonl");

    // 1. Fresh USER_INPUT step 0 -> not a non-user wakeup; first call proceeds, repeat deduplicates.
    crate::util::fs::write_atomic(
        &transcript,
        b"{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
    )
    .unwrap();
    let tail0 = inspect_transcript_tail(&transcript).unwrap();
    assert_eq!(tail0.last_step_index, 0);
    assert_eq!(tail0.last_non_sdk_type.as_deref(), Some("USER_INPUT"));
    assert_eq!(tail0.last_user_step_index, Some(0));
    assert!(!is_non_user_wakeup(&tail0, Some(1)));

    // SessionStart before transcript flush (user_step_index = None) followed by PreInvocation (Some(0)).
    assert!(!is_duplicate_pre_invocation_with_step_and_record(
        &state_dir,
        "conv-wake",
        "/agentelegraph register",
        None,
        1_000,
    ));
    assert!(is_duplicate_pre_invocation_with_step_and_record(
        &state_dir,
        "conv-wake",
        "/agentelegraph register",
        Some(0),
        1_050,
    ));
    // Even 15 minutes later (> 60s window), same user_step_index = 0 still deduplicates.
    assert!(is_duplicate_pre_invocation_with_step_and_record(
        &state_dir,
        "conv-wake",
        "/agentelegraph register",
        Some(0),
        1_000_000,
    ));

    // 2. After PLANNER_RESPONSE (step 5), a timer or task wakeup at initialNumSteps=6 is detected.
    crate::util::fs::write_atomic(
        &transcript,
        concat!(
            "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
            "{\"step_index\":1,\"source\":\"SYSTEM_SDK\",\"type\":\"SYSTEM_MESSAGE\"}\n",
            "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let tail5 = inspect_transcript_tail(&transcript).unwrap();
    assert_eq!(tail5.last_step_index, 5);
    assert_eq!(tail5.last_non_sdk_type.as_deref(), Some("PLANNER_RESPONSE"));
    assert_eq!(tail5.last_user_step_index, Some(0));
    assert!(is_non_user_wakeup(&tail5, Some(6)));

    // 3. A brand-new USER_INPUT at step 10 (even within 5s, with identical prompt) proceeds!
    crate::util::fs::write_atomic(
        &transcript,
        concat!(
            "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
            "{\"step_index\":10,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
            "{\"step_index\":11,\"source\":\"SYSTEM_SDK\",\"type\":\"SYSTEM_MESSAGE\"}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let tail10 = inspect_transcript_tail(&transcript).unwrap();
    assert_eq!(tail10.last_non_sdk_type.as_deref(), Some("USER_INPUT"));
    assert_eq!(tail10.last_user_step_index, Some(10));
    assert!(!is_non_user_wakeup(&tail10, Some(12)));
    assert!(!is_duplicate_pre_invocation_with_step_and_record(
        &state_dir,
        "conv-wake",
        "/agentelegraph register",
        Some(10),
        2_000,
    ));
}

#[test]
fn surface_key_maps_to_safe_pane_metadata_entries() {
    let cmux = SurfaceKey::Cmux("surface:42".to_owned());
    assert_eq!(cmux.metadata_entry(), ("cmux_pane", "surface:42"));
    assert_eq!(
        cmux.to_metadata(),
        BTreeMap::from([("cmux_pane".to_owned(), "surface:42".to_owned())])
    );

    let tmux = SurfaceKey::Tmux("%7".to_owned());
    assert_eq!(tmux.metadata_entry(), ("tmux_pane", "%7"));
    assert_eq!(
        tmux.to_metadata(),
        BTreeMap::from([("tmux_pane".to_owned(), "%7".to_owned())])
    );
}
