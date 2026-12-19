// SPDX-License-Identifier: GPL-3.0-only

//! SSH client for owned terminal sessions and explicitly configured forwarding.

mod auth;
mod password;
mod scp;
mod sftp;
mod transport;
mod tunnel;
mod x11;

pub use auth::{Authentication, Challenge, ChallengeResponder, Prompt};
pub use password::{PasswordTerminal, PromptPin, reviewed_host_keys};
pub use scp::{ScpFile, ScpFiles};
pub use sftp::{SftpFile, SftpFiles, SftpUpload};
pub use tunnel::{Tunnel, TunnelMode};
pub use x11::{X11Channel, X11Display, X11Forwarding, X11Options};

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use russh::{
    Channel, ChannelMsg, ChannelOpenFailure, ChannelStream, client,
    keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate, ssh_key::Fingerprint},
};
use termera_domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner,
    RequestContext, Session, SshEndpoint, SshFingerprint,
};
use termera_security::SecretStore;
use termera_session::{CHUNK_BYTES, ConnectMode, Connector, PtySize, TerminalTransport, Transport};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf, copy_bidirectional, duplex, join},
    net::TcpStream,
    sync::{Semaphore, mpsc},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use self::transport::{CONNECT_TIMEOUT, ScopedIo, bounded};

const MAX_JUMPS: usize = 4;
const CREDENTIAL_WORKERS: usize = 8;
const CHANNEL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct JumpHost {
    pub profile: ConnectionProfile,
    pub auth: Authentication,
}

#[derive(Clone, Default)]
pub struct SshOptions {
    pub auth: Authentication,
    pub jumps: Vec<JumpHost>,
    /// Request X11 forwarding on the destination session channel. The
    /// connection then exposes `SshConnection::open_x11`.
    pub x11: bool,
}

#[derive(Clone)]
pub struct SshProvider {
    host_keys: Arc<dyn HostKeyStore>,
    credentials: Arc<dyn SecretStore>,
    credential_slots: Arc<Semaphore>,
}

struct DialTarget<'a> {
    endpoint: SshEndpoint,
    pin: SshFingerprint,
    profile: &'a ConnectionProfile,
    user: &'a str,
    auth: &'a Authentication,
}

impl SshProvider {
    pub fn new(host_keys: Arc<dyn HostKeyStore>, credentials: Arc<dyn SecretStore>) -> Self {
        Self {
            host_keys,
            credentials,
            credential_slots: Arc::new(Semaphore::new(CREDENTIAL_WORKERS)),
        }
    }

    /// Resolve any SSH-specific metadata from the owner and the saved profile.
    pub fn connector(
        &self,
        options: impl Fn(Owner, &ConnectionProfile) -> Result<SshOptions, Error> + Send + Sync + 'static,
    ) -> SshConnector {
        SshConnector {
            provider: self.clone(),
            options: Arc::new(options),
        }
    }

    pub async fn connect(
        &self,
        owner: Owner,
        profile: &ConnectionProfile,
        options: &SshOptions,
        stop: &CancellationToken,
    ) -> Result<SshConnection, Error> {
        bounded(
            stop,
            CONNECT_TIMEOUT,
            self.connect_inner(owner, profile, options, stop),
        )
        .await
    }

