#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

fn explicit_prompt(name: &str, mode: RegisterMode) -> String {
    build_prompt(Some(name), NameSource::Explicit, mode)
}

fn workspace_prompt(name: &str, mode: RegisterMode) -> String {
    build_prompt(Some(name), NameSource::WorkspaceDefault, mode)
}

fn resumed_prompt(mode: RegisterMode) -> String {
    build_prompt(None, NameSource::ResumedTitle, mode)
}

#[test]
fn prompt_formatting_uses_blockquote_hint() {
    assert_eq!(
        explicit_prompt("my-agy", RegisterMode::Listen),
        "/agentelegraph register as \"my-agy\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
    );
    assert_eq!(
        workspace_prompt("my-repo", RegisterMode::OnDemand),
        "/agentelegraph register as \"my-repo\"\n> (on-demand; defaulted from workspace directory; pass --session-title \"<name>\" | --no-agentelegraph at launch, or cancel, /rename, and re-run /agentelegraph register)"
    );
    assert_eq!(
        resumed_prompt(RegisterMode::SendOnly),
        "/agentelegraph register send-only\n> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
    );
}

#[test]
fn builds_expected_commands_for_all_four_harnesses_in_listen_mode() {
    let ws = Path::new("/tmp/my-repo");
    let extra = vec!["--model".to_owned(), "fast".to_owned()];

    let agy = build_launch_spec(
        Harness::Antigravity,
        Some("my-agy"),
        ws,
        RegisterMode::Listen,
        &extra,
        None,
    );
    assert_eq!(agy.program, "agy");
    assert_eq!(
        agy.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "my-agy".to_owned()),
        ]
    );
    let expected_agy = explicit_prompt("my-agy", RegisterMode::Listen);
    assert_eq!(
        agy.args,
        ["--model", "fast", "--prompt-interactive", &expected_agy]
    );

    let (stripped, prompt) = agy.take_agy_interactive_prompt().unwrap();
    assert_eq!(stripped.args, ["--model", "fast"]);
    assert_eq!(prompt, expected_agy);

    let claude = build_launch_spec(
        Harness::ClaudeCode,
        Some("my-claude"),
        ws,
        RegisterMode::Listen,
        &extra,
        None,
    );
    assert_eq!(claude.program, "claude");
    assert_eq!(
        claude.args,
        [
            "--name",
            "my-claude",
            "--model",
            "fast",
            &explicit_prompt("my-claude", RegisterMode::Listen),
        ]
    );
    assert!(claude.take_agy_interactive_prompt().is_none());

    let opencode = build_launch_spec(Harness::OpenCode, None, ws, RegisterMode::Listen, &[], None);
    assert_eq!(opencode.program, "opencode");
    assert!(
        opencode.args.is_empty(),
        "OpenCode pre-registers via plugin across all modes; got: {:?}",
        opencode.args
    );
    assert_eq!(
        opencode.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "my-repo".to_owned()),
        ]
    );

    let codex = build_launch_spec(
        Harness::Codex,
        Some("my-codex"),
        ws,
        RegisterMode::Listen,
        &[],
        None,
    );
    assert_eq!(codex.program, "codex");
    assert_eq!(
        codex.args,
        [explicit_prompt("my-codex", RegisterMode::Listen)]
    );
}

