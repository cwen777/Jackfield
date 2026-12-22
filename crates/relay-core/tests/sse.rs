use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use relay_core::sse::{RawEvent, SseFramer, StreamTap};

fn sample_stream() -> String {
    let mut text = String::new();
    text.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n");
    text.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"reasoning_content\":\"think\"}}]}\n\n");
    text.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
    text.push_str("data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":34,\"total_tokens\":46,\"prompt_tokens_details\":{\"cached_tokens\":5},\"completion_tokens_details\":{\"reasoning_tokens\":7}}}\n\n");
    text.push_str("data: [DONE]\n\n");
    text
}

fn feed_in_chunks(text: &str, chunk_sizes: &[usize]) -> Vec<RawEvent> {
    let bytes = text.as_bytes();
    let mut framer = SseFramer::new();
    let mut events = Vec::new();
    let mut pos = 0usize;
    let mut index = 0usize;
    while pos < bytes.len() {
        let size = chunk_sizes[index % chunk_sizes.len()].max(1);
        let end = (pos + size).min(bytes.len());
        events.extend(framer.push(&bytes[pos..end]));
        pos = end;
        index += 1;
    }
    if let Some(event) = framer.finish() {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn chunked_framing_matches_whole_stream_for_1_3_and_random_splits() {
    let text = sample_stream();
    let whole = feed_in_chunks(&text, &[text.len()]);
    assert_eq!(whole.len(), 5);

    let one_byte = feed_in_chunks(&text, &[1]);
    assert_eq!(one_byte, whole);

    let three_byte = feed_in_chunks(&text, &[3]);
    assert_eq!(three_byte, whole);

    let mut rng = StdRng::seed_from_u64(42);
    let random_sizes: Vec<usize> = (0..64).map(|_| rng.random_range(1..=9)).collect();
    let random = feed_in_chunks(&text, &random_sizes);
    assert_eq!(random, whole);

    let concatenated_raw: Vec<u8> = whole
        .iter()
        .flat_map(|event| event.raw.iter().copied())
        .collect();
    assert_eq!(concatenated_raw, text.as_bytes());
}

#[tokio::test]
async fn crlf_boundaries_and_comment_lines_are_handled() {
    let text = ": ping\r\n\r\ndata: {\"a\":1}\r\n\r\n: keep-alive\n\ndata: [DONE]\r\n\r\n";
    let events = feed_in_chunks(text, &[2]);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].data, "{\"a\":1}");
    assert_eq!(events[0].raw, b"data: {\"a\":1}\r\n\r\n".to_vec());
    assert!(events[1].is_done());
    assert_eq!(events[1].data, "[DONE]");
}

#[tokio::test]
async fn multiline_data_and_event_field_are_joined() {
    let mut framer = SseFramer::new();
    let events = framer.push(b"event: message\ndata: line1\ndata: line2\n\n");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.as_deref(), Some("message"));
    assert_eq!(events[0].data, "line1\nline2");
}

#[tokio::test]
async fn tap_extracts_usage_error_deltas_and_done() {
    let mut tap = StreamTap::new();
    let text = sample_stream();
    for chunk in text.as_bytes().chunks(7) {
        tap.push(chunk);
    }
    tap.finish();
    let outcome = tap.outcome();
    let usage = outcome.usage.expect("usage captured");
    assert_eq!(usage.input_tokens, 12);
    assert_eq!(usage.output_tokens, 34);
    assert_eq!(usage.cache_read_tokens, 5);
    assert_eq!(usage.reasoning_tokens, 7);
    assert_eq!(usage.cache_write_tokens, 0);
    assert!(!usage.estimated);
    assert!(outcome.saw_done);
    assert!(outcome.error.is_none());
    assert_eq!(outcome.content_bytes, 5);
    assert_eq!(outcome.reasoning_bytes, 5);
}

#[tokio::test]
async fn tap_captures_stream_error_event() {
    let mut tap = StreamTap::new();
    tap.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n");
    tap.push(b"data: {\"error\":{\"message\":\"overloaded\",\"type\":\"server_error\"}}\n\n");
    let outcome = tap.outcome();
    let error = outcome.error.expect("error captured");
    assert_eq!(error.message, "overloaded");
    assert_eq!(error.code.as_deref(), Some("server_error"));
    assert!(outcome.usage.is_none());
    assert!(!outcome.saw_done);
    assert_eq!(outcome.content_bytes, 1);
}

#[tokio::test]
async fn tap_without_usage_reports_none_and_tracks_done() {
    let mut tap = StreamTap::new();
    tap.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
    let outcome = tap.outcome();
    assert!(outcome.usage.is_none());
    assert!(!outcome.saw_done);
    tap.push(b"data: [DONE]\n\n");
    assert!(tap.outcome().saw_done);
}

#[tokio::test]
async fn framer_finishes_trailing_event_and_survives_oversized_event() {
    let mut framer = SseFramer::new();
    assert!(framer.push(b"data: tail").is_empty());
    let event = framer.finish().expect("trailing event");
    assert_eq!(event.data, "tail");
    assert!(framer.finish().is_none());

    let mut framer = SseFramer::new();
    let huge = vec![b'a'; relay_core::sse::MAX_EVENT_BYTES + 16];
    let events = framer.push(&huge);
    assert!(events.is_empty());
    let events = framer.push(b"\n\ndata: ok\n\n");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "ok");
}
