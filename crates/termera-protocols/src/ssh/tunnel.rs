// SPDX-License-Identifier: GPL-3.0-only

use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU16,
    sync::Arc,
};

use russh::{Channel, client};
use termera_domain::{Error, SshEndpoint};
use tokio::{
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{CHANNEL_TIMEOUT, Client, Forwarded, SshConnection, bounded, protocol_error};

const LISTEN_HOST: &str = "127.0.0.1";
const MAX_FLOWS: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TunnelMode {
    Local { port: u16, destination: SshEndpoint },
    Remote { port: u16, destination: SocketAddr },
    Dynamic { port: u16 },
}

pub struct Tunnel {
    address: SocketAddr,
    stop: CancellationToken,
    _drop_stop: DropGuard,
    worker: JoinHandle<Result<(), Error>>,
}

impl Tunnel {
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    pub async fn close(self) -> Result<(), Error> {
        self.stop.cancel();
        self.worker.await.map_err(|_| Error::Internal)?
    }
}

impl SshConnection {
    /// Open a loopback listener. Port zero requests an allocated port.
    /// The route stays owned by the tunnel until it finishes or is closed.
    pub async fn forward(
        self,
        mode: TunnelMode,
        stop: &CancellationToken,
    ) -> Result<Tunnel, Error> {
        let (port, source) = bounded(stop, CHANNEL_TIMEOUT, self.prepare_tunnel(mode)).await?;
        let stop = stop.child_token();
        let shutdown = stop.clone();
        let worker = tokio::spawn(async move { drive(self, source, port, shutdown).await });
        Ok(Tunnel {
            address: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            _drop_stop: stop.clone().drop_guard(),
            stop,
            worker,
        })
    }

    async fn prepare_tunnel(&self, mode: TunnelMode) -> Result<(u16, Source), Error> {
        let (port, destination) = match mode {
            TunnelMode::Local { port, destination } => (port, Some(destination)),
            TunnelMode::Dynamic { port } => (port, None),
            TunnelMode::Remote { port, destination } => {
                let reply = self
                    .link()
                    .handle
                    .tcpip_forward(LISTEN_HOST, port.into())
                    .await
                    .map_err(protocol_error)?;
                let port = match (port, reply) {
                    (0, 1..=65535) => reply as u16,
                    (port, 0) if port != 0 => port,
                    _ => return Err(Error::Unavailable),
                };
                let (channels, receiver) = mpsc::channel(MAX_FLOWS);
                *self.link().forward.lock().map_err(|_| Error::Internal)? =
                    Some(Forwarded { port, channels });
                return Ok((
                    port,
                    Source::Remote {
                        receiver,
                        destination,
                    },
                ));
            }
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| Error::Unavailable)?;
        let port = listener
            .local_addr()
            .map_err(|_| Error::Unavailable)?
            .port();
        Ok((
            port,
            Source::Local {
                listener,
                destination,
            },
        ))
    }
}

enum Source {
    Local {
        listener: TcpListener,
        destination: Option<SshEndpoint>,
    },
    Remote {
        receiver: mpsc::Receiver<Channel<client::Msg>>,
        destination: SocketAddr,
    },
}

enum Flow {
    Local {
        socket: TcpStream,
        peer: SocketAddr,
        destination: Option<SshEndpoint>,
    },
    Remote {
        channel: Channel<client::Msg>,
        destination: SocketAddr,
    },
}

impl Source {
    async fn next(&mut self) -> Result<Flow, Error> {
        match self {
            Self::Local {
                listener,
                destination,
            } => {
                let (socket, peer) = listener.accept().await.map_err(|_| Error::Unavailable)?;
                Ok(Flow::Local {
                    socket,
                    peer,
                    destination: destination.clone(),
                })
            }
            Self::Remote {
                receiver,
                destination,
            } => {
                let channel = receiver.recv().await.ok_or(Error::Unavailable)?;
                Ok(Flow::Remote {
                    channel,
                    destination: *destination,
                })
            }
        }
    }
}

async fn drive(
    connection: SshConnection,
    mut source: Source,
    port: u16,
    stop: CancellationToken,
) -> Result<(), Error> {
    let link = connection.link();
    let remote = matches!(source, Source::Remote { .. });
    let mut flows = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break Ok(()),
            _ = link.ended.cancelled() => break Err(Error::Unavailable),
            _ = flows.join_next(), if !flows.is_empty() => {},
            flow = source.next(), if flows.len() < MAX_FLOWS => match flow {
                Ok(flow) => {
                    let handle = link.handle.clone();
                    flows.spawn(async move { transfer(handle, flow).await });
                }
                Err(error) => break Err(error),
            },
        }
    };
    if remote {
        link.forward.lock().map_err(|_| Error::Internal)?.take();
    }
    drop(source);
    flows.shutdown().await;
    if remote && !link.ended.is_cancelled() {
        timeout(
            CHANNEL_TIMEOUT,
            link.handle.cancel_tcpip_forward(LISTEN_HOST, port.into()),
        )
        .await
        .map_err(|_| Error::DeadlineExceeded)?
        .map_err(protocol_error)?;
    }
    result
}