    async fn connect_inner(
        &self,
        owner: Owner,
        profile: &ConnectionProfile,
        options: &SshOptions,
        stop: &CancellationToken,
    ) -> Result<SshConnection, Error> {
        if options.jumps.len() > MAX_JUMPS {
            return Err(Error::InvalidInput);
        }
        let cancelled = || stop.is_cancelled();
        let request = RequestContext::new(owner, Instant::now() + CONNECT_TIMEOUT, &cancelled);
        let mut route: Vec<DialTarget<'_>> = Vec::with_capacity(options.jumps.len() + 1);
        for (profile, auth) in options
            .jumps
            .iter()
            .map(|hop| (&hop.profile, &hop.auth))
            .chain(std::iter::once((profile, &options.auth)))
        {
            let (host, port, username) = match profile.target() {
                ConnectionTarget::Ssh {
                    host,
                    port,
                    username,
                }
                | ConnectionTarget::X11 {
                    host,
                    port,
                    username,
                } => (host, port, username),
                _ => return Err(Error::InvalidInput),
            };
            let Some(user) = username else {
                return Err(Error::InvalidInput);
            };
            let endpoint = SshEndpoint::new(host, *port)?;
            if route.iter().any(|prior| prior.endpoint == endpoint) {
                return Err(Error::InvalidInput);
            }
            let pin = self
                .host_keys
                .trusted_host_key(request, &endpoint)
                .await?
                .ok_or(Error::SshHostUnknown)?;
            route.push(DialTarget {
                endpoint,
                pin,
                profile,
                user,
                auth,
            });
        }
        let (x11, x11_channels) = if options.x11 {
            let (sender, receiver) = mpsc::unbounded_channel();
            (Some(sender), Some(receiver))
        } else {
            (None, None)
        };
        let config = client_config();
        let mut links: Vec<Link> = Vec::with_capacity(route.len());
        for DialTarget {
            endpoint,
            pin,
            profile,
            user,
            auth,
        } in route
        {
            let io: Box<dyn Transport> = if let Some(previous) = links.last() {
                let channel = previous
                    .handle
                    .channel_open_direct_tcpip(
                        endpoint.host(),
                        endpoint.port().into(),
                        "127.0.0.1",
                        0,
                    )
                    .await
                    .map_err(protocol_error)?;
                Box::new(channel.into_stream())
            } else {
                let socket = TcpStream::connect((endpoint.host(), endpoint.port()))
                    .await
                    .map_err(|_| Error::Unavailable)?;
                Box::new(socket)
            };
            let lifetime = CancellationToken::new();
            let releasing = lifetime.clone().drop_guard();
            let ended = CancellationToken::new();
            let forward = Arc::new(Mutex::new(None));
            let mut handle = client::connect_stream(
                config.clone(),
                ScopedIo::new(io, lifetime),
                Client {
                    pin,
                    forward: forward.clone(),
                    x11: x11.clone(),
                    _ended: ended.clone().drop_guard(),
                },
            )
            .await
            .map_err(ClientError::domain)?;
            self.authenticate(&mut handle, owner, profile, user, auth)
                .await?;
            links.push(Link {
                handle: Arc::new(handle),
                forward,
                ended,
                _releasing: releasing,
            });
        }
        Ok(SshConnection {
            links,
            x11: x11_channels,
        })
    }
}

fn client_config() -> Arc<client::Config> {
    let mut config = client::Config {
        window_size: 256 * 1024,
        channel_buffer_size: 16,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 2,
        ..Default::default()
    };
    config
        .preferred
        .key
        .to_mut()
        .retain(|algorithm| !matches!(algorithm, Algorithm::Rsa { hash: None }));
    Arc::new(config)
}

type Options = dyn Fn(Owner, &ConnectionProfile) -> Result<SshOptions, Error> + Send + Sync;

pub struct SshConnector {
    provider: SshProvider,
    options: Arc<Options>,
}

impl SshConnector {
    async fn dial(
        &self,
        session: Session,
        profile: &ConnectionProfile,
        mode: ConnectMode,
        stop: &CancellationToken,
    ) -> Result<SshConnection, Error> {
        if mode == ConnectMode::Resume || session.capability != Capability::Terminal {
            return Err(Error::Unsupported);
        }
        let options = (self.options)(session.owner, profile)?;
        self.provider
            .connect(session.owner, profile, &options, stop)
            .await
    }
}

impl Connector for SshConnector {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        if matches!(target, ConnectionTarget::Ssh { .. }) {
            &[Capability::Terminal]
        } else if matches!(target, ConnectionTarget::X11 { .. }) {
            &[Capability::RemoteDesktop]
        } else {
            &[]
        }
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            let stop = CancellationToken::new();
            let connection = self.dial(session, profile, mode, &stop).await?;
            Ok(Box::new(connection.open_shell(&stop).await?) as Box<dyn Transport>)
        })
    }

    fn connect_terminal<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, TerminalTransport> {
        Box::pin(async move {
            let stop = CancellationToken::new();
            let connection = self.dial(session, profile, mode, &stop).await?;
            connection.open_resizable_shell(&stop).await
        })
    }
}

struct Forwarded {
    port: u16,
    channels: mpsc::Sender<Channel<client::Msg>>,
}

struct Link {
    handle: Arc<client::Handle<Client>>,
    forward: Arc<Mutex<Option<Forwarded>>>,
    ended: CancellationToken,
    _releasing: DropGuard,
}

struct Client {
    pin: SshFingerprint,
    forward: Arc<Mutex<Option<Forwarded>>>,
    x11: Option<mpsc::UnboundedSender<X11Channel>>,
    _ended: DropGuard,
}

#[derive(Debug)]
enum ClientError {
    Provider(Error),
    Untrusted(SshFingerprint),
}

impl ClientError {
    fn domain(self) -> Error {
        match self {
            Self::Provider(error) => error,
            Self::Untrusted(_) => Error::SshHostUnknown,
        }
    }
}

