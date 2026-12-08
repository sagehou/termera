// SPDX-License-Identifier: GPL-3.0-only

//! Newline-delimited JSON framing for MCP transports.
//!
//! The framing layer owns the bounds: one frame is limited to
//! [`MAX_FRAME_BYTES`], a partial frame is rejected at end of stream, and blank
//! lines are ignored. The duplex transport is used by tests and embedded peers;
//! an adapter can implement [`McpTransport`] over stdio or an authenticated HTTP
//! channel.

use termera_domain::{CapabilityFuture, Error};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    sync::Mutex,
};

use super::client::McpAuth;

/// Largest single frame accepted.
pub const MAX_FRAME_BYTES: usize = 1_048_576;
const READ_CHUNK: usize = 8 * 1024;
const DUPLEX_BUFFER: usize = 64 * 1024;

/// A bidirectional framed connection.
pub trait McpTransport: Send + Sync {
    /// Present the connection credential before the MCP handshake.
    ///
    /// A line transport authenticates out of band and accepts the default. An
    /// HTTP transport sets the authorization header from the token here.
    fn authenticate<'a>(&'a self, _auth: &'a McpAuth) -> CapabilityFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn send<'a>(&'a self, frame: Vec<u8>) -> CapabilityFuture<'a, ()>;

    /// The next frame, or `None` when the peer closed the connection.
    fn receive<'a>(&'a self) -> CapabilityFuture<'a, Option<Vec<u8>>>;
}

/// Write one bounded frame followed by a newline.
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &[u8],
    limit: usize,
) -> Result<(), Error> {
    if frame.len() > limit {
        return Err(Error::ResourceExhausted);
    }
    if frame.contains(&b'\n') || frame.contains(&b'\r') {
        return Err(Error::InvalidInput);
    }
    writer
        .write_all(frame)
        .await
        .map_err(|_| Error::Unavailable)?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|_| Error::Unavailable)?;
    writer.flush().await.map_err(|_| Error::Unavailable)
}

/// Read one frame, keeping any partial line in `buffer`.
pub async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> Result<Option<Vec<u8>>, Error> {
    loop {
        if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            if line.len() > limit {
                return Err(Error::ResourceExhausted);
            }
            return Ok(Some(line));
        }
        if buffer.len() > limit {
            return Err(Error::ResourceExhausted);
        }
        let mut chunk = [0_u8; READ_CHUNK];
        let read = reader
            .read(&mut chunk)
            .await
            .map_err(|_| Error::Unavailable)?;
        if read == 0 {
            return if buffer.is_empty() {
                Ok(None)
            } else {
                Err(Error::Unavailable)
            };
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// A framed transport over one reader and one writer.
pub struct LineTransport<R, W> {
    reader: Mutex<(R, Vec<u8>)>,
    writer: Mutex<W>,
    limit: usize,
}

impl<R, W> LineTransport<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: Mutex::new((reader, Vec::new())),
            writer: Mutex::new(writer),
            limit: MAX_FRAME_BYTES,
        }
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit.max(1);
        self
    }

    pub async fn send_frame(&self, frame: &[u8]) -> Result<(), Error> {
        let mut writer = self.writer.lock().await;
        write_frame(&mut *writer, frame, self.limit).await
    }

    pub async fn receive_frame(&self) -> Result<Option<Vec<u8>>, Error> {
        let mut state = self.reader.lock().await;
        let (reader, buffer) = &mut *state;
        read_line(reader, buffer, self.limit).await
    }
}

impl<R, W> McpTransport for LineTransport<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    fn send<'a>(&'a self, frame: Vec<u8>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move { self.send_frame(&frame).await })
    }

    fn receive<'a>(&'a self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move { self.receive_frame().await })
    }
}

/// A framed transport over an in-memory pipe.
pub type DuplexTransport = LineTransport<DuplexStream, DuplexStream>;

/// Connect two in-memory peers.
pub fn duplex_pair() -> (DuplexTransport, DuplexTransport) {
    let (first_reader, second_writer) = tokio::io::duplex(DUPLEX_BUFFER);
    let (second_reader, first_writer) = tokio::io::duplex(DUPLEX_BUFFER);
    (
        LineTransport::new(first_reader, first_writer),
        LineTransport::new(second_reader, second_writer),
    )
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;

    use super::*;

    #[tokio::test]
    async fn frames_cross_a_duplex_pair() {
        let (first, second) = duplex_pair();
        first.send_frame(b"{\"a\":1}").await.unwrap();
        assert_eq!(
            second.receive_frame().await.unwrap(),
            Some(b"{\"a\":1}".to_vec())
        );
        second.send_frame(b"{}").await.unwrap();
        assert_eq!(first.receive_frame().await.unwrap(), Some(b"{}".to_vec()));
    }

    #[tokio::test]
    async fn blank_lines_are_skipped_and_eof_is_reported() {
        let (first, second) = duplex_pair();
        {
            let mut writer = first.writer.lock().await;
            writer.write_all(b"\n\r\n{\"x\":1}\n").await.unwrap();
        }
        assert_eq!(
            second.receive_frame().await.unwrap(),
            Some(b"{\"x\":1}".to_vec())
        );
        drop(first);
        assert_eq!(second.receive_frame().await.unwrap(), None);
    }

    #[tokio::test]
    async fn frames_are_bounded_and_reject_newlines() {
        let (first, second) = duplex_pair();
        assert_eq!(
            first.send_frame(&vec![b'x'; MAX_FRAME_BYTES + 1]).await,
            Err(Error::ResourceExhausted)
        );
        assert_eq!(
            first.send_frame(b"line\nbreak").await,
            Err(Error::InvalidInput)
        );
        let mut writer = first.writer.lock().await;
        writer.write_all(b"partial").await.unwrap();
        drop(writer);
        drop(first);
        assert_eq!(second.receive_frame().await, Err(Error::Unavailable));
    }

    #[tokio::test]
    async fn oversized_partial_frames_are_refused() {
        let (first, second) = duplex_pair();
        let second = second.with_limit(16);
        {
            let mut writer = first.writer.lock().await;
            writer
                .write_all(b"0123456789abcdef0123456789abcdef")
                .await
                .unwrap();
        }
        drop(first);
        assert_eq!(second.receive_frame().await, Err(Error::ResourceExhausted));
    }
}
