// SPDX-License-Identifier: GPL-3.0-only

//! Blocking TCP transport shared by the Redis and MongoDB adapters.
//!
//! The adapters read on an application-owned blocking worker. A short read
//! timeout lets that worker observe cancellation and deadlines without closing
//! the socket from another thread.

use std::{
    io::{Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    path::Path,
    time::{Duration, Instant},
};

use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use termera_domain::Error;

use crate::{CANCEL_POLL_INTERVAL, DatabaseTls, QueryActivity};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Socket {
    stream: Transport,
    handle: TcpStream,
}

enum Transport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Socket {
    pub(crate) fn connect(
        host: &str,
        port: u16,
        tls: DatabaseTls,
        root: Option<&Path>,
        deadline: Instant,
    ) -> Result<Self, Error> {
        if tls == DatabaseTls::Disabled && root.is_some() {
            return Err(Error::InvalidInput);
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(Error::DeadlineExceeded)?;
        let address = (host, port)
            .to_socket_addrs()
            .map_err(|_| Error::Unavailable)?
            .next()
            .ok_or(Error::Unavailable)?;
        let tcp = TcpStream::connect_timeout(&address, remaining.min(CONNECT_TIMEOUT))
            .map_err(|_| Error::Unavailable)?;
        tcp.set_nodelay(true).map_err(|_| Error::Unavailable)?;
        tcp.set_read_timeout(Some(CANCEL_POLL_INTERVAL))
            .map_err(|_| Error::Unavailable)?;
        tcp.set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|_| Error::Unavailable)?;
        let handle = tcp.try_clone().map_err(|_| Error::Unavailable)?;
        let stream = match tls {
            DatabaseTls::Disabled => Transport::Plain(tcp),
            DatabaseTls::Required => {
                let config = std::sync::Arc::new(crate::tls::client_config(root)?);
                let name =
                    ServerName::try_from(host.to_owned()).map_err(|_| Error::InvalidInput)?;
                let connection =
                    ClientConnection::new(config, name).map_err(|_| Error::Unavailable)?;
                Transport::Tls(Box::new(StreamOwned::new(connection, tcp)))
            }
        };
        Ok(Self { stream, handle })
    }

    pub(crate) fn read_exact(
        &mut self,
        mut buffer: &mut [u8],
        activity: &QueryActivity,
    ) -> Result<(), Error> {
        while !buffer.is_empty() {
            match self.stream.read(buffer) {
                Ok(0) => return Err(Error::Unavailable),
                Ok(read) => buffer = &mut buffer[read..],
                Err(error) if retryable(&error) => activity.check()?,
                Err(_) => return Err(Error::Unavailable),
            }
        }
        Ok(())
    }

    pub(crate) fn read_byte(&mut self, activity: &QueryActivity) -> Result<u8, Error> {
        let mut byte = [0_u8; 1];
        self.read_exact(&mut byte, activity)?;
        Ok(byte[0])
    }

    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.stream
            .write_all(bytes)
            .map_err(|_| Error::Unavailable)?;
        self.stream.flush().map_err(|_| Error::Unavailable)
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.handle.shutdown(Shutdown::Both);
    }
}

fn retryable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

impl Read for Transport {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}
