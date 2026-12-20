use std::process::Command;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[test]
fn preview_cli_respects_columns_and_falls_back_to_80_when_width_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let empty_config = temp.path().join("config.yaml");
    agentelegraph::util::fs::write_atomic(&empty_config, b"{}\n").unwrap();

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
        unknown.contains(&format!("\n╭{}╮\n", "─".repeat(78))),
        "expected 80-col fallback closed box top in:\n{unknown}"
    );
    assert!(
        unknown.contains(&format!("\n├{}┤\n", "─".repeat(78))),
        "expected 80-col fallback closed box divider in:\n{unknown}"
    );
    assert!(
        unknown.contains(&format!("\n╰{}╯\n", "─".repeat(78))),
        "expected 80-col fallback closed box bottom in:\n{unknown}"
    );

    let zero_cols = run_preview(Some("0"));
    assert!(
        zero_cols.contains(&format!("\n╭{}╮\n", "─".repeat(78))),
        "expected COLUMNS=0 to fall back to 80-col closed box in:\n{zero_cols}"
    );

    let narrow = run_preview(Some("58"));
    assert!(
        narrow.contains(&format!("\n╭{}╮\n", "─".repeat(56))),
        "expected 58-col closed box for COLUMNS=58 in:\n{narrow}"
    );
    assert!(
        narrow.contains(&format!("\n├{}┤\n", "─".repeat(56))),
        "expected 58-col closed box divider for COLUMNS=58 in:\n{narrow}"
    );
    assert!(
        narrow.contains(&format!("\n╰{}╯\n", "─".repeat(56))),
        "expected 58-col closed box bottom for COLUMNS=58 in:\n{narrow}"
    );

    let wide = run_preview(Some("150"));
    assert!(
        wide.contains(&format!("\n╭{}╮\n", "─".repeat(118))),
        "expected 120-col max cap closed box for COLUMNS=150 in:\n{wide}"
    );
    assert!(
        wide.contains(&format!("\n├{}┤\n", "─".repeat(118))),
        "expected 120-col max cap closed box divider for COLUMNS=150 in:\n{wide}"
    );

    let md_output = Command::new(bin_path())
        .args([
            "preview",
            "--config",
            empty_config.to_str().unwrap(),
            "--format",
            "markdown",
        ])
        .output()
        .unwrap();
    assert!(md_output.status.success());
    let md = String::from_utf8(md_output.stdout).unwrap();
    assert!(
        md.contains("\n> Hey reviewer — live round-trip check"),
        "expected Markdown blockquote in preview:\n{md}"
    );
    assert!(
        md.contains(&format!(
            "> 📩 ❮❮❮ 🤖·`ops-agent`  🔖·`14`  🕒·`2m 15s ago`\n> {}\n> Switch complete",
            "┄".repeat(41),
        )),
        "expected unified blockquote card with send-age humantime in Markdown preview:\n{md}"
    );
    assert!(
        unknown.contains("│ 📩 ❮❮❮ 🤖·ops-agent  🔖·14  🕒·2m 15s ago"),
        "expected header inside closed box in terminal preview:\n{unknown}"
    );
    assert!(
        wide.contains("│ 📩 ❮❮❮ 🤖·reviewer-agy  🧵·\"Round-trip check\"  🔖·13  🕒·just now"),
        "expected full header inside wide closed box in terminal preview:\n{wide}"
    );
    assert!(
        !md.contains("╭─") && !md.contains("├─") && !md.contains("╰─") && !md.contains('▁'),
        "Markdown preview must not draw literal box borders or low-line rules:\n{md}"
    );
    assert!(
        md.contains("Registering \"agentelegraph\" (mode=\"listen\", vendor=\"antigravity\")")
            && md.contains("Listening as \"agentelegraph\"")
            && md.contains("Sending to \"reviewer-agy\" (thread=\"Round-trip check\")")
            && md.contains("Querying \"sessions\""),
        "Markdown preview must render quoted-metadata toolSummary templates:\n{md}"
    );
}
