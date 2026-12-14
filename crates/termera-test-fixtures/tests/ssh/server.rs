// SPDX-License-Identifier: GPL-3.0-only

use russh::{
    Channel, ChannelId, Pty,
    keys::{Algorithm, HashAlg, PrivateKey, PublicKey},
    server::{self, Auth, VerifiedPublicKey},
};
use std::{
    borrow::Cow,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use termera_domain::SshFingerprint;
use tokio::{
    io,
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};

#[path = "server/sftp.rs"]
mod sftp;

pub(super) const USER: &str = "fixture";
pub(super) const PASSWORD: &str = "disposable-fixture-password";
pub(super) const CHALLENGE: &str = "disposable-code";
pub(super) const SFTP_FILE_SIZE: usize = 2 * 1024 * 1024 + 17;

pub(super) fn sftp_file_range(start: usize, length: usize) -> Vec<u8> {
    (start..start.saturating_add(length).min(SFTP_FILE_SIZE))
        .map(|index| (index % 251) as u8)
        .collect()
}

pub(super) fn key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

pub(super) fn fingerprint(key: &PublicKey) -> SshFingerprint {
    key.fingerprint(HashAlg::Sha256)
        .as_bytes()
        .try_into()
        .unwrap()
}

pub(super) struct Server {
    pub address: SocketAddr,
    pub pin: SshFingerprint,
    pub authenticated_passwords: Arc<AtomicUsize>,
    pub forwarded_connections: Arc<AtomicUsize>,
    pub x11_completed: Arc<AtomicBool>,
    cut: mpsc::UnboundedSender<oneshot::Sender<()>>,
    run: JoinHandle<()>,
}

#[derive(Clone)]
enum SftpBackend {
    Fixture,
    Upload(sftp::Published),
    #[cfg(target_os = "linux")]
    OpenSsh {
        program: std::path::PathBuf,
        directory: std::path::PathBuf,
    },
}

impl Server {
    pub async fn start(client_key: Option<PublicKey>, direct_target: Option<SocketAddr>) -> Self {
        Self::listen(client_key, direct_target, None).await
    }

    pub async fn start_with_sftp() -> Self {
        Self::listen(None, None, Some(SftpBackend::Fixture)).await
    }

    pub async fn start_with_uploads(files: sftp::Published) -> Self {
        Self::listen(None, None, Some(SftpBackend::Upload(files))).await
    }

    pub async fn start_with_x11(payload: Vec<u8>) -> Self {
        Self::listen_with_x11(None, None, None, Some(payload)).await
    }

    #[cfg(target_os = "linux")]
    pub async fn start_with_openssh(
        program: std::path::PathBuf,
        directory: std::path::PathBuf,
    ) -> Self {
        Self::listen(
            None,
            None,
            Some(SftpBackend::OpenSsh { program, directory }),
        )
        .await
    }

    async fn listen(
        client_key: Option<PublicKey>,
        direct_target: Option<SocketAddr>,
        sftp: Option<SftpBackend>,
    ) -> Self {
        Self::listen_with_x11(client_key, direct_target, sftp, None).await
    }

    async fn listen_with_x11(
        client_key: Option<PublicKey>,
        direct_target: Option<SocketAddr>,
        sftp: Option<SftpBackend>,
        x11_payload: Option<Vec<u8>>,
    ) -> Self {
        let host_key = key();
        let pin = fingerprint(host_key.public_key());
        let config = Arc::new(server::Config {
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            keys: vec![host_key],
            ..Default::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let authenticated_passwords = Arc::new(AtomicUsize::new(0));
        let forwarded_connections = Arc::new(AtomicUsize::new(0));
        let x11_completed = Arc::new(AtomicBool::new(false));
        let auth_count = authenticated_passwords.clone();
        let channel_count = forwarded_connections.clone();
        let x11_state = x11_completed.clone();
        let (cut, mut cuts) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        let run = tokio::spawn(async move {
            let mut sessions = JoinSet::new();
            loop {
                tokio::select! {
                    Some(done) = cuts.recv() => {
                        sessions.shutdown().await;
                        let _ = done.send(());
                    }
                    socket = listener.accept() => {
                        let (mut socket, _) = socket.unwrap();
                        let config = config.clone();
                        let handler = Handler {
                            client_key: client_key.clone(), direct_target,
                            authenticated_passwords: auth_count.clone(),
                            forwarded_connections: channel_count.clone(),
                            redirect: None, forwards: JoinSet::new(), echo_channel: None,
                            sftp: sftp.clone(), sftp_channel: None,
                            x11_payload: x11_payload.clone(), x11_completed: x11_state.clone(),
                            x11_channel: None,
                        };
                        sessions.spawn(async move {
                            let (mut relay, server_io) = io::duplex(64 * 1024);
                            // Stop the TCP relay to model an abrupt network loss.
                            tokio::select! {
                                _ = async { server::run_stream(config, server_io, handler).await?.await } => {},
                                _ = io::copy_bidirectional(&mut relay, &mut socket) => {},
                            }
                        });
                    }
                    _ = sessions.join_next(), if !sessions.is_empty() => {},
                }
            }
        });
        Self {
            address,
            pin,
            authenticated_passwords,
            forwarded_connections,
            x11_completed,
            cut,
            run,
        }
    }

    pub async fn cut_network(&self) {
        let (done, wait) = oneshot::channel();
        self.cut.send(done).unwrap();
        wait.await.unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.run.abort();
    }
}

struct Handler {
    client_key: Option<PublicKey>,
    direct_target: Option<SocketAddr>,
    authenticated_passwords: Arc<AtomicUsize>,
    forwarded_connections: Arc<AtomicUsize>,
    redirect: Option<(u32, JoinHandle<()>)>,
    forwards: JoinSet<()>,
    echo_channel: Option<ChannelId>,
    sftp: Option<SftpBackend>,
    sftp_channel: Option<Channel<server::Msg>>,
    x11_payload: Option<Vec<u8>>,
    x11_completed: Arc<AtomicBool>,
    x11_channel: Option<ChannelId>,
}

impl Drop for Handler {
    fn drop(&mut self) {
        if let Some((_, task)) = self.redirect.take() {
            task.abort();
        }
    }
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.authenticated_passwords.fetch_add(1, Ordering::Relaxed);
        Ok(if user == USER && password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            if user == USER
                && self
                    .client_key
                    .as_ref()
                    .is_some_and(|expected| expected.key_data() == key.public_key.key_data())
            {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Ok(match response {
            _ if user != USER => Auth::reject(),
            None => Auth::Partial {
                name: Cow::Borrowed("Fixture"),
                instructions: Cow::Borrowed(""),
                prompts: Cow::Borrowed(&[(Cow::Borrowed("Code"), false)]),
            },
            Some(mut answers) => {
                if answers
                    .next()
                    .is_some_and(|answer| answer.as_ref() == CHALLENGE.as_bytes())
                {
                    Auth::Accept
                } else {
                    Auth::reject()
                }
            }
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.echo_channel = Some(channel.id());
        if self.sftp.is_some() {
            self.sftp_channel = Some(channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        id: ChannelId,
        term: &str,
        columns: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if (term, columns, rows) == ("xterm-256color", 80, 24) {
            session.channel_success(id)
        } else {
            session.channel_failure(id)
        }
    }

    async fn window_change_request(
        &mut self,
        id: ChannelId,
        columns: u32,
        rows: u32,
        width: u32,
        height: u32,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.data(
            id,
            format!("\r\npty:{columns},{rows},{width},{height}\r\n").into_bytes(),
        )
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            return session.channel_failure(id);
        }
        if let Some((channel, backend)) = self.sftp_channel.take().zip(self.sftp.as_ref()) {
            match backend {
                SftpBackend::Upload(files) => {
                    session.channel_success(id)?;
                    let directory = sftp::Directory::writable(files.clone());
                    russh_sftp::server::run(channel.into_stream(), directory).await;
                }
                SftpBackend::Fixture => {
                    session.channel_success(id)?;
                    russh_sftp::server::run(channel.into_stream(), sftp::Directory::default())
                        .await;
                }
                #[cfg(target_os = "linux")]
                SftpBackend::OpenSsh { program, directory } => {
                    use std::process::Stdio;
                    let mut process = match tokio::process::Command::new(program)
                        .arg("-d")
                        .arg(directory)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .kill_on_drop(true)
                        .spawn()
                    {
                        Ok(process) => process,
                        Err(_) => return session.channel_failure(id),
                    };
                    let mut child = io::join(
                        process.stdout.take().unwrap(),
                        process.stdin.take().unwrap(),
                    );
                    let mut stream = channel.into_stream();
                    session.channel_success(id)?;
                    self.forwards.spawn(async move {
                        let _ = io::copy_bidirectional(&mut stream, &mut child).await;
                        let _ = process.wait().await;
                    });
                }
            }
            self.echo_channel = None;
        } else {
            session.channel_success(id)?;
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.echo_channel == Some(channel) {
            session.data(channel, data.to_vec())?;
        }
        if self.x11_channel == Some(channel) && self.x11_payload.as_deref() == Some(data) {
            self.x11_completed.store(true, Ordering::Release);
        }
        Ok(())
    }

    async fn x11_request(
        &mut self,
        id: ChannelId,
        single_connection: bool,
        protocol: &str,
        cookie: &str,
        screen: u32,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.x11_payload.is_none() {
            return session.channel_failure(id);
        }
        if single_connection
            || protocol != "MIT-MAGIC-COOKIE-1"
            || screen != 0
            || cookie.len() != 32
            || !cookie.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return session.channel_failure(id);
        }
        session.channel_success(id)?;
        let channel = session.channel_open_x11("127.0.0.1", 0)?;
        self.x11_channel = Some(channel);
        Ok(())
    }

    async fn channel_open_confirmation(
        &mut self,
        id: ChannelId,
        _: u32,
        _: u32,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.x11_channel == Some(id)
            && let Some(payload) = self.x11_payload.clone()
        {
            session.data(id, payload)?;
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<server::Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let Some(address) = self.direct_target.filter(|address| {
            matches!(host, "127.0.0.1" | "localhost") && u32::from(address.port()) == port
        }) else {
            return Ok(());
        };
        let Ok(mut socket) = TcpStream::connect(address).await else {
            return Ok(());
        };
        self.forwarded_connections.fetch_add(1, Ordering::Relaxed);
        reply.accept().await;
        while self.forwards.try_join_next().is_some() {}
        self.forwards.spawn(async move {
            let _ = io::copy_bidirectional(&mut channel.into_stream(), &mut socket).await;
        });
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        if self.redirect.is_some() || address != "127.0.0.1" {
            return Ok(false);
        }
        let listener = TcpListener::bind((address, *port as u16)).await?;
        *port = u32::from(listener.local_addr()?.port());
        let allocated = *port;
        let handle = session.handle();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((mut socket, peer)) = accepted else { return };
                        let handle = handle.clone();
                        connections.spawn(async move {
                            if let Ok(channel) = handle.channel_open_forwarded_tcpip(
                                "127.0.0.1", allocated, peer.ip().to_string(), peer.port().into(),
                            ).await {
                                let _ = io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
                            }
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {},
                }
            }
        });
        self.redirect = Some((allocated, task));
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        if address == "127.0.0.1"
            && self
                .redirect
                .as_ref()
                .is_some_and(|(bound, _)| *bound == port)
        {
            let (_, task) = self.redirect.take().unwrap();
            task.abort();
            let _ = task.await;
            return Ok(true);
        }
        Ok(false)
    }
}
