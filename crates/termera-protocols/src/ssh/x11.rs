// SPDX-License-Identifier: GPL-3.0-only

//! X11 forwarding over an SSH session channel (RFC 4254 section 6.3).
//!
//! The SSH server opens `x11` channels when a remote X11 client connects. This
//! module exposes those channels and bridges each one to a local X server. The
//! cookie sent in `x11-req` is a fresh fake cookie; per the RFC the SSH server
//! checks and replaces it with the real local cookie before the X11 connection
//! reaches the server.
//!
//! The bridge is deliberately protocol-agnostic: it forwards the X11 byte
//! stream and does not parse or log X11 payloads.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use russh::{Channel, ChannelMsg, client};
use termera_domain::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf, copy_bidirectional},
    net::TcpStream,
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
use tokio::net::UnixStream;

use super::{SshConnection, protocol_error, request_reply};

const X11_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const X11_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const X11_MAX_CHANNELS: usize = 8;
const MAX_DISPLAY: u32 = 63;
const MAX_SCREEN: u32 = 255;

/// The remote screen requested in `x11-req`. X11 clients normally use screen 0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct X11Options {
    pub screen: u32,
    pub single_connection: bool,
}

impl Default for X11Options {
    fn default() -> Self {
        Self {
            screen: 0,
            single_connection: false,
        }
    }
}

impl X11Options {
    pub fn new(screen: u32) -> Result<Self, Error> {
        if screen > MAX_SCREEN {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            screen,
            ..Self::default()
        })
    }

    pub const fn single_connection(mut self) -> Self {
        self.single_connection = true;
        self
    }
}

/// A local X server address. `:0` selects the Unix socket on Unix; a
/// `host:display` form selects TCP port 6000 + display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct X11Display {
    host: Option<String>,
    display: u32,
    screen: u32,
    explicit_port: Option<u16>,
}

impl X11Display {
    pub fn parse(value: &str) -> Result<Self, Error> {
        let value = value.trim();
        if value.is_empty()
            || value.len() > 255
            || value
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(Error::InvalidInput);
        }
        let (host, rest) = if let Some(rest) = value.strip_prefix(':') {
            (None, rest)
        } else if let Some(rest) = value.strip_prefix("unix:") {
            (None, rest)
        } else {
            let (host, rest) = value.split_once(':').ok_or(Error::InvalidInput)?;
            if host.is_empty() || host.contains(['/', '\\', '@']) {
                return Err(Error::InvalidInput);
            }
            (Some(host.to_owned()), rest)
        };
        let (display, screen) = match rest.split_once('.') {
            Some((display, screen)) => (
                display.parse::<u32>().map_err(|_| Error::InvalidInput)?,
                screen.parse::<u32>().map_err(|_| Error::InvalidInput)?,
            ),
            None => (rest.parse::<u32>().map_err(|_| Error::InvalidInput)?, 0),
        };
        if display > MAX_DISPLAY || screen > MAX_SCREEN {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            host,
            display,
            screen,
            explicit_port: None,
        })
    }

    /// A custom TCP endpoint, for example a local X proxy or a test server.
    pub fn tcp(host: impl Into<String>, port: u16) -> Result<Self, Error> {
        let host = host.into();
        if host.is_empty()
            || port == 0
            || host
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            host: Some(host),
            display: 0,
            screen: 0,
            explicit_port: Some(port),
        })
    }

    pub fn display(&self) -> u32 {
        self.display
    }

    pub fn screen(&self) -> u32 {
        self.screen
    }

    pub fn tcp_port(&self) -> u16 {
        self.explicit_port
            .unwrap_or_else(|| 6000 + self.display as u16)
    }

    pub fn unix_path(&self) -> String {
        format!("/tmp/.X11-unix/X{}", self.display)
    }

    async fn connect(&self) -> Result<X11Stream, Error> {
        let connect = async {
            match &self.host {
                Some(host) => TcpStream::connect((host.as_str(), self.tcp_port()))
                    .await
                    .map(X11Stream::from),
                #[cfg(unix)]
                None => UnixStream::connect(self.unix_path())
                    .await
                    .map(X11Stream::from),
                #[cfg(not(unix))]
                None => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "X11 forwarding needs an external TCP display",
                )),
            }
        };
        timeout(X11_CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| Error::DeadlineExceeded)?
            .map_err(|_| Error::Unavailable)
    }
}

enum X11Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
    #[cfg(not(any(unix, target_os = "windows")))]
    Unavailable,
}

impl From<TcpStream> for X11Stream {
    fn from(stream: TcpStream) -> Self {
        Self::Tcp(stream)
    }
}

#[cfg(unix)]
impl From<UnixStream> for X11Stream {
    fn from(stream: UnixStream) -> Self {
        Self::Unix(stream)
    }
}

impl AsyncRead for X11Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_read(context, buffer),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_read(context, buffer),
            #[cfg(not(any(unix, target_os = "windows")))]
            Self::Unavailable => Poll::Ready(Err(io::ErrorKind::Unsupported.into())),
        }
    }
}

impl AsyncWrite for X11Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write(context, bytes),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write(context, bytes),
            #[cfg(not(any(unix, target_os = "windows")))]
            Self::Unavailable => Poll::ready(Err(io::ErrorKind::Unsupported.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_flush(context),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_flush(context),
            #[cfg(not(any(unix, target_os = "windows")))]
            Self::Unavailable => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(context),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_shutdown(context),
            #[cfg(not(any(unix, target_os = "windows")))]
            Self::Unavailable => Poll::Ready(Ok(())),
        }
    }
}