#[test]
fn builds_non_listen_prompts_for_all_harnesses() {
    let ws = Path::new("/tmp/my-repo");
    for (mode, explicit_name) in [
        (RegisterMode::OnDemand, "peer-a"),
        (RegisterMode::SendOnly, "sender-a"),
    ] {
        for harness in Harness::ALL {
            let spec = build_launch_spec(harness, Some(explicit_name), ws, mode, &[], None);
            let ws_default = build_launch_spec(harness, None, ws, mode, &[], None);
            match harness {
                Harness::Antigravity => {
                    // Antigravity omits --prompt-interactive for on-demand/send-only when hook_pre_register is true.
                    assert!(
                        spec.args.is_empty(),
                        "expected zero-turn Antigravity launch args for {mode:?}, got: {:?}",
                        spec.args
                    );
                    assert!(
                        ws_default.args.is_empty(),
                        "expected zero-turn Antigravity launch args for {mode:?}, got: {:?}",
                        ws_default.args
                    );
                    assert_eq!(
                        spec.env,
                        vec![
                            (ENV_LAUNCH_MODE.to_owned(), mode.as_str().to_owned()),
                            (ENV_LAUNCH_NAME.to_owned(), explicit_name.to_owned()),
                        ]
                    );

                    // Opting out of pre-registration restores --prompt-interactive.
                    let inputs = resolve_launch_inputs(harness, Some(explicit_name), None, ws, &[]);
                    let final_name = inputs.initial_name.clone();
                    let legacy = build_launch_spec_from_inputs_with_options(
                        inputs,
                        final_name,
                        mode,
                        None,
                        LaunchPromptOptions {
                            pre_registration_enabled: false,
                            codex_pre_registered: false,
                        },
                    );
                    assert_eq!(
                        legacy.args,
                        [
                            "--prompt-interactive",
                            &explicit_prompt(explicit_name, mode)
                        ]
                    );
                }
                Harness::Codex => {
                    assert_eq!(
                        spec.args.last().map(String::as_str),
                        Some(explicit_prompt(explicit_name, mode).as_str())
                    );
                    assert_eq!(
                        ws_default.args.last().map(String::as_str),
                        Some(workspace_prompt("my-repo", mode).as_str())
                    );
                }
                Harness::ClaudeCode => {
                    assert_eq!(spec.args, ["--name", explicit_name]);
                    assert_eq!(ws_default.args, ["--name", "my-repo"]);
                }
                Harness::OpenCode => {
                    assert!(spec.args.is_empty());
                    assert!(ws_default.args.is_empty());
                }
            }
        }
    }
}

#[test]
fn resuming_without_explicit_name_preserves_native_title() {
    let ws = Path::new("/tmp/my-repo");
    for flag in ["--continue", "--resume", "-c", "-r", "--resume=abc123"] {
        let extra = vec![flag.to_owned()];

        let claude_listen = build_launch_spec(
            Harness::ClaudeCode,
            None,
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(
            claude_listen.args,
            [flag, &resumed_prompt(RegisterMode::Listen)]
        );
        assert_eq!(
            claude_listen.env,
            vec![(ENV_LAUNCH_MODE.to_owned(), "listen".to_owned())]
        );

        let agy_on_demand = build_launch_spec(
            Harness::Antigravity,
            None,
            ws,
            RegisterMode::OnDemand,
            &extra,
            None,
        );
        assert_eq!(agy_on_demand.args, [flag]);
        assert_eq!(
            agy_on_demand.env,
            vec![(ENV_LAUNCH_MODE.to_owned(), "on-demand".to_owned())]
        );

        let codex_send_only = build_launch_spec(
            Harness::Codex,
            None,
            ws,
            RegisterMode::SendOnly,
            &extra,
            None,
        );
        assert_eq!(
            codex_send_only.args,
            [flag, &resumed_prompt(RegisterMode::SendOnly)]
        );
    }

    // Explicit --name still overrides when resuming.
    let extra = vec!["--continue".to_owned()];
    let claude_explicit = build_launch_spec(
        Harness::ClaudeCode,
        Some("renamed-session"),
        ws,
        RegisterMode::Listen,
        &extra,
        None,
    );
    assert_eq!(
        claude_explicit.args,
        [
            "--name",
            "renamed-session",
            "--continue",
            &explicit_prompt("renamed-session", RegisterMode::Listen),
        ]
    );
    assert_eq!(
        claude_explicit.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "renamed-session".to_owned()),
        ]
    );
}

