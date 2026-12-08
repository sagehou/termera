// SPDX-License-Identifier: GPL-3.0-only

//! Bounded log streaming shared by every adapter.

use std::fmt;

use termera_domain::Error;
use tokio::sync::mpsc;

use crate::stream::{CANCEL_POLL_INTERVAL, StreamActivity};

/// Maximum bytes in one log line. A longer line makes the stream report
/// `resource_exhausted`; a line is never truncated silently.
pub const MAX_LOG_LINE_BYTES: usize = 64 * 1024;
/// Maximum lines in one delivered batch.
pub const MAX_LOG_BATCH_LINES: usize = 256;
/// Maximum payload bytes in one delivered batch.
pub const MAX_LOG_BATCH_BYTES: usize = 1024 * 1024;
/// Maximum requested `tail` value. A larger replay is refused so a view cannot
/// ask for an unbounded history.
pub const MAX_LOG_TAIL: u32 = 10_000;
/// Batches buffered between the producer and the consumer.
pub const LOG_QUEUE_DEPTH: usize = 4;

/// Which output stream a line came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogStreamKind {
    Stdout,
    Stderr,
}

impl LogStreamKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

impl fmt::Display for LogStreamKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// One decoded log line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogLine {
    pub stream: LogStreamKind,
    /// Unix seconds when the runtime supplied a timestamp.
    pub timestamp: Option<i64>,
    pub text: String,
}

/// A bounded group of lines. `done` marks the final batch of a stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogBatch {
    pub lines: Vec<LogLine>,
    pub done: bool,
}

impl LogBatch {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// Request parameters for a log stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogOptions {
    /// Keep the stream open for new lines.
    pub follow: bool,
    /// Replay at most this many trailing lines. `None` asks for the runtime
    /// default.
    pub tail: Option<u32>,
    /// Only lines newer than this absolute Unix timestamp. Each adapter converts
    /// it to the provider's accepted form: Docker takes an RFC 3339 value and
    /// Kubernetes takes seconds relative to the request.
    pub since: Option<i64>,
    /// Include the stderr stream.
    pub stderr: bool,
    /// Select one container of a multi-container pod. A runtime connection
    /// refuses it because a container is already the target.
    pub container: Option<String>,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            follow: false,
            tail: Some(200),
            since: None,
            stderr: true,
            container: None,
        }
    }
}

impl LogOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn with_follow(mut self, follow: bool) -> Self {
        self.follow = follow;
        self
    }

    pub fn with_tail(mut self, tail: u32) -> Result<Self, Error> {
        if tail > MAX_LOG_TAIL {
            return Err(Error::InvalidInput);
        }
        self.tail = Some(tail);
        Ok(self)
    }

    /// An absolute Unix timestamp, converted per provider at the request.
    pub const fn with_since(mut self, since: i64) -> Self {
        self.since = Some(since);
        self
    }

    pub const fn with_stderr(mut self, stderr: bool) -> Self {
        self.stderr = stderr;
        self
    }

    /// Select one container of a multi-container pod.
    pub fn with_container(mut self, container: impl Into<String>) -> Result<Self, Error> {
        let container = container.into();
        if !crate::validate::valid_dns_label(&container) {
            return Err(Error::InvalidInput);
        }
        self.container = Some(container);
        Ok(self)
    }
}

/// A bounded receiver of log batches.
///
/// The producer stops at the configured line and byte budgets and applies
/// backpressure through a four-batch channel. Dropping the stream abandons the
/// transport, so a follow stream cannot keep a socket open without a consumer.
pub struct LogStream {
    receiver: mpsc::Receiver<Result<LogBatch, Error>>,
    activity: StreamActivity,
    finished: bool,
}

impl LogStream {
    pub(crate) fn new(
        receiver: mpsc::Receiver<Result<LogBatch, Error>>,
        activity: StreamActivity,
    ) -> Self {
        Self {
            receiver,
            activity,
            finished: false,
        }
    }

    pub fn control(&self) -> &crate::StreamControl {
        self.activity.control()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Wait for the next batch. `None` means the stream ended normally.
    pub async fn next(&mut self) -> Result<Option<LogBatch>, Error> {
        if self.finished {
            return Ok(None);
        }
        self.activity.check()?;
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                item = self.receiver.recv() => {
                    let Some(item) = item else {
                        self.finished = true;
                        self.activity.complete();
                        return Ok(None);
                    };
                    return match item {
                        Ok(batch) => {
                            if batch.done {
                                self.finished = true;
                            }
                            Ok(Some(batch))
                        }
                        Err(error) => {
                            self.finished = true;
                            Err(self.activity.error(error))
                        }
                    };
                }
                _ = tick.tick() => self.activity.check()?,
            }
        }
    }

    /// Read the rest of a bounded (non-follow) stream.
    pub async fn collect(&mut self) -> Result<Vec<LogLine>, Error> {
        let mut lines = Vec::new();
        while let Some(batch) = self.next().await? {
            lines.extend(batch.lines);
            if batch.done {
                break;
            }
        }
        Ok(lines)
    }
}

