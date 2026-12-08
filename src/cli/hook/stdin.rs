//! Hook stdin reading helpers for synchronous and async CLI hook dispatchers.

use std::io::{Read, Write};

pub(super) fn read_stdin(reader: &mut impl Read) -> Result<String, std::io::Error> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;
    Ok(input)
}

pub(super) fn read_stdin_or_report(
    reader: &mut impl Read,
    stderr: &mut impl Write,
) -> Option<String> {
    match read_stdin(reader) {
        Ok(input) => Some(input),
        Err(err) => {
            let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
            None
        }
    }
}

pub(super) fn read_process_stdin() -> Result<String, std::io::Error> {
    let stdin = std::io::stdin();
    let mut handle = stdin.lock();
    read_stdin(&mut handle)
}

pub(super) async fn read_process_stdin_async() -> Option<String> {
    match tokio::task::spawn_blocking(read_process_stdin).await {
        Ok(Ok(input)) => Some(input),
        Ok(Err(err)) => {
            eprintln!("hook error: failed to read stdin: {err}");
            None
        }
        Err(err) => {
            eprintln!("hook error: stdin reader task failed: {err}");
            None
        }
    }
}
