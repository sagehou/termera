// SPDX-License-Identifier: GPL-3.0-only

//! Docker multiplexed-stream framing.
//!
//! A non-TTY stream from the daemon carries 8-byte headers: the stream type,
//! three padding bytes, and a big-endian payload length. A TTY stream is raw
//! bytes. Decoding is incremental so a frame split across reads is reassembled
//! without buffering more than one frame.

use termera_domain::Error;

use crate::logs::LogStreamKind;

/// Maximum payload of one multiplexed frame.
pub(crate) const MAX_FRAME_BYTES: usize = 1024 * 1024;
const HEADER_BYTES: usize = 8;

/// Which stream a frame carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameStream {
    Stdin,
    Stdout,
    Stderr,
}

impl FrameStream {
    pub(crate) const fn log_kind(self) -> Option<LogStreamKind> {
        match self {
            Self::Stdin => None,
            Self::Stdout => Some(LogStreamKind::Stdout),
            Self::Stderr => Some(LogStreamKind::Stderr),
        }
    }
}

/// Reassemble multiplexed frames across arbitrary read boundaries.
#[derive(Default)]
pub(crate) struct FrameDecoder {
    pending: Vec<u8>,
}

impl FrameDecoder {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Decode every complete frame. An incomplete frame stays buffered.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<(FrameStream, Vec<u8>)>, Error> {
        self.pending.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            if self.pending.len() < HEADER_BYTES {
                break;
            }
            if self.pending[1..4] != [0, 0, 0] {
                return Err(Error::Unavailable);
            }
            let size = u32::from_be_bytes([
                self.pending[4],
                self.pending[5],
                self.pending[6],
                self.pending[7],
            ]) as usize;
            if size > MAX_FRAME_BYTES {
                return Err(Error::ResourceExhausted);
            }
            if self.pending.len() < HEADER_BYTES + size {
                break;
            }
            let stream = match self.pending[0] {
                0 => FrameStream::Stdin,
                1 => FrameStream::Stdout,
                2 => FrameStream::Stderr,
                _ => return Err(Error::Unavailable),
            };
            let payload = self.pending[HEADER_BYTES..HEADER_BYTES + size].to_vec();
            self.pending.drain(..HEADER_BYTES + size);
            frames.push((stream, payload));
            if frames.len() > 4096 {
                return Err(Error::ResourceExhausted);
            }
        }
        Ok(frames)
    }

    /// Finish the stream. A trailing partial frame is a protocol error.
    pub(crate) fn finish(self) -> Result<(), Error> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(stream: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![stream, 0, 0, 0];
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn frames_are_reassembled_across_chunks() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&frame(1, b"hello\n"));
        bytes.extend_from_slice(&frame(2, b"oops\n"));
        let mut decoder = FrameDecoder::new();
        let mut frames = Vec::new();
        for chunk in bytes.chunks(3) {
            frames.extend(decoder.push(chunk).unwrap());
        }
        assert_eq!(
            frames,
            vec![
                (FrameStream::Stdout, b"hello\n".to_vec()),
                (FrameStream::Stderr, b"oops\n".to_vec()),
            ]
        );
        decoder.finish().unwrap();
    }

    #[test]
    fn an_incomplete_frame_is_not_lost() {
        let mut decoder = FrameDecoder::new();
        let bytes = frame(1, b"partial");
        assert!(decoder.push(&bytes[..5]).unwrap().is_empty());
        let frames = decoder.push(&bytes[5..]).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, b"partial".to_vec());
    }

    #[test]
    fn malformed_and_oversized_frames_are_refused() {
        let mut decoder = FrameDecoder::new();
        assert_eq!(
            decoder.push(&[1, 1, 0, 0, 0, 0, 0, 1]),
            Err(Error::Unavailable)
        );
        let mut decoder = FrameDecoder::new();
        let mut header = vec![1, 0, 0, 0];
        header.extend_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes());
        assert_eq!(decoder.push(&header), Err(Error::ResourceExhausted));
        let mut decoder = FrameDecoder::new();
        assert_eq!(decoder.push(&frame(7, b"x")), Err(Error::Unavailable));
        let mut decoder = FrameDecoder::new();
        decoder.push(&frame(1, b"ok")[..4]).unwrap();
        assert_eq!(decoder.finish(), Err(Error::Unavailable));
    }

    #[test]
    fn stdin_frames_are_not_log_lines() {
        assert_eq!(FrameStream::Stdin.log_kind(), None);
        assert_eq!(FrameStream::Stdout.log_kind(), Some(LogStreamKind::Stdout));
        assert_eq!(FrameStream::Stderr.log_kind(), Some(LogStreamKind::Stderr));
    }
}