#[test]
fn bin_override_replaces_program_while_preserving_harness_flags_and_resume_behavior() {
    let ws = Path::new("/tmp/my-repo");
    let agy_bin = Path::new("/nix/store/00000000000000000000000000000000-agy-env/bin/agy-env");
    let agy = build_launch_spec(
        Harness::Antigravity,
        Some("my-agy"),
        ws,
        RegisterMode::Listen,
        &["--model".to_owned(), "fast".to_owned()],
        Some(agy_bin),
    );
    assert_eq!(
        agy.program,
        "/nix/store/00000000000000000000000000000000-agy-env/bin/agy-env"
    );
    assert_eq!(
        agy.args,
        [
            "--model",
            "fast",
            "--prompt-interactive",
            &explicit_prompt("my-agy", RegisterMode::Listen),
        ]
    );

    let claude_bin = Path::new("/opt/wrappers/claude-env");
    let claude = build_launch_spec(
        Harness::ClaudeCode,
        Some("my-claude"),
        ws,
        RegisterMode::OnDemand,
        &["--verbose".to_owned()],
        Some(claude_bin),
    );
    assert_eq!(claude.program, "/opt/wrappers/claude-env");
    assert_eq!(claude.args, ["--name", "my-claude", "--verbose"]);

    let opencode_bin = Path::new("/opt/wrappers/opencode-env");
    let opencode = build_launch_spec(
        Harness::OpenCode,
        None,
        ws,
        RegisterMode::Listen,
        &[],
        Some(opencode_bin),
    );
    assert_eq!(opencode.program, "/opt/wrappers/opencode-env");
    assert!(opencode.args.is_empty());

    // Resume flags still omit the forced session name when --bin is set.
    for flag in ["--continue", "--resume", "-c", "-r"] {
        let resumed = build_launch_spec(
            Harness::Antigravity,
            None,
            ws,
            RegisterMode::Listen,
            &[flag.to_owned()],
            Some(agy_bin),
        );
        assert_eq!(resumed.program, agy_bin.to_string_lossy());
        assert_eq!(
            resumed.args,
            [
                flag,
                "--prompt-interactive",
                &resumed_prompt(RegisterMode::Listen),
            ]
        );
    }

    // Empty --bin falls back to the harness's bare binary name.
    let empty_override = build_launch_spec(
        Harness::Codex,
        Some("my-codex"),
        ws,
        RegisterMode::Listen,
        &[],
        Some(Path::new("")),
    );
    assert_eq!(empty_override.program, "codex");
}

#[test]
fn intercepts_session_title_from_extra_args_for_all_harnesses() {
    let ws = Path::new("/tmp/my-repo");
    let expected_prompt = explicit_prompt("My Task", RegisterMode::Listen);
    let expected_prompt = expected_prompt.as_str();

    // Antigravity: space-separated and `=` forms stripped from child argv.
    for extra in [
        vec![
            "--model".to_owned(),
            "fast".to_owned(),
            "--session-title".to_owned(),
            "My Task".to_owned(),
        ],
        vec![
            "--model".to_owned(),
            "fast".to_owned(),
            "--session-title=My Task".to_owned(),
        ],
    ] {
        let agy = build_launch_spec(
            Harness::Antigravity,
            None,
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(
            agy.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
            ]
        );
        assert_eq!(
            agy.args,
            ["--model", "fast", "--prompt-interactive", expected_prompt]
        );
    }

    // Claude Code: `--session-title` stripped and emitted once as `--name`.
    let claude = build_launch_spec(
        Harness::ClaudeCode,
        None,
        ws,
        RegisterMode::Listen,
        &[
            "--session-title".to_owned(),
            "My Task".to_owned(),
            "--verbose".to_owned(),
        ],
        None,
    );
    assert_eq!(
        claude.args,
        ["--name", "My Task", "--verbose", expected_prompt]
    );
    assert_eq!(
        claude.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
        ]
    );

    // Codex: `--session-title` stripped from child argv and passed into register prompt.
    let codex = build_launch_spec(
        Harness::Codex,
        None,
        ws,
        RegisterMode::Listen,
        &["--session-title".to_owned(), "My Task".to_owned()],
        None,
    );
    assert_eq!(codex.args, [expected_prompt]);
    assert_eq!(
        codex.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
        ]
    );

    // OpenCode: `--session-title` stripped from child argv and passed via env (no redundant `--prompt`).
    let opencode = build_launch_spec(
        Harness::OpenCode,
        None,
        ws,
        RegisterMode::Listen,
        &["--session-title=My Task".to_owned()],
        None,
    );
    assert!(opencode.args.is_empty());
    assert_eq!(
        opencode.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
        ]
    );
}