impl Drop for LogStream {
    fn drop(&mut self) {
        if !self.finished && !self.activity.is_completed() {
            self.activity.abandon();
        }
    }
}

impl fmt::Debug for LogStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogStream")
            .field("finished", &self.finished)
            .field("activity", &self.activity)
            .finish()
    }
}

/// Deliver one batch with backpressure, observing cancellation and the
/// deadline while the consumer is slow.
pub(crate) async fn send_batch(
    sender: &mpsc::Sender<Result<LogBatch, Error>>,
    batch: LogBatch,
    activity: &StreamActivity,
) -> Result<(), Error> {
    let mut item = Ok(batch);
    loop {
        activity.check()?;
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(returned)) => {
                item = returned;
                tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Cancelled),
        }
    }
}

/// Split an optional RFC 3339 prefix from a runtime log line.
pub(crate) fn split_timestamp(line: &str) -> (Option<i64>, &str) {
    let Some((prefix, rest)) = line.split_once(' ') else {
        return (None, line);
    };
    match chrono::DateTime::parse_from_rfc3339(prefix) {
        Ok(timestamp) => (Some(timestamp.timestamp()), rest),
        Err(_) => (None, line),
    }
}

/// Accumulate decoded payload bytes into bounded batches.
pub(crate) struct LogBatcher {
    timestamps: bool,
    pending_stream: Option<LogStreamKind>,
    pending: Vec<u8>,
    lines: Vec<LogLine>,
    bytes: usize,
}

impl LogBatcher {
    pub(crate) fn new(timestamps: bool) -> Self {
        Self {
            timestamps,
            pending_stream: None,
            pending: Vec::new(),
            lines: Vec::new(),
            bytes: 0,
        }
    }

    /// Append one decoded chunk from a stream. Complete batches are returned in
    /// order; an unterminated line waits for the next chunk.
    pub(crate) fn push(
        &mut self,
        stream: LogStreamKind,
        bytes: &[u8],
    ) -> Result<Vec<LogBatch>, Error> {
        let mut batches = Vec::new();
        if !self.pending.is_empty() && self.pending_stream != Some(stream) {
            self.flush_pending(&mut batches, false)?;
        }
        self.pending_stream = Some(stream);
        let mut start = 0;
        while let Some(offset) = bytes[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            self.pending.extend_from_slice(&bytes[start..end]);
            self.flush_pending(&mut batches, true)?;
            start = end + 1;
        }
        self.pending.extend_from_slice(&bytes[start..]);
        if !self.pending.is_empty() {
            // A flush inside the loop clears the stream, so the trailing partial
            // line must remember which stream it belongs to.
            self.pending_stream = Some(stream);
        }
        if self.pending.len() > MAX_LOG_LINE_BYTES {
            return Err(Error::ResourceExhausted);
        }
        Ok(batches)
    }

    /// Emit the trailing line and a final batch marked `done`.
    pub(crate) fn finish(mut self) -> Result<Vec<LogBatch>, Error> {
        let mut batches = Vec::new();
        if !self.pending.is_empty() {
            self.flush_pending(&mut batches, false)?;
        }
        batches.push(self.take_batch(true));
        Ok(batches)
    }

    /// Emit the pending bytes as one line. A newline boundary forces a line even
    /// when it is empty, so blank log lines are preserved.
    fn flush_pending(
        &mut self,
        batches: &mut Vec<LogBatch>,
        at_newline: bool,
    ) -> Result<(), Error> {
        if self.pending.is_empty() && !at_newline {
            self.pending_stream = None;
            return Ok(());
        }
        if self.pending.last() == Some(&b'\r') {
            self.pending.pop();
        }
        let (timestamp, text) = {
            let text = std::str::from_utf8(&self.pending).map_err(|_| Error::InvalidInput)?;
            if self.timestamps {
                split_timestamp(text)
            } else {
                (None, text)
            }
        };
        let line = LogLine {
            stream: self.pending_stream.unwrap_or(LogStreamKind::Stdout),
            timestamp,
            text: text.to_owned(),
        };
        self.pending.clear();
        self.pending_stream = None;
        self.bytes = self.bytes.saturating_add(line.text.len());
        self.lines.push(line);
        if self.lines.len() >= MAX_LOG_BATCH_LINES || self.bytes >= MAX_LOG_BATCH_BYTES {
            let batch = self.take_batch(false);
            batches.push(batch);
        }
        Ok(())
    }

