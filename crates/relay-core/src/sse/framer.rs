//! Byte-faithful incremental SSE event framing.
//!
//! Events are separated by a blank line (`\n\n` or `\r\n\r\n`). The
//! original bytes of each event are kept in `RawEvent::raw` so callers can
//! forward them unmodified while parsing `data:` fields on the side.

/// Maximum size of a single buffered SSE event before it is discarded.
pub const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEvent {
    /// Concatenated `data:` lines joined with a single `\n`.
    pub data: String,
    /// Optional `event:` field value.
    pub event: Option<String>,
    /// Original bytes of the event including its terminating blank line.
    pub raw: Vec<u8>,
}

impl RawEvent {
    /// True when the event payload is the SSE stream terminator `[DONE]`.
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

#[derive(Debug, Default)]
pub struct SseFramer {
    buf: Vec<u8>,
    discarding: bool,
}

fn find_event_end(buf: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    let mut line_start = 0usize;
    let mut saw_content = false;
    while pos < buf.len() {
        let rel = buf[pos..].iter().position(|byte| *byte == b'\n')?;
        let idx = pos + rel;
        let mut line_end = idx;
        if line_end > line_start && buf[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        let line = &buf[line_start..line_end];
        if line.is_empty() {
            if saw_content {
                return Some(idx + 1);
            }
        } else {
            saw_content = true;
        }
        pos = idx + 1;
        line_start = idx + 1;
    }
    None
}

/// Find the end of an oversized event that is being discarded. The buffer
/// starts in the middle of an in-progress line, so the first newline closes
/// that line; the event ends at the next blank line.
fn find_discard_end(buf: &[u8]) -> Option<usize> {
    let first_newline = buf.iter().position(|byte| *byte == b'\n')?;
    let mut pos = first_newline + 1;
    let mut line_start = pos;
    while pos < buf.len() {
        let rel = buf[pos..].iter().position(|byte| *byte == b'\n')?;
        let idx = pos + rel;
        let mut line_end = idx;
        if line_end > line_start && buf[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        if buf[line_start..line_end].is_empty() {
            return Some(idx + 1);
        }
        pos = idx + 1;
        line_start = idx + 1;
    }
    None
}

fn parse_event(raw: &[u8]) -> Option<RawEvent> {
    let mut data_lines: Vec<String> = Vec::new();
    let mut event: Option<String> = None;
    let mut saw_data = false;
    for raw_line in raw.split(|byte| *byte == b'\n') {
        let mut line = raw_line;
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        if line.is_empty() || line[0] == b':' {
            continue;
        }
        let text = String::from_utf8_lossy(line);
        let (field, value) = match text.find(':') {
            Some(index) => (&text[..index], Some(&text[index + 1..])),
            None => (text.as_ref(), None),
        };
        let value = value.map(|value| value.strip_prefix(' ').unwrap_or(value));
        match field {
            "data" => {
                saw_data = true;
                data_lines.push(value.unwrap_or("").to_string());
            }
            "event" => {
                event = value.map(str::to_string);
            }
            _ => {}
        }
    }
    if !saw_data {
        return None;
    }
    Some(RawEvent {
        data: data_lines.join("\n"),
        event,
        raw: raw.to_vec(),
    })
}

impl SseFramer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of bytes and return any completed events in order.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<RawEvent> {
        if !bytes.is_empty() {
            self.buf.extend_from_slice(bytes);
        }
        let mut events = Vec::new();
        loop {
            if self.discarding {
                if let Some(end) = find_discard_end(&self.buf) {
                    self.buf.drain(..end);
                    self.discarding = false;
                    continue;
                }
                if self.buf.len() > MAX_EVENT_BYTES {
                    self.buf.clear();
                }
                break;
            }
            if let Some(end) = find_event_end(&self.buf) {
                let raw: Vec<u8> = self.buf[..end].to_vec();
                self.buf.drain(..end);
                if let Some(event) = parse_event(&raw) {
                    events.push(event);
                }
                continue;
            }
            if self.buf.len() > MAX_EVENT_BYTES {
                self.buf.clear();
                self.discarding = true;
            }
            break;
        }
        events
    }

    /// Flush a trailing event that was not followed by a blank line.
    pub fn finish(&mut self) -> Option<RawEvent> {
        if self.discarding {
            self.buf.clear();
            self.discarding = false;
            return None;
        }
        if self.buf.is_empty() {
            return None;
        }
        let raw = std::mem::take(&mut self.buf);
        parse_event(&raw)
    }
}
