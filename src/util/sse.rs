//! Shared Server-Sent Events (SSE) decoding helpers backed by [`sse_stream::SseStream`].
//!
//! Provides both streaming async decoding over [`reqwest::Response`] byte streams and
//! synchronous slice/chunk decoding with WHATWG SSE line endings (`\r\n`, `\n`, `\r`),
//! multi-line `data:` joining, comment/metadata handling, and clean EOF flushing.

use std::convert::Infallible;
use std::task::{Context, Poll, Waker};

use futures_util::stream::{self, Stream, StreamExt};
use serde_json::Value;
use sse_stream::{Error as SseError, Sse, SseStream};

/// Terminates any unterminated trailing line and dispatches any buffered SSE event at EOF.
///
/// Even when the upstream ends with a bare `\r` (leaving `sse-stream`'s `skip_leading_lf`
/// flag set), the first `\n` completes the `\r\n` pair and the second `\n` dispatches the
/// buffered event; if no event is buffered, empty lines are no-ops.
const EOF_FLUSH_FRAME: &[u8] = b"\n\n";

/// Extracts and decodes a JSON payload from an [`sse_stream::Sse`] event's `data` field.
///
/// Multi-line `data:` fields are already joined with `'\n'` by `sse-stream` per the WHATWG
/// SSE specification. Returns `None` for metadata-only events (no `data:` line), empty or
/// whitespace-only payloads, or non-JSON `data:` payloads.
#[must_use]
pub fn decode_sse_json(event: &Sse) -> Option<Value> {
    let data = event.data.as_deref()?.trim();
    if data.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(data).ok()
}

/// Wraps a [`reqwest::Response`] byte stream in an [`sse_stream::SseStream`] that flushes
/// any trailing buffered SSE event on clean EOF.
pub fn sse_stream_from_response(
    resp: reqwest::Response,
) -> impl Stream<Item = Result<Sse, SseError>> {
    let bytes_stream = resp
        .bytes_stream()
        .chain(stream::once(async { Ok(EOF_FLUSH_FRAME.into()) }));
    SseStream::from_bytes_stream(bytes_stream)
}

/// Parses all [`Sse`] frames from an arbitrary sequence of byte chunks, flushing any
/// trailing buffered event at EOF.
pub fn parse_sse_events_from_chunks<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> Result<Vec<Sse>, SseError> {
    let mut events = Vec::new();
    drive_sse_chunks(chunks, |event| events.push(event))?;
    Ok(events)
}

/// Parses all JSON values carried by SSE `data:` frames across an arbitrary sequence of
/// byte chunks, flushing any trailing buffered event at EOF.
///
/// Non-JSON and empty `data:` events are skipped; if the stream encounters a malformed SSE
/// frame, any JSON events decoded before that error are returned.
#[must_use]
pub fn parse_sse_json_chunks<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Value> {
    let mut events = Vec::new();
    let _ = drive_sse_chunks(chunks, |event| {
        if let Some(value) = decode_sse_json(&event) {
            events.push(value);
        }
    });
    events
}

/// Parses all JSON values carried by SSE `data:` frames in `raw_text`, joining multi-line
/// `data:` fields per the WHATWG SSE specification and flushing any trailing event at EOF.
#[must_use]
pub fn parse_sse_json_events(raw_text: &str) -> Vec<Value> {
    parse_sse_json_chunks([raw_text.as_bytes()])
}

