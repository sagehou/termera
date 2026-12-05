// SPDX-License-Identifier: GPL-3.0-only

use std::{
    net::SocketAddr,
    sync::{Arc, atomic::{AtomicUsize, Ordering}},
};

use futures_util::future::BoxFuture;
use smb::{EncryptedHeader, Header, transport::{SmbTransport, SmbTransportRead, SmbTransportWrite, TransportError}};
use termera_domain::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, tcp::{OwnedReadHalf, OwnedWriteHalf}},
};

const MAX_HANDSHAKE_FRAME: usize = 128 * 1024;
pub(super) const SMB_ENVELOPE_BYTES: usize = Header::STRUCT_SIZE + EncryptedHeader::STRUCTURE_SIZE;

#[derive(Clone)]
pub(super) struct FrameLimit(Arc<AtomicUsize>);

impl FrameLimit {
    pub(super) fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(MAX_HANDSHAKE_FRAME)))
    }

    pub(super) fn set(&self, bytes: usize) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    pub(super) fn exceeded(&self) -> bool {
        self.0.load(Ordering::Relaxed) == 0
    }

    pub(super) fn map_error(&self, error: smb::Error) -> Error {
        if self.exceeded() {
            Error::ResourceExhausted
        } else {
            super::smb_error(error)
        }
    }

    pub(super) fn body_len(&self, header: [u8; 4]) -> Result<usize, TransportError> {
        let len = u32::from_be_bytes(header) as usize;
        if header[0] != 0 || len < Header::STRUCT_SIZE {
            return Err(TransportError::NotConnected);
        }
        if len > self.0.load(Ordering::Relaxed) {
            self.set(0);
            return Err(TransportError::NotConnected);
        }
        Ok(len)
    }
}

type TransportFuture<'a, T> = BoxFuture<'a, Result<T, TransportError>>;

pub(super) struct BoundedTcp {
    reader: Reader,
    writer: Writer,
}

impl BoundedTcp {
    pub(super) fn new(socket: TcpStream, limit: FrameLimit) -> Self {
        let (reader, writer) = socket.into_split();
        Self { reader: Reader(reader, limit), writer: Writer(writer) }
    }
}

impl SmbTransport for BoundedTcp {
    fn connect<'a>(&'a mut self, _: &'a str, _: SocketAddr) -> TransportFuture<'a, ()> {
        Box::pin(async { Err(TransportError::AlreadyConnected) })
    }

    fn default_port(&self) -> u16 {
        445
    }

    fn split(self: Box<Self>) -> Result<(Box<dyn SmbTransportRead>, Box<dyn SmbTransportWrite>), TransportError> {
        Ok((Box::new(self.reader), Box::new(self.writer)))
    }

    fn remote_address(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.reader.0.peer_addr()?)
    }
}

impl SmbTransportRead for BoundedTcp {
    fn receive_exact<'a>(&'a mut self, buffer: &'a mut [u8]) -> TransportFuture<'a, ()> {
        self.reader.receive_exact(buffer)
    }

    fn receive(&mut self) -> TransportFuture<'_, Vec<u8>> {
        self.reader.receive()
    }
}

impl SmbTransportWrite for BoundedTcp {
    fn send_raw<'a>(&'a mut self, bytes: &'a [u8]) -> TransportFuture<'a, ()> {
        self.writer.send_raw(bytes)
    }
}

struct Reader(OwnedReadHalf, FrameLimit);

impl SmbTransportRead for Reader {
    fn receive_exact<'a>(&'a mut self, buffer: &'a mut [u8]) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            self.0.read_exact(buffer).await.map_err(|_| TransportError::NotConnected)?;
            Ok(())
        })
    }

    fn receive(&mut self) -> TransportFuture<'_, Vec<u8>> {
        Box::pin(async move {
            let mut header = [0; 4];
            self.receive_exact(&mut header).await?;
            let mut message = vec![0; self.1.body_len(header)?];
            self.receive_exact(&mut message).await?;
            Ok(message)
        })
    }
}

struct Writer(OwnedWriteHalf);

impl SmbTransportWrite for Writer {
    fn send_raw<'a>(&'a mut self, bytes: &'a [u8]) -> TransportFuture<'a, ()> {
        Box::pin(async move { self.0.write_all(bytes).await.map_err(|_| TransportError::NotConnected) })
    }
}