#[test]
fn claude_native_name_flag_is_adopted_without_duplication() {
    let ws = Path::new("/tmp/my-repo");
    let expected_prompt = explicit_prompt("My Task", RegisterMode::Listen);
    let expected_prompt = expected_prompt.as_str();

    for extra in [
        vec![
            "--name".to_owned(),
            "My Task".to_owned(),
            "--verbose".to_owned(),
        ],
        vec!["--name=My Task".to_owned(), "--verbose".to_owned()],
    ] {
        let claude = build_launch_spec(
            Harness::ClaudeCode,
            None,
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(
            claude.args,
            ["--name", "My Task", "--verbose", expected_prompt]
        );
        assert_eq!(
            claude.args.iter().filter(|a| *a == "--name").count(),
            1,
            "Claude `--name` must be emitted exactly once"
        );
        assert_eq!(
            claude.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
            ]
        );
    }
}

#[test]
fn agy_project_flag_is_preserved_untouched() {
    let ws = Path::new("/tmp/my-repo");
    let agy = build_launch_spec(
        Harness::Antigravity,
        None,
        ws,
        RegisterMode::Listen,
        &["--project".to_owned(), "my-proj".to_owned()],
        None,
    );
    assert_eq!(
        agy.args,
        [
            "--project",
            "my-proj",
            "--prompt-interactive",
            &workspace_prompt("my-repo", RegisterMode::Listen),
        ]
    );
    assert_eq!(
        agy.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "my-repo".to_owned()),
        ]
    );
}

#[test]
fn explicit_name_takes_precedence_over_extra_args() {
    let ws = Path::new("/tmp/my-repo");

    // Explicit flag before `--` wins over `--session-title` / `--name` in `extra_args`,
    // while still stripping them from `extra_args`.
    let claude = build_launch_spec(
        Harness::ClaudeCode,
        Some("Before Dash"),
        ws,
        RegisterMode::Listen,
        &[
            "--name".to_owned(),
            "After Dash".to_owned(),
            "--session-title=Ignored".to_owned(),
        ],
        None,
    );
    assert_eq!(
        claude.args,
        [
            "--name",
            "Before Dash",
            &explicit_prompt("Before Dash", RegisterMode::Listen),
        ]
    );
}

