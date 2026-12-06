// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;

use russh::{Channel, ChannelMsg, client};
use termera_domain::Error;

use super::super::protocol_error;

const MAX_FRAME: usize = 128 * 1024;
const MAX_HEADER: usize = 4160;

pub(super) struct Wire {
    channel: Channel<client::Msg>,
    pending: VecDeque<u8>,
}

impl Wire {
    pub(super) fn new(channel: Channel<client::Msg>) -> Self {
        Self {
            channel,
            pending: VecDeque::new(),
        }
    }

    pub(super) async fn send(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.channel.data_bytes(bytes).await.map_err(protocol_error)
    }

    pub(super) async fn read(&mut self, max: usize) -> Result<Vec<u8>, Error> {
        if max == 0 {
            return Err(Error::InvalidInput);
        }
        self.fill().await?;
        let count = self.pending.len().min(max);
        Ok(self.pending.drain(..count).collect())
    }

    pub(super) async fn ack(&mut self) -> Result<(), Error> {
        if self.byte().await? == 0 {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    pub(super) async fn header(&mut self, expected_name: &[u8]) -> Result<u64, Error> {
        let mut line = Vec::new();
        for _ in 0..MAX_HEADER {
            let byte = self.byte().await?;
            if byte == b'\n' {
                return parse_header(&line, expected_name);
            }
            line.push(byte);
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn finish(&mut self) -> Result<(), Error> {
        if !self.pending.is_empty() {
            return Err(Error::Unavailable);
        }
        self.channel.eof().await.map_err(protocol_error)?;
        let mut status = None;
        while let Some(message) = self.channel.wait().await {
            match message {
                ChannelMsg::Close => break,
                ChannelMsg::ExitStatus { exit_status } if status.is_none() => {
                    status = Some(exit_status);
                }
                ChannelMsg::Data { data } if !data.is_empty() => return Err(Error::Unavailable),
                ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. } => {
                    return Err(Error::Unavailable);
                }
                _ => {}
            }
        }
        match status {
            Some(0) => Ok(()),
            Some(code) => Err(exit_error(code)),
            None => Err(Error::Unavailable),
        }
    }

    async fn byte(&mut self) -> Result<u8, Error> {
        self.fill().await?;
        Ok(self.pending.pop_front().expect("filled SCP buffer"))
    }

    async fn fill(&mut self) -> Result<(), Error> {
        if !self.pending.is_empty() {
            return Ok(());
        }
        loop {
            match self.channel.wait().await {
                Some(ChannelMsg::Data { data }) if !data.is_empty() => {
                    if data.len() > MAX_FRAME {
                        return Err(Error::ResourceExhausted);
                    }
                    self.pending.extend(data.iter().copied());
                    return Ok(());
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    return Err(exit_error(exit_status));
                }
                Some(ChannelMsg::Close | ChannelMsg::ExitSignal { .. }) | None => {
                    return Err(Error::Unavailable);
                }
                // SSH EOF can precede the exit status, which carries the domain error.
                _ => {}
            }
        }
    }
}

fn parse_header(line: &[u8], expected_name: &[u8]) -> Result<u64, Error> {
    if matches!(line.first(), Some(b'D' | b'T' | b'E')) {
        return Err(Error::Unsupported);
    }
    let mut fields = line.splitn(3, |byte| *byte == b' ');
    let mode = fields.next().ok_or(Error::Unavailable)?;
    let size = fields.next().ok_or(Error::Unavailable)?;
    let name = fields.next().ok_or(Error::Unavailable)?;
    if mode.len() != 5
        || mode[0] != b'C'
        || !mode[1..].iter().all(|byte| matches!(byte, b'0'..=b'7'))
        || name.is_empty()
        || name != expected_name
        || !size.iter().all(u8::is_ascii_digit)
    {
        return Err(Error::Unavailable);
    }
    std::str::from_utf8(size)
        .ok()
        .and_then(|size| size.parse().ok())
        .ok_or(Error::Unavailable)
}

fn exit_error(code: u32) -> Error {
    match code {
        66 => Error::NotFound,
        69 => Error::Unsupported,
        73 => Error::Conflict,
        77 => Error::PermissionDenied,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_accepts_exact_sizes_and_names() {
        assert_eq!(parse_header(b"C0644 0 empty", b"empty"), Ok(0));
        assert_eq!(
            parse_header(
                b"C0600 123456 file \xff with spaces",
                b"file \xff with spaces"
            ),
            Ok(123456)
        );
    }

    #[test]
    fn header_rejects_other_names_and_invalid_metadata() {
        for line in [
            b"C0644 1 other".as_slice(),
            b"C0644 1 ../file",
            b"C0964 1 file",
            b"C0644 -1 file",
            b"C0644 18446744073709551616 file",
            b"C0644  file",
        ] {
            assert_eq!(parse_header(line, b"file"), Err(Error::Unavailable));
        }
        for line in [b"D0755 0 dir".as_slice(), b"T123 0 0 0", b"E"] {
            assert_eq!(parse_header(line, b"file"), Err(Error::Unsupported));
        }
    }
}