fn drive_sse_chunks<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
    mut on_event: impl FnMut(Sse),
) -> Result<(), SseError> {
    let chunk_stream = stream::iter(
        chunks
            .into_iter()
            .chain(std::iter::once(EOF_FLUSH_FRAME))
            .map(Ok::<&[u8], Infallible>),
    );
    let mut sse_stream = std::pin::pin!(SseStream::from_bytes_stream(chunk_stream));
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        match sse_stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(Some(Ok(event))) => on_event(event),
            Poll::Ready(Some(Err(err))) => return Err(err),
            Poll::Ready(None) | Poll::Pending => return Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_single_and_multiline_data_events_with_metadata_and_comments() {
        let raw = concat!(
            ": keep-alive\r\n",
            "\r\n",
            "event: message\r\n",
            "id: evt-1\r\n",
            "retry: 1500\r\n",
            "data: {\"jsonrpc\":\"2.0\",\r\n",
            "data: \"id\":1,\r\n",
            "data: \"result\":{\"text\":\"hello 中文 🚀\"}}\r\n",
            "\r\n",
            "event: ping\n",
            "\n",
            "data: not-json\n",
            "\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}",
        );

        let frames = parse_sse_events_from_chunks([raw.as_bytes()]).unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].event.as_deref(), Some("message"));
        assert_eq!(frames[0].id.as_deref(), Some("evt-1"));
        assert_eq!(frames[0].retry, Some(1500));
        assert_eq!(
            frames[0].data.as_deref(),
            Some("{\"jsonrpc\":\"2.0\",\n\"id\":1,\n\"result\":{\"text\":\"hello 中文 🚀\"}}")
        );
        assert_eq!(frames[1].event.as_deref(), Some("ping"));
        assert_eq!(frames[1].data, None);
        assert_eq!(frames[2].data.as_deref(), Some("not-json"));
        assert_eq!(
            frames[3].data.as_deref(),
            Some("{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}")
        );

        let json_events = parse_sse_json_events(raw);
        assert_eq!(
            json_events,
            vec![
                json!({"jsonrpc": "2.0", "id": 1, "result": {"text": "hello 中文 🚀"}}),
                json!({"jsonrpc": "2.0", "id": 2, "result": {"ok": true}}),
            ]
        );
    }

    #[test]
    fn parses_cr_lf_and_mixed_line_separators_and_eof_variants() {
        let cases: &[(&[u8], Vec<Value>)] = &[
            (b"data: {\"n\":1}\n\n", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\r\n\r\n", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\r\r", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\n", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\r", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\r\n", vec![json!({"n": 1})]),
            (b"data: {\"n\":1}\r\n\r", vec![json!({"n": 1})]),
            (
                b"data: {\"a\":\rdata: 1}\r\n\r\ndata: {\"b\":2}\r\r",
                vec![json!({"a": 1}), json!({"b": 2})],
            ),
            (b": only comment", vec![]),
            (b"", vec![]),
        ];

        for (raw, expected) in cases {
            assert_eq!(
                parse_sse_json_chunks([*raw]),
                *expected,
                "single-shot failed for {:?}",
                String::from_utf8_lossy(raw)
            );
            let single_bytes: Vec<&[u8]> = raw.iter().map(std::slice::from_ref).collect();
            assert_eq!(
                parse_sse_json_chunks(single_bytes),
                *expected,
                "single-byte failed for {:?}",
                String::from_utf8_lossy(raw)
            );
        }
    }

    #[test]
    fn handles_utf8_bom_and_multibyte_splits_across_single_byte_chunks() {
        let mut raw = b"\xEF\xBB\xBF".to_vec();
        raw.extend_from_slice(
            "event: message\r\ndata: {\"msg\":\"🚀日本語 cafe\u{0301}\"}\r\n\r\n".as_bytes(),
        );

        let single_shot = parse_sse_json_chunks([raw.as_slice()]);
        let byte_by_byte: Vec<&[u8]> = raw.iter().map(std::slice::from_ref).collect();
        let streamed = parse_sse_json_chunks(byte_by_byte);

        assert_eq!(single_shot, vec![json!({"msg": "🚀日本語 cafe\u{0301}"})]);
        assert_eq!(streamed, single_shot);
    }

    #[test]
    fn surfaces_sse_framing_errors_on_malformed_lines() {
        assert!(matches!(
            parse_sse_events_from_chunks([b"missing-colon\n\n".as_slice()]),
            Err(SseError::InvalidLine)
        ));
        assert!(matches!(
            parse_sse_events_from_chunks([b"unknown: field\n\n".as_slice()]),
            Err(SseError::InvalidLine)
        ));
        assert!(matches!(
            parse_sse_events_from_chunks([b"retry: nope\n\n".as_slice()]),
            Err(SseError::IntParse(_))
        ));
        assert!(matches!(
            parse_sse_events_from_chunks([b"event: a\nevent: b\n\n".as_slice()]),
            Err(SseError::DuplicatedEventLine)
        ));
        assert!(matches!(
            parse_sse_events_from_chunks([b"data: \xFF\xFE\n\n".as_slice()]),
            Err(SseError::Utf8Parse(_))
        ));
    }

    mod proptests {
        use proptest::prelude::*;
        use serde_json::json;

        use super::*;
        use crate::util::ansi::tests::split_chunks;

        fn arb_eol() -> impl Strategy<Value = &'static [u8]> {
            const EOLS: &[&[u8]] = &[b"\n", b"\r\n", b"\r"];
            prop::sample::select(EOLS)
        }

        /// Returns a blank-line event terminator that cannot collapse with `prev_eol`
        /// into a single CRLF pair (`\r` + `\n`).
        fn blank_line_after(prev_eol: &'static [u8], candidate: &'static [u8]) -> &'static [u8] {
            if prev_eol == b"\r" && candidate == b"\n" {
                b"\r"
            } else {
                candidate
            }
        }

        fn arb_text_value() -> impl Strategy<Value = String> {
            prop_oneof![
                "[a-zA-Z0-9 _.:/\\-]{0,20}",
                Just("中文日本語".to_owned()),
                Just("🚀⚠️⏳✅".to_owned()),
                Just("cafe\u{0301}".to_owned()),
            ]
        }

        fn arb_sse_block() -> impl Strategy<Value = Vec<u8>> {
            let comment = (arb_text_value(), arb_eol()).prop_map(|(text, eol)| {
                let mut out = b": ".to_vec();
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(eol);
                out
            });

            let single_json_event = (
                proptest::option::of("[a-z_]{1,10}"),
                proptest::option::of("[a-z0-9-]{1,10}"),
                proptest::option::of(0_u64..10_000_u64),
                arb_text_value(),
                any::<i32>(),
                arb_eol(),
                arb_eol(),
                any::<bool>(),
            )
                .prop_map(|(event, id, retry, text, num, line_eol, sep_eol, space)| {
                    let mut out = Vec::new();
                    if let Some(ev) = event {
                        out.extend_from_slice(b"event: ");
                        out.extend_from_slice(ev.as_bytes());
                        out.extend_from_slice(line_eol);
                    }
                    if let Some(id_val) = id {
                        out.extend_from_slice(b"id: ");
                        out.extend_from_slice(id_val.as_bytes());
                        out.extend_from_slice(line_eol);
                    }
                    if let Some(retry_ms) = retry {
                        out.extend_from_slice(b"retry: ");
                        out.extend_from_slice(retry_ms.to_string().as_bytes());
                        out.extend_from_slice(line_eol);
                    }
                    let payload = json!({"text": text, "n": num}).to_string();
                    out.extend_from_slice(if space { b"data: " } else { b"data:" });
                    out.extend_from_slice(payload.as_bytes());
                    out.extend_from_slice(line_eol);
                    out.extend_from_slice(blank_line_after(line_eol, sep_eol));
                    out
                });

            let multiline_json_event = (
                arb_text_value(),
                any::<i32>(),
                arb_eol(),
                arb_eol(),
                arb_eol(),
            )
                .prop_map(|(text, num, eol1, eol2, sep_eol)| {
                    let encoded_text = serde_json::to_string(&text).unwrap();
                    let mut out = Vec::new();
                    out.extend_from_slice(b"data: {\"text\": ");
                    out.extend_from_slice(encoded_text.as_bytes());
                    out.extend_from_slice(b",");
                    out.extend_from_slice(eol1);
                    out.extend_from_slice(b"data: \"n\": ");
                    out.extend_from_slice(num.to_string().as_bytes());
                    out.extend_from_slice(b"}");
                    out.extend_from_slice(eol2);
                    out.extend_from_slice(blank_line_after(eol2, sep_eol));
                    out
                });

            let non_json_or_empty_data_event =
                (prop::collection::vec(arb_text_value(), 1..=3), arb_eol()).prop_map(
                    |(lines, eol)| {
                        let mut out = Vec::new();
                        for line in lines {
                            out.extend_from_slice(b"data: ");
                            out.extend_from_slice(line.as_bytes());
                            out.extend_from_slice(eol);
                        }
                        out.extend_from_slice(eol);
                        out
                    },
                );

            prop_oneof![
                2 => comment,
                4 => single_json_event,
                3 => multiline_json_event,
                2 => non_json_or_empty_data_event,
            ]
        }

        fn arb_sse_stream() -> impl Strategy<Value = Vec<u8>> {
            (
                any::<bool>(),
                prop::collection::vec(arb_sse_block(), 0..=10),
                0_u8..=3_u8,
            )
                .prop_map(|(with_bom, blocks, trim_mode)| {
                    let mut stream = Vec::new();
                    if with_bom {
                        stream.extend_from_slice(b"\xEF\xBB\xBF");
                    }
                    for block in blocks {
                        stream.extend_from_slice(&block);
                    }
                    // Exercise trailing EOF states: keep as-is, strip trailing blank line,
                    // or strip all trailing CR/LF characters.
                    match trim_mode {
                        1 => {
                            if stream.ends_with(b"\r\n") {
                                stream.truncate(stream.len() - 2);
                            } else if stream.ends_with(b"\n") || stream.ends_with(b"\r") {
                                stream.pop();
                            }
                        }
                        2 => {
                            while matches!(stream.last(), Some(b'\r' | b'\n')) {
                                stream.pop();
                            }
                        }
                        _ => {}
                    }
                    stream
                })
        }

        fn arb_chunk_sizes() -> impl Strategy<Value = Vec<usize>> {
            prop::collection::vec(0_usize..=16, 0..=64)
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 256,
                ..ProptestConfig::default()
            })]

            #[test]
            fn chunked_sse_parsing_matches_single_shot_across_arbitrary_splits(
                stream in arb_sse_stream(),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let single_shot_frames = parse_sse_events_from_chunks([stream.as_slice()]).unwrap();
                let chunked_frames =
                    parse_sse_events_from_chunks(split_chunks(&stream, &chunk_sizes)).unwrap();
                prop_assert_eq!(&chunked_frames, &single_shot_frames);

                let single_byte_chunks: Vec<&[u8]> =
                    stream.iter().map(std::slice::from_ref).collect();
                let byte_frames = parse_sse_events_from_chunks(single_byte_chunks).unwrap();
                prop_assert_eq!(&byte_frames, &single_shot_frames);

                let single_shot_json = parse_sse_json_chunks([stream.as_slice()]);
                let chunked_json = parse_sse_json_chunks(split_chunks(&stream, &chunk_sizes));
                prop_assert_eq!(&chunked_json, &single_shot_json);
            }
        }
    }
}