#[test]
fn wrapper_reentry_inherits_name_and_does_not_duplicate_interactive_prompt() {
    let worktree = Path::new("/tmp/git-marshal.worktrees/add-c-flag");
    let existing_prompt = "/agentelegraph register as \"git-marshal\"";

    // Antigravity: `--prompt-interactive`, `--prompt-interactive=...`, and `-i`
    // are never duplicated, and inherited `AGENTELEGRAPH_LAUNCH_NAME` overrides cwd basename.
    for extra in [
        vec![
            "--prompt-interactive".to_owned(),
            existing_prompt.to_owned(),
        ],
        vec![format!("--prompt-interactive={existing_prompt}")],
        vec!["-i".to_owned(), existing_prompt.to_owned()],
    ] {
        let spec = build_launch_spec_with_inherited(
            Harness::Antigravity,
            None,
            Some("git-marshal"),
            worktree,
            RegisterMode::Listen,
            &extra,
            Some(Path::new("/opt/wrappers/agy-env")),
        );
        assert_eq!(spec.args, extra);
        assert_eq!(
            spec.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "git-marshal".to_owned()),
            ]
        );
    }

    // Trailing `--prompt-interactive` preserved on re-entry is still extractable by PTY proxy.
    let agy_reentry = build_launch_spec_with_inherited(
        Harness::Antigravity,
        None,
        Some("git-marshal"),
        worktree,
        RegisterMode::Listen,
        &[
            "--prompt-interactive".to_owned(),
            existing_prompt.to_owned(),
        ],
        Some(Path::new("/opt/wrappers/agy-env")),
    );
    let (stripped, extracted_prompt) = agy_reentry.take_agy_interactive_prompt().unwrap();
    assert!(stripped.args.is_empty());
    assert_eq!(extracted_prompt, existing_prompt);

    // OpenCode: `--prompt` and `--prompt=...` are never duplicated.
    for extra in [
        vec!["--prompt".to_owned(), existing_prompt.to_owned()],
        vec![format!("--prompt={existing_prompt}")],
    ] {
        let spec = build_launch_spec_with_inherited(
            Harness::OpenCode,
            None,
            Some("git-marshal"),
            worktree,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(spec.args, extra);
        assert_eq!(
            spec.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "git-marshal".to_owned()),
            ]
        );
    }

    // Explicit `--session-title` in `extra_args` still wins over inherited env name.
    let override_spec = build_launch_spec_with_inherited(
        Harness::Antigravity,
        None,
        Some("outer-name"),
        worktree,
        RegisterMode::Listen,
        &["--session-title".to_owned(), "inner-override".to_owned()],
        None,
    );
    assert_eq!(
        override_spec.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "inner-override".to_owned()),
        ]
    );
}

#[test]
fn build_launch_spec_from_inputs_applies_overridden_final_name_for_all_harnesses() {
    let ws = Path::new("/tmp/my-repo");
    let extra = vec!["--model".to_owned(), "fast".to_owned()];
    let confirmed_name = ResolvedName {
        session_name: Some("confirmed-peer".to_owned()),
        name_source: NameSource::Explicit,
    };
    let expected_prompt = explicit_prompt("confirmed-peer", RegisterMode::OnDemand);

    for harness in Harness::ALL {
        let inputs = resolve_launch_inputs(harness, None, None, ws, &extra);
        assert_eq!(
            inputs.initial_name,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
        );

        let spec = build_launch_spec_from_inputs(
            inputs,
            confirmed_name.clone(),
            RegisterMode::OnDemand,
            Some(Path::new("/opt/wrappers/custom-bin")),
        );
        assert_eq!(spec.program, "/opt/wrappers/custom-bin");
        assert_eq!(
            spec.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "on-demand".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "confirmed-peer".to_owned()),
            ]
        );
        match harness {
            Harness::Antigravity => assert_eq!(spec.args, ["--model", "fast"]),
            Harness::ClaudeCode => {
                assert_eq!(spec.args, ["--name", "confirmed-peer", "--model", "fast"])
            }
            Harness::OpenCode => {
                assert_eq!(spec.args, ["--model", "fast"]);
            }
            Harness::Codex => {
                assert_eq!(spec.args, ["--model", "fast", &expected_prompt]);
            }
        }
    }
}

