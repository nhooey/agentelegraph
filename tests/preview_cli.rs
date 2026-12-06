#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[test]
fn preview_cli_respects_columns_and_falls_back_to_80_when_width_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let empty_config = temp.path().join("config.yaml");
    std::fs::write(&empty_config, "{}\n").unwrap();

    let run_preview = |columns: Option<&str>| {
        let mut cmd = Command::new(bin_path());
        cmd.args([
            "preview",
            "--config",
            empty_config.to_str().unwrap(),
            "--format",
            "terminal",
        ])
        .env("NO_COLOR", "1")
        .env_remove("COLUMNS");
        if let Some(cols) = columns {
            cmd.env("COLUMNS", cols);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let unknown = run_preview(None);
    assert!(
        unknown.contains(&format!("\n╭{}\n", "─".repeat(79))),
        "expected 80-col fallback rule in:\n{unknown}"
    );
    assert!(
        unknown.contains(&format!("\n╰{}\n", "─".repeat(79))),
        "expected 80-col fallback bottom rule in:\n{unknown}"
    );

    let zero_cols = run_preview(Some("0"));
    assert!(
        zero_cols.contains(&format!("\n╭{}\n", "─".repeat(79))),
        "expected COLUMNS=0 to fall back to 80-col rule in:\n{zero_cols}"
    );

    let narrow = run_preview(Some("58"));
    assert!(
        narrow.contains(&format!("\n╭{}\n", "─".repeat(57))),
        "expected 58-col rule for COLUMNS=58 in:\n{narrow}"
    );

    let wide = run_preview(Some("150"));
    assert!(
        wide.contains(&format!("\n╭{}\n", "─".repeat(119))),
        "expected 120-col max cap for COLUMNS=150 in:\n{wide}"
    );
}
