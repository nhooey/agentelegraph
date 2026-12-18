//! POSIX shell quoting and command-line formatting helpers backed by `shlex`.

use std::borrow::Cow;

/// Quotes a single POSIX shell argument via [`shlex::try_quote`].
///
/// If `arg` contains interior NUL (`'\0'`) bytes — which POSIX shell arguments
/// cannot represent — those NUL bytes are stripped before quoting so the output
/// remains valid POSIX shell syntax without panicking.
#[must_use]
pub fn shell_quote(arg: &str) -> String {
    shlex::try_quote(arg)
        .map(Cow::into_owned)
        .unwrap_or_else(|_| quote_sanitized_fallback(arg))
}

fn quote_sanitized_fallback(arg: &str) -> String {
    let sanitized = arg.replace('\0', "");
    shlex::try_quote(&sanitized)
        .map(Cow::into_owned)
        .unwrap_or_else(|_| format!("'{}'", sanitized.replace('\'', "'\"'\"'")))
}

/// Formats a command and its arguments as a copy-pastable POSIX shell command line
/// via [`shlex::try_join`].
#[must_use]
pub fn format_shell_command(program: &str, args: &[String]) -> String {
    let words = std::iter::once(program).chain(args.iter().map(String::as_str));
    shlex::try_join(words).unwrap_or_else(|_| {
        std::iter::once(shell_quote(program))
            .chain(args.iter().map(|arg| shell_quote(arg)))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// Formats leading `KEY=VALUE` environment assignments, a command, and its arguments
/// as a copy-pastable POSIX shell command line.
#[must_use]
pub fn format_shell_command_with_env(
    env: &[(String, String)],
    program: &str,
    args: &[String],
) -> String {
    let command = format_shell_command(program, args);
    if env.is_empty() {
        return command;
    }
    env.iter()
        .map(|(key, value)| format!("{key}={}", shell_quote(value)))
        .chain(std::iter::once(command))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_preserves_safe_tokens_and_quotes_multiline_or_apostrophes() {
        assert_eq!(shell_quote("claude"), "claude");
        assert_eq!(shell_quote("--name"), "--name");
        assert_eq!(shell_quote(""), "''");

        let multiline = "line 1\nline 2 with 'quotes'";
        let quoted = shell_quote(multiline);
        assert_eq!(shlex::split(&quoted), Some(vec![multiline.to_owned()]));

        for raw in [
            "$HOME",
            "$(whoami)",
            "`id`",
            "a \"quoted\" b",
            "foo;bar&baz",
        ] {
            let quoted = shell_quote(raw);
            assert_eq!(shlex::split(&quoted), Some(vec![raw.to_owned()]));
        }

        assert_eq!(
            format_shell_command(
                "agy",
                &["--prompt".to_owned(), "hello world\nsecond line".to_owned()]
            ),
            "agy --prompt 'hello world\nsecond line'"
        );
    }

    #[test]
    fn shell_quote_and_format_handle_nul_bytes_without_panicking() {
        assert_eq!(shell_quote("\0"), "''");
        assert_eq!(shell_quote("foo\0bar"), "foobar");
        assert_eq!(shell_quote("hello\0 world"), "'hello world'");

        let formatted =
            format_shell_command("agy", &["--prompt".to_owned(), "hello\0 world".to_owned()]);
        assert!(!formatted.contains('\0'));
        assert_eq!(
            shlex::split(&formatted),
            Some(vec![
                "agy".to_owned(),
                "--prompt".to_owned(),
                "hello world".to_owned(),
            ])
        );

        let with_env = format_shell_command_with_env(
            &[("KEY".to_owned(), "val\0ue".to_owned())],
            "agy",
            &["arg\x001".to_owned()],
        );
        assert!(!with_env.contains('\0'));
        assert_eq!(with_env, "KEY=value agy arg1");
    }

    #[test]
    fn format_shell_command_with_env_quotes_env_values_and_preserves_assignments() {
        let formatted = format_shell_command_with_env(
            &[
                ("MODE".to_owned(), "listen".to_owned()),
                ("TITLE".to_owned(), "two words".to_owned()),
                ("EMPTY".to_owned(), String::new()),
            ],
            "/opt/my wrappers/agy-env",
            &["--flag".to_owned(), "hello world".to_owned()],
        );
        assert_eq!(
            formatted,
            "MODE=listen TITLE='two words' EMPTY='' '/opt/my wrappers/agy-env' --flag 'hello world'"
        );
    }
}