async fn transfer(handle: Arc<client::Handle<Client>>, flow: Flow) -> io::Result<()> {
    match flow {
        Flow::Remote {
            channel,
            destination,
        } => {
            let socket = timeout(CHANNEL_TIMEOUT, TcpStream::connect(destination)).await??;
            relay(socket, channel.into_stream()).await
        }
        Flow::Local {
            mut socket,
            peer,
            destination,
        } => {
            let dynamic = destination.is_none();
            let destination = match destination {
                Some(destination) => destination,
                None => timeout(CHANNEL_TIMEOUT, socks_connect(&mut socket)).await??,
            };
            let channel = timeout(
                CHANNEL_TIMEOUT,
                handle.channel_open_direct_tcpip(
                    destination.host(),
                    destination.port().into(),
                    peer.ip().to_string(),
                    peer.port().into(),
                ),
            )
            .await;
            let channel = match channel {
                Ok(Ok(channel)) => channel,
                Ok(Err(err)) => {
                    if dynamic {
                        let reply = match protocol_error(err) {
                            Error::PermissionDenied => 2,
                            Error::Unavailable => 4,
                            _ => 1,
                        };
                        timeout(CHANNEL_TIMEOUT, socks_reply(&mut socket, reply)).await??;
                    }
                    return Err(io::ErrorKind::ConnectionRefused.into());
                }
                Err(_) => {
                    if dynamic {
                        timeout(CHANNEL_TIMEOUT, socks_reply(&mut socket, 4)).await??;
                    }
                    return Err(io::ErrorKind::TimedOut.into());
                }
            };
            if dynamic {
                timeout(CHANNEL_TIMEOUT, socks_reply(&mut socket, 0)).await??;
            }
            relay(socket, channel.into_stream()).await
        }
    }
}

async fn relay(a: impl AsyncRead + AsyncWrite, b: impl AsyncRead + AsyncWrite) -> io::Result<()> {
    let (a_read, a_write) = io::split(a);
    let (b_read, b_write) = io::split(b);
    tokio::try_join!(
        copy_direction(a_read, b_write),
        copy_direction(b_read, a_write)
    )?;
    Ok(())
}

async fn copy_direction(
    mut read: impl AsyncRead + Unpin,
    mut write: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let length = read.read(&mut buffer).await?;
        if length == 0 {
            return timeout(CHANNEL_TIMEOUT, write.shutdown()).await?;
        }
        timeout(CHANNEL_TIMEOUT, write.write_all(&buffer[..length])).await??;
    }
}

async fn socks_connect(socket: &mut TcpStream) -> io::Result<SshEndpoint> {
    let mut greeting = [0; 2];
    socket.read_exact(&mut greeting).await?;
    if greeting[0] != 5 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut methods = [0; 255];
    let methods = &mut methods[..usize::from(greeting[1])];
    socket.read_exact(methods).await?;
    if !methods.contains(&0) {
        socket.write_all(&[5, 255]).await?;
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    socket.write_all(&[5, 0]).await?;
    let mut header = [0; 4];
    socket.read_exact(&mut header).await?;
    if header[0] != 5 || header[2] != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if header[1] != 1 {
        socks_reply(socket, 7).await?;
        return Err(io::ErrorKind::Unsupported.into());
    }
    let host = match header[3] {
        1 => {
            let mut octets = [0; 4];
            socket.read_exact(&mut octets).await?;
            Ipv4Addr::from(octets).to_string()
        }
        3 => {
            let mut name = [0; 255];
            let length = usize::from(socket.read_u8().await?);
            socket.read_exact(&mut name[..length]).await?;
            let Ok(name) = std::str::from_utf8(&name[..length]) else {
                socks_reply(socket, 4).await?;
                return Err(io::ErrorKind::InvalidData.into());
            };
            name.to_owned()
        }
        4 => {
            let mut octets = [0; 16];
            socket.read_exact(&mut octets).await?;
            Ipv6Addr::from(octets).to_string()
        }
        _ => {
            socks_reply(socket, 8).await?;
            return Err(io::ErrorKind::Unsupported.into());
        }
    };
    let destination = NonZeroU16::new(socket.read_u16().await?)
        .and_then(|port| SshEndpoint::new(&host, port).ok());
    if let Some(destination) = destination {
        Ok(destination)
    } else {
        socks_reply(socket, 4).await?;
        Err(io::ErrorKind::InvalidData.into())
    }
}

async fn socks_reply(socket: &mut TcpStream, status: u8) -> io::Result<()> {
    socket.write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0]).await
}