#[test]
fn launch_prompt_options_control_codex_and_fallback_prompt_injection() {
    let ws = Path::new("/tmp/my-repo");
    let inputs = resolve_launch_inputs(Harness::Codex, Some("codex-peer"), None, ws, &[]);
    let name = inputs.initial_name.clone();

    // Codex pre-registered in on-demand and send-only omits startup prompt.
    for mode in [RegisterMode::OnDemand, RegisterMode::SendOnly] {
        let spec = build_launch_spec_from_inputs_with_options(
            inputs.clone(),
            name.clone(),
            mode,
            None,
            LaunchPromptOptions {
                pre_registration_enabled: true,
                codex_pre_registered: true,
            },
        );
        assert!(
            spec.args.is_empty(),
            "expected no startup prompt for pre-registered codex in {mode:?}, got {:?}",
            spec.args
        );
    }

    // Codex pre-registered in listen emits a minimal context hint (not /agentelegraph register).
    let listen_spec = build_launch_spec_from_inputs_with_options(
        inputs.clone(),
        name.clone(),
        RegisterMode::Listen,
        None,
        LaunchPromptOptions {
            pre_registration_enabled: true,
            codex_pre_registered: true,
        },
    );
    assert_eq!(listen_spec.args.len(), 1);
    assert!(listen_spec.args[0].contains("codex-peer"));
    assert!(listen_spec.args[0].contains("call `wait`"));
    assert!(!listen_spec.args[0].contains("/agentelegraph register"));

    // With pre_registration_enabled = false, OpenCode and Claude on-demand still inject prompts.
    let disabled = LaunchPromptOptions {
        pre_registration_enabled: false,
        codex_pre_registered: false,
    };
    let opencode_inputs = resolve_launch_inputs(Harness::OpenCode, Some("oc-peer"), None, ws, &[]);
    let oc_name = opencode_inputs.initial_name.clone();
    let oc_spec = build_launch_spec_from_inputs_with_options(
        opencode_inputs,
        oc_name,
        RegisterMode::Listen,
        None,
        disabled,
    );
    assert_eq!(
        oc_spec.args,
        [
            "--prompt",
            &explicit_prompt("oc-peer", RegisterMode::Listen)
        ]
    );
}

#[test]
fn build_launch_spec_from_inputs_supports_resumed_final_name_without_session_name() {
    let ws = Path::new("/tmp/my-repo");
    let extra = vec!["--continue".to_owned()];
    let inputs = resolve_launch_inputs(Harness::ClaudeCode, None, None, ws, &extra);
    assert!(inputs.is_resuming);
    assert_eq!(
        inputs.initial_name,
        ResolvedName {
            session_name: None,
            name_source: NameSource::ResumedTitle,
        }
    );

    let final_name = inputs.initial_name.clone();
    let spec = build_launch_spec_from_inputs(inputs, final_name, RegisterMode::Listen, None);
    assert_eq!(spec.program, "claude");
    assert_eq!(
        spec.env,
        vec![(ENV_LAUNCH_MODE.to_owned(), "listen".to_owned())]
    );
    assert_eq!(
        spec.args,
        ["--continue", &resumed_prompt(RegisterMode::Listen)]
    );
}

