// SPDX-License-Identifier: GPL-3.0-only

//! A small WebSocket client for the Kubernetes exec subprotocol.
//!
//! The adapter needs exactly one thing from RFC 6455: a binary, client-masked
//! message channel that multiplexes stdin, stdout, stderr and the exit status
//! (`v5.channel.k8s.io`). The implementation rejects anything it does not
//! understand instead of guessing, bounds every message, and answers a close or
//! ping frame so a proxy does not hold the connection open.

use base64::Engine;
use sha1::{Digest, Sha1};
use termera_domain::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::http::{Client, Request, Stream, Watch};

const WEBSOCKET_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const BASE64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Maximum payload accepted in one WebSocket message.
pub(crate) const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

const OP_CONTINUATION: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_BINARY: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

/// One channel of the Kubernetes exec protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExecChannel {
    Stdin,
    Stdout,
    Stderr,
    Error,
    Resize,
}

impl ExecChannel {
    pub(crate) fn parse(byte: u8) -> Result<Self, Error> {
        match byte {
            0 => Ok(Self::Stdin),
            1 => Ok(Self::Stdout),
            2 => Ok(Self::Stderr),
            3 => Ok(Self::Error),
            4 => Ok(Self::Resize),
            _ => Err(Error::Unsupported),
        }
    }

    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::Stdin => 0,
            Self::Stdout => 1,
            Self::Stderr => 2,
            Self::Error => 3,
            Self::Resize => 4,
        }
    }
}

/// Perform the upgrade handshake and return the framed connection.
pub(crate) async fn open(
    client: &Client,
    path: &str,
    authorization: Option<&str>,
    watch: Watch<'_>,
) -> Result<(WsWriteHalf, WsReadHalf), Error> {
    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
    let key = BASE64.encode(nonce);
    let headers = vec![
        ("Upgrade", "websocket".to_owned()),
        ("Connection", "Upgrade".to_owned()),
        ("Sec-WebSocket-Key", key.clone()),
        ("Sec-WebSocket-Version", "13".to_owned()),
        (
            "Sec-WebSocket-Protocol",
            "v5.channel.k8s.io".to_owned(),
        ),
    ];
    let mut owned = headers;
    if let Some(authorization) = authorization {
        owned.push(("Authorization", authorization.to_owned()));
    }
    let borrowed: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let request = Request {
        method: "GET",
        path,
        headers: &borrowed,
        body: None,
    };
    let response = client.send(request, watch).await?;
    if !response.is_upgrade() {
        return Err(Error::Unsupported);
    }
    let expected = BASE64.encode(Sha1::digest(format!("{key}{WEBSOCKET_GUID}").as_bytes()));
    match response.header("sec-websocket-accept") {
        Some(value) if value.trim() == expected => {}
        _ => return Err(Error::Unavailable),
    }
    let (stream, leftover) = response.into_parts();
    Ok(split(stream, leftover))
}

/// The writing half of an upgraded cluster connection.
pub(crate) type WsWriteHalf = WsWriter<tokio::io::WriteHalf<Stream>>;
/// The reading half of an upgraded cluster connection.
pub(crate) type WsReadHalf = WsReader<tokio::io::ReadHalf<Stream>>;

/// What the reader observed on the wire.
pub(crate) enum WsEvent {
    Message(Vec<u8>),
    Ping(Vec<u8>),
    Closed,
}

/// The writing half of a framed connection.
pub(crate) struct WsWriter<S> {
    stream: S,
    closed: bool,
}

impl<S: AsyncWrite + Unpin> WsWriter<S> {
    /// Send one binary message with the client mask required by the protocol.
    pub(crate) async fn write_binary(&mut self, payload: &[u8]) -> Result<(), Error> {
        if payload.len() > MAX_MESSAGE_BYTES {
            return Err(Error::ResourceExhausted);
        }
        self.write_frame(OP_BINARY, payload).await
    }

    pub(crate) async fn write_pong(&mut self, payload: &[u8]) -> Result<(), Error> {
        self.write_frame(OP_PONG, payload).await
    }