    fn take_batch(&mut self, done: bool) -> LogBatch {
        self.bytes = 0;
        LogBatch {
            lines: std::mem::take(&mut self.lines),
            done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_split_only_when_they_parse() {
        assert_eq!(
            split_timestamp("2024-01-02T03:04:05.123456789Z hello"),
            (Some(1704164645), "hello")
        );
        assert_eq!(split_timestamp("plain text"), (None, "plain text"));
        assert_eq!(
            split_timestamp("2024-01-02T03:04:05Z"),
            (None, "2024-01-02T03:04:05Z")
        );
        assert_eq!(
            split_timestamp("2024-13-02T03:04:05Z x"),
            (None, "2024-13-02T03:04:05Z x")
        );
    }

    #[test]
    fn lines_are_assembled_across_chunks_and_streams() {
        let mut batcher = LogBatcher::new(true);
        let batches = batcher
            .push(
                LogStreamKind::Stdout,
                b"2024-01-02T03:04:05Z one\n2024-01-02T03:04:06Z par",
            )
            .unwrap();
        assert!(batches.is_empty());
        let batches = batcher.push(LogStreamKind::Stdout, b"tial\n").unwrap();
        assert!(batches.is_empty());
        let batches = batcher.push(LogStreamKind::Stderr, b"oops\n").unwrap();
        assert!(batches.is_empty());
        let mut finished = batcher.finish().unwrap();
        assert_eq!(finished.len(), 1);
        let batch = finished.remove(0);
        assert!(batch.done);
        let lines = batch.lines;
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "one");
        assert_eq!(lines[0].timestamp, Some(1704164645));
        assert_eq!(lines[1].text, "partial");
        assert_eq!(lines[1].stream, LogStreamKind::Stdout);
        assert_eq!(lines[2].text, "oops");
        assert_eq!(lines[2].stream, LogStreamKind::Stderr);
    }

    #[test]
    fn a_partial_line_survives_a_line_boundary_in_the_same_chunk() {
        let mut batcher = LogBatcher::new(true);
        batcher.push(LogStreamKind::Stdout, b"one\n2024-").unwrap();
        let batches = batcher
            .push(LogStreamKind::Stdout, b"01-02T03:04:06Z two\n")
            .unwrap();
        assert!(batches.is_empty());
        let mut finished = batcher.finish().unwrap();
        let batch = finished.remove(0);
        let texts: Vec<_> = batch.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, vec!["one", "two"]);
        assert_eq!(batch.lines[1].timestamp, Some(1704164646));
    }

    #[test]
    fn carriage_returns_are_stripped_and_empty_lines_kept() {
        let mut batcher = LogBatcher::new(false);
        batcher
            .push(LogStreamKind::Stdout, b"first\r\n\nlast\r\n")
            .unwrap();
        let mut finished = batcher.finish().unwrap();
        let batch = finished.remove(0);
        let texts: Vec<_> = batch.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, vec!["first", "", "last"]);
        assert!(batch.lines.iter().all(|line| line.timestamp.is_none()));
    }

    #[test]
    fn oversized_lines_are_refused_instead_of_truncated() {
        let mut batcher = LogBatcher::new(false);
        let oversized = vec![b'a'; MAX_LOG_LINE_BYTES + 1];
        assert_eq!(
            batcher.push(LogStreamKind::Stdout, &oversized),
            Err(Error::ResourceExhausted)
        );
    }

    #[test]
    fn batches_are_bounded_by_line_count() {
        let mut batcher = LogBatcher::new(false);
        let mut chunk = String::new();
        for index in 0..600 {
            chunk.push_str(&format!("line {index}\n"));
        }
        let batches = batcher
            .push(LogStreamKind::Stdout, chunk.as_bytes())
            .unwrap();
        assert_eq!(batches.len(), 2);
        assert!(
            batches
                .iter()
                .all(|batch| batch.lines.len() <= MAX_LOG_BATCH_LINES && !batch.done)
        );
        let mut finished = batcher.finish().unwrap();
        let tail = finished.remove(0);
        assert!(tail.done);
        assert_eq!(tail.lines.len(), 600 - 2 * MAX_LOG_BATCH_LINES);
    }

    #[test]
    fn batches_are_bounded_by_bytes() {
        let mut batcher = LogBatcher::new(false);
        let line = format!("{}\n", "x".repeat(10 * 1024));
        let chunk = line.repeat(120);
        let batches = batcher
            .push(LogStreamKind::Stdout, chunk.as_bytes())
            .unwrap();
        assert!(!batches.is_empty());
        let line_bytes = 10 * 1024;
        for batch in &batches {
            let bytes: usize = batch.lines.iter().map(|line| line.text.len()).sum();
            // A batch is emitted once the budget is reached, so its last line may
            // cross the limit by at most one line.
            assert!(bytes <= MAX_LOG_BATCH_BYTES + line_bytes);
            assert!(batch.lines.len() < MAX_LOG_BATCH_LINES);
        }
    }
}