/// One server-opened X11 channel.
pub struct X11Channel {
    originator_address: String,
    originator_port: u32,
    channel: Channel<client::Msg>,
}

impl X11Channel {
    pub(crate) fn new(
        originator_address: String,
        originator_port: u32,
        channel: Channel<client::Msg>,
    ) -> Self {
        Self {
            originator_address,
            originator_port,
            channel,
        }
    }

    pub fn originator(&self) -> (&str, u32) {
        (&self.originator_address, self.originator_port)
    }
}

/// An active X11 forwarding session. Dropping it closes the SSH session
/// channel and therefore stops new remote X11 connections.
pub struct X11Forwarding {
    channels: mpsc::UnboundedReceiver<X11Channel>,
    session: Channel<client::Msg>,
    limits: Arc<Semaphore>,
    stop: CancellationToken,
    _connection: SshConnection,
}

impl X11Forwarding {
    pub(crate) fn new(
        channels: mpsc::UnboundedReceiver<X11Channel>,
        session: Channel<client::Msg>,
        connection: SshConnection,
        stop: CancellationToken,
    ) -> Self {
        Self {
            channels,
            session,
            limits: Arc::new(Semaphore::new(X11_MAX_CHANNELS)),
            stop,
            _connection: connection,
        }
    }

    /// Waits for and bridges X11 channels until the session closes.
    pub async fn run(mut self, display: X11Display) -> Result<(), Error> {
        loop {
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(()),
                message = self.session.wait() => {
                    match message {
                        None | Some(ChannelMsg::Close | ChannelMsg::Eof) => return Ok(()),
                        _ => {}
                    }
                }
                channel = self.channels.recv() => {
                    let Some(channel) = channel else { return Ok(()) };
                    let Ok(permit) = self.limits.clone().acquire_owned().await else {
                        return Ok(());
                    };
                    let display = display.clone();
                    let stop = self.stop.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = bridge(channel, display, stop).await;
                    });
                }
            }
        }
    }
}

async fn bridge(
    channel: X11Channel,
    display: X11Display,
    stop: CancellationToken,
) -> Result<(), Error> {
    let mut socket = display.connect().await?;
    let mut stream = channel.channel.into_stream();
    tokio::select! {
        biased;
        _ = stop.cancelled() => Ok(()),
        result = copy_bidirectional(&mut stream, &mut socket) => result.map(|_| ()).map_err(|_| Error::Unavailable),
    }
}

impl SshConnection {
    /// Requests X11 forwarding on a fresh session channel. The returned object
    /// owns the session channel and the queue of server-opened X11 channels.
    pub async fn open_x11(
        mut self,
        options: X11Options,
        stop: &CancellationToken,
    ) -> Result<X11Forwarding, Error> {
        let Some(channels) = self.x11.take() else {
            return Err(Error::Unsupported);
        };
        let channel = timeout(X11_REQUEST_TIMEOUT, async {
            let mut channel = self
                .link()
                .handle
                .channel_open_session()
                .await
                .map_err(protocol_error)?;
            let mut cookie = [0u8; 16];
            getrandom::fill(&mut cookie).map_err(|_| Error::Unavailable)?;
            let cookie = cookie
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            channel
                .request_x11(
                    true,
                    options.single_connection,
                    "MIT-MAGIC-COOKIE-1",
                    cookie,
                    options.screen,
                )
                .await
                .map_err(protocol_error)?;
            request_reply(&mut channel).await?;
            Ok::<_, Error>(channel)
        })
        .await
        .map_err(|_| Error::DeadlineExceeded)??;
        if stop.is_cancelled() {
            let _ = channel.close().await;
            return Err(Error::Cancelled);
        }
        let stop = stop.clone();
        Ok(X11Forwarding::new(channels, channel, self, stop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_forms_are_parsed_without_ambiguity() {
        assert_eq!(
            X11Display::parse(":0"),
            Ok(X11Display {
                host: None,
                display: 0,
                screen: 0,
                explicit_port: None
            })
        );
        assert_eq!(
            X11Display::parse("localhost:10.2"),
            Ok(X11Display {
                host: Some("localhost".into()),
                display: 10,
                screen: 2,
                explicit_port: None
            })
        );
        assert_eq!(
            X11Display::parse("unix:5"),
            Ok(X11Display {
                host: None,
                display: 5,
                screen: 0,
                explicit_port: None
            })
        );
        assert_eq!(X11Display::parse(":0").unwrap().tcp_port(), 6000);
        assert_eq!(X11Display::tcp("127.0.0.1", 7777).unwrap().tcp_port(), 7777);
        assert_eq!(
            X11Display::parse(":5").unwrap().unix_path(),
            "/tmp/.X11-unix/X5"
        );
        for value in [
            "",
            " ",
            "host",
            "host:",
            ":64",
            ":0.256",
            "bad host:0",
            "host/path:0",
        ] {
            assert_eq!(
                X11Display::parse(value),
                Err(Error::InvalidInput),
                "{value}"
            );
        }
    }

    #[test]
    fn x11_options_bound_the_screen() {
        assert_eq!(X11Options::new(0), Ok(X11Options::default()));
        assert!(X11Options::new(255).is_ok());
        assert_eq!(X11Options::new(256), Err(Error::InvalidInput));
        assert!(
            X11Options::new(0)
                .unwrap()
                .single_connection()
                .single_connection
        );
    }
}
