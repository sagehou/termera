// SPDX-License-Identifier: GPL-3.0-only

use std::{
    ffi::OsStr,
    net::SocketAddr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use russh::{
    Channel, ChannelId,
    keys::{Algorithm, HashAlg, PrivateKey, PublicKey},
    server::{self, Auth, VerifiedPublicKey},
};
use termera_domain::SshFingerprint;
use tokio::{
    io,
    net::TcpListener,
    process::Command,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

pub(super) const USER: &str = "scp-fixture";
const DOWNLOAD: &[u8] = include_bytes!("../../../termera-protocols/src/ssh/scp/download.sh");
const UPLOAD: &[u8] = include_bytes!("../../../termera-protocols/src/ssh/scp/upload.sh");

pub(super) struct Server {
    pub(super) address: SocketAddr,
    pub(super) pin: SshFingerprint,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Server {
    pub(super) async fn start(root: &Path, client_key: PublicKey) -> Self {
        assert!(Path::new("/usr/bin/scp").is_file(), "install OpenSSH scp");
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let pin = key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .as_bytes()
            .try_into()
            .unwrap();
        let config = Arc::new(server::Config {
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            keys: vec![key],
            ..Default::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(
            listener,
            config,
            root.to_path_buf(),
            client_key,
            stop.clone(),
        ));
        Self {
            address,
            pin,
            stop,
            task,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

async fn serve(
    listener: TcpListener,
    config: Arc<server::Config>,
    root: PathBuf,
    client_key: PublicKey,
    stop: CancellationToken,
) {
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept() => {
                let (socket, _) = result.expect("accept fixture connection");
                let config = config.clone();
                let handler = Handler {
                    client_key: client_key.clone(),
                    root: root.clone(),
                    stop: stop.clone(),
                    channel: None,
                };
                sessions.spawn(async move {
                    if let Ok(running) = server::run_stream(config, socket, handler).await {
                        let _ = running.await;
                    }
                });
            }
            _ = sessions.join_next(), if !sessions.is_empty() => {}
        }
    }
}

struct Handler {
    client_key: PublicKey,
    root: PathBuf,
    stop: CancellationToken,
    channel: Option<Channel<server::Msg>>,
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            if user == USER && self.client_key.key_data() == key.public_key.key_data() {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.channel.is_none() {
            self.channel = Some(channel);
            reply.accept().await;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let Some(channel) = self.channel.take().filter(|channel| channel.id() == id) else {
            return session.channel_failure(id);
        };
        if !allowed_exec(command) {
            return session.channel_failure(id);
        }

        let Ok(mut child) = Command::new("/bin/sh")
            .arg("-c")
            .arg(OsStr::from_bytes(command))
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;

        let stop = self.stop.clone();
        let (mut reader, writer) = channel.split();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        tokio::spawn(async move {
            let input = async move {
                let _ = io::copy(&mut reader.make_reader(), &mut stdin).await;
            };
            let output = async {
                let _ = io::copy(&mut stdout, &mut writer.make_writer()).await;
            };
            let result = async {
                tokio::select! {
                    status = child.wait() => status,
                    () = input => child.wait().await,
                }
            };
            let transfer = async {
                let (status, ()) = tokio::join!(result, output);
                let code = status.ok().and_then(|status| status.code()).unwrap_or(1);
                let _ = writer.eof().await;
                let _ = writer.exit_status(code as u32).await;
                let _ = writer.close().await;
            };
            let _ = stop
                .run_until_cancelled(tokio::time::timeout(Duration::from_secs(30), transfer))
                .await;
        });
        Ok(())
    }
}

fn allowed_exec(command: &[u8]) -> bool {
    let Some((script, arguments)) = command.strip_prefix(b"sh -c ").and_then(quoted_word) else {
        return false;
    };
    let Some((path, remaining)) = arguments
        .strip_prefix(b" termera-scp ")
        .and_then(quoted_word)
    else {
        return false;
    };
    remaining.is_empty()
        && (script == DOWNLOAD || script == UPLOAD)
        && !path.iter().any(|byte| matches!(byte, 0 | b'\n' | b'\r'))
        && path.strip_prefix(b"./").is_some_and(|path| {
            path.split(|byte| *byte == b'/')
                .all(|part| !part.is_empty() && part != b"." && part != b"..")
        })
}

fn quoted_word(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut input = input.strip_prefix(b"'")?;
    let mut word = Vec::new();
    loop {
        let quote = input.iter().position(|byte| *byte == b'\'')?;
        word.extend_from_slice(&input[..quote]);
        input = &input[quote..];
        if let Some(rest) = input.strip_prefix(b"'\\''") {
            word.push(b'\'');
            input = rest;
        } else {
            return Some((word, &input[1..]));
        }
    }
}