impl From<russh::Error> for ClientError {
    fn from(error: russh::Error) -> Self {
        Self::Provider(protocol_error(error))
    }
}

fn protocol_error(error: russh::Error) -> Error {
    match error {
        russh::Error::NoCommonAlgo { .. } | russh::Error::UnsupportedAuthMethod => {
            Error::Unsupported
        }
        russh::Error::WrongServerSig
        | russh::Error::RequestDenied
        | russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => {
            Error::PermissionDenied
        }
        russh::Error::ConnectionTimeout | russh::Error::KeepaliveTimeout => Error::DeadlineExceeded,
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ResourceShortage) => {
            Error::ResourceExhausted
        }
        _ => Error::Unavailable,
    }
}

fn fingerprint(key: &PublicKey) -> SshFingerprint {
    key.fingerprint(HashAlg::Sha256)
        .as_bytes()
        .try_into()
        .expect("SHA-256 digest length")
}

/// Decode a SHA256 fingerprint supplied by the endpoint's operator.
pub fn parse_fingerprint(value: &str) -> Result<SshFingerprint, Error> {
    value
        .parse::<Fingerprint>()
        .map_err(|_| Error::InvalidInput)?
        .as_bytes()
        .try_into()
        .map_err(|_| Error::InvalidInput)
}

pub fn format_fingerprint(value: SshFingerprint) -> String {
    Fingerprint::Sha256(value).to_string()
}

/// Read the offered fingerprint from a direct endpoint for independent verification.
/// The handshake stops before authentication and the result does not change trust.
pub async fn inspect_host_key(
    endpoint: &SshEndpoint,
    stop: &CancellationToken,
) -> Result<SshFingerprint, Error> {
    bounded(stop, CONNECT_TIMEOUT, async {
        let socket = TcpStream::connect((endpoint.host(), endpoint.port()))
            .await
            .map_err(|_| Error::Unavailable)?;
        let lifetime = CancellationToken::new();
        let _release = lifetime.clone().drop_guard();
        match client::connect_stream(
            client_config(),
            ScopedIo::new(socket, lifetime),
            HostKeyProbe,
        )
        .await
        {
            Err(ClientError::Untrusted(observed)) => Ok(observed),
            Err(error) => Err(error.domain()),
            Ok(_) => Err(Error::Internal),
        }
    })
    .await
}

struct HostKeyProbe;

impl client::Handler for HostKeyProbe {
    type Error = ClientError;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, ClientError> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Err(ClientError::Provider(Error::Unsupported));
        };
        Err(ClientError::Untrusted(fingerprint(key)))
    }
}

macro_rules! reject_channel {
    ($name:ident $(, $argument:ident: $type:ty)*) => {
        async fn $name(&mut self, _: Channel<client::Msg>, $($argument: $type,)* _: client::ChannelOpenHandle, _: &mut client::Session) -> Result<(), ClientError> {
            Ok(())
        }
    };
}

impl client::Handler for Client {
    type Error = ClientError;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, ClientError> {
        match key {
            PublicKeyOrCertificate::PublicKey { key, .. } if fingerprint(key) == self.pin => {
                Ok(true)
            }
            _ => Err(ClientError::Provider(Error::SshHostKeyChanged)),
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        address: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), ClientError> {
        // An unsolicited channel must never cause a local socket to be opened.
        let target = self
            .forward
            .lock()
            .map_err(|_| ClientError::Provider(Error::Internal))?
            .as_ref()
            .filter(|forward| u32::from(forward.port) == port && address == "127.0.0.1")
            .map(|forward| forward.channels.clone());
        if let Some(sender) = target
            && let Ok(permit) = sender.try_reserve()
        {
            reply.accept().await;
            permit.send(channel);
        }
        Ok(())
    }

    reject_channel!(server_channel_open_forwarded_streamlocal, _path: &str);
    reject_channel!(server_channel_open_agent_forward);
    reject_channel!(server_channel_open_session);
    reject_channel!(server_channel_open_direct_tcpip, _host: &str, _port: u32, _origin: &str, _origin_port: u32);
    reject_channel!(server_channel_open_direct_streamlocal, _path: &str);
    async fn server_channel_open_x11(
        &mut self,
        channel: Channel<client::Msg>,
        originator_address: &str,
        originator_port: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), ClientError> {
        if let Some(sender) = &self.x11
            && !sender.is_closed()
        {
            reply.accept().await;
            let _ = sender.send(X11Channel::new(
                originator_address.to_owned(),
                originator_port,
                channel,
            ));
        }
        Ok(())
    }

    async fn disconnected(
        &mut self,
        _: client::DisconnectReason<Self::Error>,
    ) -> Result<(), ClientError> {
        if let Ok(mut route) = self.forward.lock() {
            route.take();
        }
        Ok(())
    }
}

pub struct SshConnection {
    links: Vec<Link>,
    x11: Option<mpsc::UnboundedReceiver<X11Channel>>,
}

impl SshConnection {
    fn link(&self) -> &Link {
        self.links
            .last()
            .expect("SSH route includes the destination")
    }