    pub(crate) async fn write_close(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.write_frame(OP_CLOSE, &[0x03, 0xe8]).await
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), Error> {
        if payload.len() > MAX_MESSAGE_BYTES {
            return Err(Error::ResourceExhausted);
        }
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        let mut mask = [0_u8; 4];
        getrandom::fill(&mut mask).map_err(|_| Error::Unavailable)?;
        frame.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % 4]);
        }
        self.stream
            .write_all(&frame)
            .await
            .map_err(|_| Error::Unavailable)?;
        self.stream.flush().await.map_err(|_| Error::Unavailable)?;
        Ok(())
    }
}

/// The reading half of a framed connection.
pub(crate) struct WsReader<S> {
    stream: S,
    buffer: Vec<u8>,
}

impl<S: AsyncRead + Unpin> WsReader<S> {
    /// Read the next event. A message is reassembled from its fragments.
    pub(crate) async fn next_event(&mut self) -> Result<WsEvent, Error> {
        let mut message = Vec::new();
        let mut assembling = false;
        loop {
            let (fin, opcode, payload) = self.read_frame().await?;
            match opcode {
                OP_BINARY | OP_TEXT => {
                    if assembling {
                        return Err(Error::Unavailable);
                    }
                    if fin {
                        return Ok(WsEvent::Message(payload));
                    }
                    assembling = true;
                    message = payload;
                }
                OP_CONTINUATION => {
                    if !assembling {
                        return Err(Error::Unavailable);
                    }
                    if message.len().saturating_add(payload.len()) > MAX_MESSAGE_BYTES {
                        return Err(Error::ResourceExhausted);
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return Ok(WsEvent::Message(std::mem::take(&mut message)));
                    }
                }
                OP_PING => return Ok(WsEvent::Ping(payload)),
                OP_PONG => {}
                OP_CLOSE => return Ok(WsEvent::Closed),
                _ => return Err(Error::Unsupported),
            }
        }
    }

