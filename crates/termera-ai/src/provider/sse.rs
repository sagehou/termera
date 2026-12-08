// SPDX-License-Identifier: GPL-3.0-only

//! Incremental Server-Sent Events parsing for provider streams.
//!
//! The parser keeps one bounded buffer, accepts LF and CRLF endings, joins
//! multiple `data:` lines for one event, ignores comments and unknown fields,
//! and never allocates beyond the configured event budget.

use termera_domain::Error;

/// Largest single SSE event the AI services accept.
pub const MAX_EVENT_BYTES: usize = 256 * 1024;

/// One dispatched SSE event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SseEvent {
    event: Option<String>,
    data: String,
}

impl SseEvent {
    pub fn new(event: Option<String>, data: String) -> Self {
        Self { event, data }
    }

    pub fn event(&self) -> Option<&str> {
        self.event.as_deref()
    }

    pub fn data(&self) -> &str {
        &self.data
    }
}

/// A streaming SSE decoder.
#[derive(Debug)]
pub struct SseParser {
    buffer: Vec<u8>,
    event: Option<String>,
    data: String,
    limit: usize,
}

impl SseParser {
    pub fn new(limit: usize) -> Self {
        Self {
            buffer: Vec::new(),
            event: None,
            data: String::new(),
            limit: limit.max(1),
        }
    }

    /// Consume a chunk and return every event it completed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, Error> {
        let mut events = Vec::new();
        self.buffer.extend_from_slice(bytes);
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.line(&line, &mut events)?;
        }
        if self.buffer.len() > self.limit {
            return Err(Error::ResourceExhausted);
        }
        Ok(events)
    }

    /// Finish the stream, dispatching a final unterminated line or event.
    pub fn finish(&mut self) -> Result<Vec<SseEvent>, Error> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let mut line = std::mem::take(&mut self.buffer);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.line(&line, &mut events)?;
        }
        if !self.data.is_empty() {
            self.dispatch(&mut events);
        }
        Ok(events)
    }

    fn line(&mut self, line: &[u8], events: &mut Vec<SseEvent>) -> Result<(), Error> {
        if line.is_empty() {
            if !self.data.is_empty() {
                self.dispatch(events);
            }
            return Ok(());
        }
        if line.first() == Some(&b':') {
            return Ok(());
        }
        let (field, value) = match line.iter().position(|byte| *byte == b':') {
            Some(position) => {
                let mut value = &line[position + 1..];
                if value.first() == Some(&b' ') {
                    value = &value[1..];
                }
                (&line[..position], Some(value))
            }
            None => (line, None),
        };
        if field == b"event" {
            self.event = Some(
                std::str::from_utf8(value.unwrap_or_default())
                    .map_err(|_| Error::Unavailable)?
                    .to_owned(),
            );
        } else if field == b"data" {
            let value =
                std::str::from_utf8(value.unwrap_or_default()).map_err(|_| Error::Unavailable)?;
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(value);
            if self.data.len() > self.limit {
                return Err(Error::ResourceExhausted);
            }
        }
        // `id`, `retry` and unknown fields are not used by either provider.
        Ok(())
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        let event = self.event.take();
        let data = std::mem::take(&mut self.data);
        if !data.is_empty() {
            events.push(SseEvent::new(event, data));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiline_events_and_comments() {
        let mut parser = SseParser::new(1024);
        let events = parser
            .push(b": keep-alive\r\nevent: message\ndata: {\"a\":\ndata: 1}\r\n\r\n")
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event(), Some("message"));
        assert_eq!(events[0].data(), "{\"a\":\n1}");
        assert!(parser.push(b"\ndata: x\n").unwrap().is_empty());
        assert_eq!(parser.finish().unwrap()[0].data(), "x");
    }

    #[test]
    fn splits_events_across_chunks() {
        let mut parser = SseParser::new(1024);
        assert!(parser.push(b"data: one\n").unwrap().is_empty());
        let events = parser.push(b"\ndata: two").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data(), "one");
        let events = parser.finish().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data(), "two");
    }

    #[test]
    fn bounds_event_size() {
        let mut parser = SseParser::new(8);
        assert_eq!(
            parser.push(b"data: 123456789\n"),
            Err(Error::ResourceExhausted)
        );
        let mut parser = SseParser::new(8);
        assert_eq!(
            parser.push(b"data: 123456789"),
            Err(Error::ResourceExhausted)
        );
    }
}