    async fn exec_channel(
        &self,
        stop: &CancellationToken,
        command: Vec<u8>,
    ) -> Result<Channel<client::Msg>, Error> {
        bounded(stop, CHANNEL_TIMEOUT, async {
            let mut channel = self
                .link()
                .handle
                .channel_open_session()
                .await
                .map_err(protocol_error)?;
            channel.exec(true, command).await.map_err(protocol_error)?;
            request_reply(&mut channel).await?;
            Ok(channel)
        })
        .await
    }

    async fn shell_channel(&self, stop: &CancellationToken) -> Result<Channel<client::Msg>, Error> {
        bounded(stop, CHANNEL_TIMEOUT, async {
            let mut channel = self
                .link()
                .handle
                .channel_open_session()
                .await
                .map_err(protocol_error)?;
            channel
                .request_pty(true, "xterm-256color", 80, 24, 0, 0, &[])
                .await
                .map_err(protocol_error)?;
            request_reply(&mut channel).await?;
            channel.request_shell(true).await.map_err(protocol_error)?;
            request_reply(&mut channel).await?;
            Ok(channel)
        })
        .await
    }

    pub async fn open_shell(self, stop: &CancellationToken) -> Result<SshChannel, Error> {
        let channel = self.shell_channel(stop).await?;
        Ok(SshChannel {
            stream: channel.into_stream(),
            _connection: Arc::new(self),
        })
    }

    async fn open_resizable_shell(
        self,
        stop: &CancellationToken,
    ) -> Result<TerminalTransport, Error> {
        let (mut incoming, requests) = self.shell_channel(stop).await?.split();
        let requests = Arc::new(requests);
        let outgoing = requests.make_writer();
        let (io, mut bridge) = duplex(CHUNK_BYTES * 2);
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        tokio::spawn(async move {
            let _connection = self;
            let mut channel = join(incoming.make_reader(), outgoing);
            tokio::select! {
                biased;
                _ = stopped.cancelled() => {},
                _ = copy_bidirectional(&mut channel, &mut bridge) => {},
            }
        });
        let io = Box::new(ScopedIo::owned(io, stop.clone()));
        Ok(TerminalTransport {
            io,
            resize_pty: Some(Box::new(move |size: PtySize| {
                let requests = requests.clone();
                let stop = stop.clone();
                Box::pin(async move {
                    bounded(&stop, CHANNEL_TIMEOUT, async {
                        requests
                            .window_change(
                                size.columns.into(),
                                size.rows.into(),
                                size.width_px,
                                size.height_px,
                            )
                            .await
                            .map_err(protocol_error)
                    })
                    .await
                })
            })),
        })
    }

    /// The file provider owns SFTP framing and transfer policy.
    pub async fn open_sftp(self, stop: &CancellationToken) -> Result<SshChannel, Error> {
        Arc::new(self).sftp_channel(stop).await
    }

    async fn sftp_channel(self: Arc<Self>, stop: &CancellationToken) -> Result<SshChannel, Error> {
        let channel = bounded(stop, CHANNEL_TIMEOUT, async {
            let mut channel = self
                .link()
                .handle
                .channel_open_session()
                .await
                .map_err(protocol_error)?;
            channel
                .request_subsystem(true, "sftp")
                .await
                .map_err(protocol_error)?;
            request_reply(&mut channel).await?;
            Ok(channel)
        })
        .await?;
        Ok(SshChannel {
            stream: channel.into_stream(),
            _connection: self,
        })
    }
}

async fn request_reply(channel: &mut Channel<client::Msg>) -> Result<(), Error> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(Error::PermissionDenied),
            None | Some(ChannelMsg::Close | ChannelMsg::Eof) => return Err(Error::Unavailable),
            _ => {}
        }
    }
}

/// The channel keeps its SSH route open until the application releases it.
pub struct SshChannel {
    stream: ChannelStream<client::Msg>,
    _connection: Arc<SshConnection>,
}

impl AsyncRead for SshChannel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for SshChannel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