    async fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), Error> {
        let header = self.read_exact(2).await?;
        let fin = header[0] & 0x80 != 0;
        if header[0] & 0x70 != 0 {
            return Err(Error::Unsupported);
        }
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let length = match header[1] & 0x7f {
            126 => {
                let bytes = self.read_exact(2).await?;
                u64::from(u16::from_be_bytes([bytes[0], bytes[1]]))
            }
            127 => {
                let bytes = self.read_exact(8).await?;
                u64::from_be_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ])
            }
            length => u64::from(length),
        };
        if length > MAX_MESSAGE_BYTES as u64 {
            return Err(Error::ResourceExhausted);
        }
        let mut mask = [0_u8; 4];
        if masked {
            mask.copy_from_slice(&self.read_exact(4).await?);
        }
        let mut payload = self.read_exact(length as usize).await?;
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        Ok((fin, opcode, payload))
    }

    async fn read_exact(&mut self, length: usize) -> Result<Vec<u8>, Error> {
        while self.buffer.len() < length {
            let mut chunk = [0_u8; 4096];
            let read = self
                .stream
                .read(&mut chunk)
                .await
                .map_err(|_| Error::Unavailable)?;
            if read == 0 {
                return Err(Error::Unavailable);
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        Ok(self.buffer.drain(..length).collect())
    }
}

/// Split a framed connection into its reading and writing halves.
pub(crate) fn split(stream: Stream, leftover: Vec<u8>) -> (WsWriteHalf, WsReadHalf) {
    let (read, write) = tokio::io::split(stream);
    (
        WsWriter {
            stream: write,
            closed: false,
        },
        WsReader {
            stream: read,
            buffer: leftover,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, duplex};

    fn server_frame(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.push(if fin { 0x80 | opcode } else { opcode });
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        frame
    }

    fn halves(
        stream: DuplexStream,
    ) -> (
        WsWriter<tokio::io::WriteHalf<DuplexStream>>,
        WsReader<tokio::io::ReadHalf<DuplexStream>>,
    ) {
        let (read, write) = tokio::io::split(stream);
        (
            WsWriter {
                stream: write,
                closed: false,
            },
            WsReader {
                stream: read,
                buffer: Vec::new(),
            },
        )
    }

    fn unmask(frame: &[u8]) -> (u8, Vec<u8>) {
        let opcode = frame[0] & 0x0f;
        assert_ne!(frame[1] & 0x80, 0, "client frames are masked");
        let length = (frame[1] & 0x7f) as usize;
        assert!(length < 126);
        let mask = &frame[2..6];
        let payload: Vec<u8> = frame[6..6 + length]
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4])
            .collect();
        (opcode, payload)
    }

    #[tokio::test]
    async fn messages_are_reassembled_and_pings_are_reported() {
        let (client, mut server) = duplex(4096);
        let (mut writer, mut reader) = halves(client);
        let mut bytes = server_frame(OP_PING, true, b"ping");
        bytes.extend_from_slice(&server_frame(OP_BINARY, false, b"hel"));
        bytes.extend_from_slice(&server_frame(OP_CONTINUATION, true, b"lo"));
        server.write_all(&bytes).await.unwrap();

        let WsEvent::Ping(payload) = reader.next_event().await.unwrap() else {
            panic!("expected a ping");
        };
        assert_eq!(payload, b"ping".to_vec());
        writer.write_pong(&payload).await.unwrap();
        let mut pong = [0_u8; 64];
        let read = server.read(&mut pong).await.unwrap();
        let (opcode, payload) = unmask(&pong[..read]);
        assert_eq!(opcode, OP_PONG);
        assert_eq!(payload, b"ping".to_vec());

        let WsEvent::Message(message) = reader.next_event().await.unwrap() else {
            panic!("expected a message");
        };
        assert_eq!(message, b"hello".to_vec());
    }

    #[tokio::test]
    async fn client_messages_are_masked_and_bounded() {
        let (client, mut server) = duplex(4096);
        let (mut writer, _reader) = halves(client);
        writer.write_binary(b"stdin").await.unwrap();
        let mut frame = [0_u8; 64];
        let read = server.read(&mut frame).await.unwrap();
        let (opcode, payload) = unmask(&frame[..read]);
        assert_eq!(opcode, OP_BINARY);
        assert_eq!(payload, b"stdin".to_vec());
        let oversized = vec![0_u8; MAX_MESSAGE_BYTES + 1];
        assert_eq!(
            writer.write_binary(&oversized).await,
            Err(Error::ResourceExhausted)
        );
    }

    #[tokio::test]
    async fn a_close_frame_ends_the_stream() {
        let (client, mut server) = duplex(4096);
        let (mut writer, mut reader) = halves(client);
        server
            .write_all(&server_frame(OP_CLOSE, true, &[0x03, 0xe8]))
            .await
            .unwrap();
        assert!(matches!(reader.next_event().await.unwrap(), WsEvent::Closed));
        writer.write_close().await.unwrap();
        let mut frame = [0_u8; 16];
        let read = server.read(&mut frame).await.unwrap();
        assert_eq!(frame[0] & 0x0f, OP_CLOSE);
        assert!(read >= 2);
        writer.write_close().await.unwrap();
    }

    #[tokio::test]
    async fn reserved_bits_and_unknown_opcodes_are_refused() {
        let (client, mut server) = duplex(4096);
        let (_writer, mut reader) = halves(client);
        server.write_all(&[0xf1, 0x00]).await.unwrap();
        assert_eq!(reader.next_event().await.err(), Some(Error::Unsupported));

        let (client, mut server) = duplex(4096);
        let (_writer, mut reader) = halves(client);
        server
            .write_all(&server_frame(0x3, true, b"text"))
            .await
            .unwrap();
        assert_eq!(reader.next_event().await.err(), Some(Error::Unsupported));
    }

    #[test]
    fn exec_channels_match_the_kubectl_protocol() {
        assert_eq!(ExecChannel::parse(0).unwrap(), ExecChannel::Stdin);
        assert_eq!(ExecChannel::parse(3).unwrap(), ExecChannel::Error);
        assert_eq!(ExecChannel::Resize.code(), 4);
        assert_eq!(ExecChannel::parse(7), Err(Error::Unsupported));
    }
}