#[test]
fn take_agy_interactive_prompt_strips_all_forms_and_positions_before_double_dash() {
    let base_spec = |args: &[&str]| LaunchSpec {
        program: "agy".to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        env: vec![(ENV_LAUNCH_MODE.to_owned(), "listen".to_owned())],
        ..LaunchSpec::default()
    };

    // Non-trailing `--prompt-interactive <val>`, `--prompt-interactive=<val>`, `-i <val>`, `-i=<val>`.
    let cases: &[(&[&str], &[&str], &str)] = &[
        (
            &[
                "--prompt-interactive",
                "/agentelegraph register as \"peer\"",
                "--model",
                "fast",
            ],
            &["--model", "fast"],
            "/agentelegraph register as \"peer\"",
        ),
        (
            &[
                "--model",
                "fast",
                "--prompt-interactive=/agentelegraph register as \"peer\"",
                "--verbose",
            ],
            &["--model", "fast", "--verbose"],
            "/agentelegraph register as \"peer\"",
        ),
        (
            &[
                "-i",
                "/agentelegraph register as \"peer\"",
                "--model",
                "fast",
            ],
            &["--model", "fast"],
            "/agentelegraph register as \"peer\"",
        ),
        (
            &["--model", "fast", "-i=/agentelegraph register as \"peer\""],
            &["--model", "fast"],
            "/agentelegraph register as \"peer\"",
        ),
        // Multiple prompt flags before `--`: all stripped, last value wins.
        (
            &[
                "-i",
                "first-prompt",
                "--model",
                "fast",
                "--prompt-interactive=second-prompt",
            ],
            &["--model", "fast"],
            "second-prompt",
        ),
        // Flags after literal `--` are preserved verbatim.
        (
            &[
                "--prompt-interactive=real-prompt",
                "--",
                "-i",
                "positional-prompt",
            ],
            &["--", "-i", "positional-prompt"],
            "real-prompt",
        ),
    ];

    for &(input_args, expected_args, expected_prompt) in cases {
        let spec = base_spec(input_args);
        let (stripped, prompt) = spec
            .take_agy_interactive_prompt()
            .unwrap_or_else(|| panic!("expected prompt extraction for {input_args:?}"));
        assert_eq!(stripped.args, expected_args, "input={input_args:?}");
        assert_eq!(prompt, expected_prompt, "input={input_args:?}");
        assert!(
            stripped.take_agy_interactive_prompt().is_none(),
            "second extraction must return None for {input_args:?}"
        );
    }

    // Prompt flags only after `--`, or dangling flags without values, return None.
    for no_prompt_args in [
        &["--model", "fast"][..],
        &["--", "--prompt-interactive", "literal"][..],
        &["--model", "fast", "--prompt-interactive"][..],
        &["--model", "fast", "-i"][..],
    ] {
        assert!(
            base_spec(no_prompt_args)
                .take_agy_interactive_prompt()
                .is_none(),
            "expected None for {no_prompt_args:?}"
        );
    }
}

#[test]
fn build_direct_launch_spec_strips_bypass_and_session_title_and_sets_disable_env() {
    let agy = build_direct_launch_spec(
        Harness::Antigravity,
        &[
            "--no-agentelegraph".to_owned(),
            "--session-title".to_owned(),
            "ignored".to_owned(),
            "--model".to_owned(),
            "fast".to_owned(),
        ],
        Some(Path::new("/opt/wrappers/agy-env")),
    );
    assert_eq!(agy.program, "/opt/wrappers/agy-env");
    assert_eq!(agy.args, ["--model", "fast"]);
    assert_eq!(agy.env, vec![(ENV_DISABLE.to_owned(), "1".to_owned())]);

    // Claude's native `--name` is preserved when bypassing agentelegraph.
    let claude = build_direct_launch_spec(
        Harness::ClaudeCode,
        &[
            "--no-register".to_owned(),
            "--name".to_owned(),
            "native-claude".to_owned(),
            "--verbose".to_owned(),
        ],
        None,
    );
    assert_eq!(claude.program, "claude");
    assert_eq!(claude.args, ["--name", "native-claude", "--verbose"]);
    assert_eq!(claude.env, vec![(ENV_DISABLE.to_owned(), "1".to_owned())]);
}

#[test]
fn propagate_mux_pane_env_appends_missing_safe_keys_without_duplicating_existing() {
    let mut spec = build_launch_spec(
        Harness::Antigravity,
        Some("mux-peer"),
        Path::new("/tmp/my-repo"),
        RegisterMode::OnDemand,
        &[],
        None,
    );
    let overrides = vec![
        (ENV_CMUX_SURFACE_ID.to_owned(), "surface:9".to_owned()),
        (ENV_TMUX_PANE.to_owned(), "%2".to_owned()),
    ];
    spec.propagate_mux_pane_env(&overrides);
    spec.propagate_mux_pane_env(&[(ENV_CMUX_SURFACE_ID.to_owned(), "surface:other".to_owned())]);

    assert_eq!(
        spec.env,
        vec![
            (ENV_LAUNCH_MODE.to_owned(), "on-demand".to_owned()),
            (ENV_LAUNCH_NAME.to_owned(), "mux-peer".to_owned()),
            (ENV_CMUX_SURFACE_ID.to_owned(), "surface:9".to_owned()),
            (ENV_TMUX_PANE.to_owned(), "%2".to_owned()),
        ]
    );
}
