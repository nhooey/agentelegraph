use agentelegraph_workarounds_antigravity::version::{
    ENV_ANTIGRAVITY_LS_VERSION, MIN_SAFE_USER_MARKDOWN_AGY_VERSION, detect_agy_version_with,
    is_user_markdown_safe, parse_semver_triple,
};

#[test]
fn antigravity_workaround_crate_reexports_match_agentelegraph_version_gates() {
    assert_eq!(
        MIN_SAFE_USER_MARKDOWN_AGY_VERSION,
        agentelegraph::hooks::antigravity::MIN_SAFE_USER_MARKDOWN_AGY_VERSION
    );
    assert_eq!(parse_semver_triple("cli-1.5.28"), Some((1, 5, 28)));
    assert!(!is_user_markdown_safe(Some("cli-1.5.28")));
    assert!(is_user_markdown_safe(Some("cli-1.5.29")));
    assert_eq!(
        detect_agy_version_with(|key| {
            (key == ENV_ANTIGRAVITY_LS_VERSION).then(|| "  cli-1.5.29  ".to_owned())
        }),
        Some("cli-1.5.29".to_owned())
    );
}
