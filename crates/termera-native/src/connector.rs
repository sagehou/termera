// SPDX-License-Identifier: GPL-3.0-only

//! The terminal connector used by the native shell.
//!
//! A local shell runs in a native PTY. An SSH target dials through
//! [`termera_protocols::ssh::SshProvider`], which already enforces pinned host
//! keys, owner-scoped credentials and the connection timeout. Neither route
//! replays a preview stream; a target that cannot be reached reports a real
//! error instead of a fabricated session.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use crate::domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, HostKeyStore,
    LocalShellKind, Owner, RequestContext, SecretRef, Session, SshEndpoint,
};
use termera_protocols::ssh::{Authentication, SshOptions, SshProvider, format_fingerprint};
use termera_security::{OsVault, SecretBytes, SecretStore};
use termera_session::{CHUNK_BYTES, ConnectMode, Connector, PtySize, TerminalTransport, Transport};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

/// Reference used to address the credential typed for one connection attempt.
pub(super) const TYPED_CREDENTIAL: u128 = u128::MAX;

/// Credentials typed for the next connection attempt of an owner.
pub(super) struct PendingLogins {
    entries: Mutex<BTreeMap<Owner, (SecretRef, SecretBytes)>>,
}

impl PendingLogins {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn remember(&self, owner: Owner, secret: SecretBytes) -> Result<SecretRef, Error> {
        let reference = SecretRef::new(TYPED_CREDENTIAL)?;
        self.entries
            .lock()
            .map_err(|_| Error::Internal)?
            .insert(owner, (reference, secret));
        Ok(reference)
    }

    fn take(&self, owner: Owner) -> Option<(SecretRef, SecretBytes)> {
        self.entries.lock().ok()?.remove(&owner)
    }
}

/// Answers the typed credential first and falls back to the OS vault.
struct LoginStore {
    owner: Owner,
    pending: Option<(SecretRef, SecretBytes)>,
    vault: Result<Arc<OsVault>, Error>,
}

impl SecretStore for LoginStore {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if let Some((typed, secret)) = &self.pending
            && owner == self.owner
            && *typed == reference
        {
            return SecretBytes::new(secret.as_bytes().to_vec());
        }
        self.vault
            .as_ref()
            .map_err(|error| *error)?
            .read(owner, reference)
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

pub(super) struct TerminalConnector {
    keys: Arc<dyn HostKeyStore>,
    logins: Arc<PendingLogins>,
}

impl TerminalConnector {
    pub(super) fn new(keys: Arc<dyn HostKeyStore>, logins: Arc<PendingLogins>) -> Self {
        Self { keys, logins }
    }

    async fn ssh(
        &self,
        session: Session,
        profile: &ConnectionProfile,
        stop: &CancellationToken,
    ) -> Result<TerminalTransport, Error> {
        let owner = session.owner;
        let (host, port, username) = match profile.target() {
            ConnectionTarget::Ssh {
                host,
                port,
                username,
            } => (host, *port, username.clone()),
            _ => return Err(Error::Unsupported),
        };
        let endpoint = SshEndpoint::new(host, port)?;
        // A saved profile may have no credential yet; the login form supplies
        // one for this attempt only.
        let pending = self.logins.take(owner);
        let credential = profile
            .credential()
            .or_else(|| pending.as_ref().map(|(reference, _)| *reference));
        let profile = match credential {
            Some(credential) => ConnectionProfile::new(
                profile.id(),
                profile.name().to_owned(),
                ConnectionTarget::Ssh {
                    host: host.clone(),
                    port,
                    username: username.clone(),
                },
                Some(credential),
            )?
            .with_organization(profile.organization().clone()),
            None => profile.clone(),
        };
        // Report an unpinned endpoint before dialing so the caller can ask for
        // an independently verified fingerprint.
        if self
            .keys
            .trusted_host_key(request(owner), &endpoint)
            .await?
            .is_none()
        {
            return Err(Error::SshHostUnknown);
        }
        let provider = SshProvider::new(
            Arc::clone(&self.keys),
            Arc::new(LoginStore {
                owner,
                pending,
                vault: OsVault::open().map(Arc::new),
            }),
        );
        let options = SshOptions {
            auth: Authentication::Password,
            ..SshOptions::default()
        };
        let connection = provider.connect(owner, &profile, &options, stop).await?;
        connection.open_resizable_shell(stop).await
    }
}

impl Connector for TerminalConnector {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        match target {
            ConnectionTarget::LocalShell { shell } => {
                // A shell this host cannot run is not advertised, so the row
                // never offers an action that must fail afterwards.
                if shell.resolved().available() {
                    &[Capability::Terminal]
                } else {
                    &[]
                }
            }
            ConnectionTarget::Ssh { .. } => &[Capability::Terminal],
            _ => &[],
        }
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            Ok(self.connect_terminal(session, profile, mode).await?.io as Box<dyn Transport>)
        })
    }

    fn connect_terminal<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, TerminalTransport> {
        Box::pin(async move {
            if mode == ConnectMode::Resume {
                return Err(Error::Unsupported);
            }
            match profile.target() {
                ConnectionTarget::LocalShell { shell } => local_shell(*shell),
                ConnectionTarget::Ssh { .. } => {
                    self.ssh(session, profile, &CancellationToken::new()).await
                }
                _ => Err(Error::Unsupported),
            }
        })
    }
}

fn request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(
        owner,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
        &|| false,
    )
}

/// Format the fingerprint a user can compare out of band.
pub(super) fn fingerprint_label(value: [u8; 32]) -> String {
    format_fingerprint(value)
}

/// The program and arguments a local shell runs.
fn shell_command(kind: LocalShellKind) -> Result<(std::ffi::OsString, Vec<&'static str>), Error> {
    let kind = kind.resolved();
    if !kind.available() {
        return Err(Error::Unsupported);
    }
    match kind {
        LocalShellKind::Bash => Ok((std::ffi::OsString::from("bash"), vec!["-l"])),
        LocalShellKind::PowerShell => Ok((
            std::ffi::OsString::from("powershell.exe"),
            vec!["-NoLogo", "-NoExit"],
        )),
        LocalShellKind::Cmd => Ok((std::ffi::OsString::from("cmd.exe"), Vec::new())),
        LocalShellKind::Default => Err(Error::Unsupported),
    }
}

fn local_shell(kind: LocalShellKind) -> Result<TerminalTransport, Error> {
    let (program, arguments) = shell_command(kind)?;
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::Internal)?;
    let (controller, control) = mpsc::channel::<LocalControl>(8);
    let (io, bridge) = duplex(CHUNK_BYTES * 2);
    spawn_shell(&program, &arguments, control, bridge, &runtime)?;
    let resizing = Box::new(move |size: PtySize| {
        let controller = controller.clone();
        Box::pin(async move {
            controller
                .send(LocalControl::Resize(size))
                .await
                .map_err(|_| Error::Unavailable)
        }) as CapabilityFuture<'static, ()>
    }) as Box<termera_session::PtyResize>;
    Ok(TerminalTransport {
        io: Box::new(io),
        resize_pty: Some(resizing),
    })
}

enum LocalControl {
    Resize(PtySize),
}

#[cfg(unix)]
fn spawn_shell(
    program: &std::ffi::OsStr,
    arguments: &[&'static str],
    mut control: mpsc::Receiver<LocalControl>,
    mut bridge: tokio::io::DuplexStream,
    runtime: &tokio::runtime::Handle,
) -> Result<(), Error> {
    let (pty, pts) = pty_process::open().map_err(|_| Error::Unavailable)?;
    let command = pty_process::Command::new(program)
        .args(arguments)
        .env("TERM", "xterm-256color");
    let mut child = command.spawn(pts).map_err(|_| Error::Unavailable)?;
    let (mut reader, mut writer) = pty.into_split();
    runtime.spawn(async move {
        let mut from_pty = [0; CHUNK_BYTES];
        let mut from_client = [0; CHUNK_BYTES];
        loop {
            tokio::select! {
                biased;
                request = control.recv() => match request {
                    Some(LocalControl::Resize(size)) => {
                        let _ = writer.resize(pty_process::Size::new(size.rows, size.columns));
                    }
                    None => break,
                },
                read = reader.read(&mut from_pty) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(size) => {
                        if bridge.write_all(&from_pty[..size]).await.is_err() {
                            break;
                        }
                    }
                },
                read = bridge.read(&mut from_client) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(size) => {
                        if writer.write_all(&from_client[..size]).await.is_err() {
                            break;
                        }
                    }
                },
            }
        }
        // Reaping the child releases the PTY, even if termination failed.
        drop(child.kill());
        drop(child.wait());
    });
    Ok(())
}

/// ConPTY carries a real console session, which PowerShell and cmd both need
/// for prompts, colours and full-screen programs.
#[cfg(windows)]
fn spawn_shell(
    program: &std::ffi::OsStr,
    arguments: &[&'static str],
    control: mpsc::Receiver<LocalControl>,
    bridge: tokio::io::DuplexStream,
    runtime: &tokio::runtime::Handle,
) -> Result<(), Error> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| Error::Unavailable)?;
    let mut command = CommandBuilder::new(program);
    for argument in arguments {
        command.arg(argument);
    }
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|_| Error::Unavailable)?;
    // The slave handle must be dropped or the console never reports exit.
    drop(pair.slave);
    // A ConPTY master is not `Send`, so it stays inside one thread that owns
    // resizing, the child and both console handles.
    let master = pair.master;
    let (output_tx, mut output_rx) = mpsc::channel::<Vec<u8>>(16);
    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(16);
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

    std::thread::Builder::new()
        .name("termera-conpty".into())
        .spawn(move || {
            use std::io::{Read, Write};
            let Ok(mut reader) = master.try_clone_reader() else {
                let _ = done_tx.send(());
                return;
            };
            let Ok(mut writer) = master.take_writer() else {
                let _ = done_tx.send(());
                return;
            };
            let reading = std::thread::spawn(move || {
                let mut buffer = [0; CHUNK_BYTES];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(size) => {
                            if output_tx.blocking_send(buffer[..size].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            let writing = std::thread::spawn(move || {
                while let Some(chunk) = input_rx.blocking_recv() {
                    if writer.write_all(&chunk).is_err() {
                        break;
                    }
                }
            });
            let mut control = control;
            while let Some(LocalControl::Resize(size)) = control.blocking_recv() {
                let _ = master.resize(PtySize {
                    rows: size.rows,
                    cols: size.columns,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
            drop(child.kill());
            drop(child.wait());
            let _ = reading.join();
            let _ = writing.join();
            let _ = done_tx.send(());
        })
        .map_err(|_| Error::Unavailable)?;

    let mut bridge = bridge;
    runtime.spawn(async move {
        let mut from_client = [0; CHUNK_BYTES];
        loop {
            tokio::select! {
                read = bridge.read(&mut from_client) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(size) => {
                        if input_tx.send(from_client[..size].to_vec()).await.is_err() {
                            break;
                        }
                    }
                },
                chunk = output_rx.recv() => match chunk {
                    Some(chunk) => {
                        if bridge.write_all(&chunk).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
            }
        }
        drop(done_rx);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{TenantId, UserId};

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    #[test]
    fn shell_commands_are_platform_specific() {
        // The host's default resolves to its real program.
        let (program, arguments) = shell_command(LocalShellKind::Default).unwrap();
        if cfg!(windows) {
            assert_eq!(program, std::ffi::OsString::from("powershell.exe"));
            assert_eq!(arguments, ["-NoLogo", "-NoExit"]);
        } else {
            assert_eq!(program, std::ffi::OsString::from("bash"));
            assert_eq!(arguments, ["-l"]);
        }
        assert_eq!(
            shell_command(LocalShellKind::PowerShell)
                .map(|(program, _)| program)
                .ok(),
            cfg!(windows).then(|| std::ffi::OsString::from("powershell.exe"))
        );
        assert_eq!(
            shell_command(LocalShellKind::Cmd)
                .map(|(program, _)| program)
                .ok(),
            cfg!(windows).then(|| std::ffi::OsString::from("cmd.exe"))
        );
        // A shell the host cannot start is refused before a PTY is opened.
        if cfg!(windows) {
            assert_eq!(shell_command(LocalShellKind::Bash), Err(Error::Unsupported));
        } else {
            assert_eq!(shell_command(LocalShellKind::Cmd), Err(Error::Unsupported));
        }
    }

    #[test]
    fn typed_credentials_answer_only_their_owner_and_reference() {
        let logins = PendingLogins::new();
        let first = owner(1);
        let reference = logins
            .remember(first, SecretBytes::new(b"secret".to_vec()).unwrap())
            .unwrap();
        let store = LoginStore {
            owner: first,
            pending: logins.take(first),
            vault: Err(Error::Unavailable),
        };
        assert_eq!(store.read(first, reference).unwrap().as_bytes(), b"secret");
        assert_eq!(
            store.read(first, SecretRef::new(1).unwrap()).unwrap_err(),
            Error::Unavailable
        );
        assert!(logins.take(first).is_none());
    }

    #[tokio::test]
    async fn a_local_shell_runs_a_real_pty_that_answers_input() {
        use termera_session::{SessionManager, SessionPolicy};

        let dir = tempfile::tempdir().unwrap();
        let store = termera_storage::SqliteStore::open(
            dir.path().join("connector.sqlite3"),
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let connector = TerminalConnector::new(Arc::new(store), Arc::new(PendingLogins::new()));
        let engine = std::rc::Rc::new(termera_terminal::TerminalRuntime::new().unwrap());
        let manager = SessionManager::new(
            tokio::runtime::Handle::current(),
            Arc::new(engine.connector(Arc::new(connector))),
            SessionPolicy {
                max_retries: 0,
                ..SessionPolicy::default()
            },
        );
        let profile = ConnectionProfile::new(
            crate::domain::ConnectionId::new(1).unwrap(),
            "Local".into(),
            ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default,
            },
            None,
        )
        .unwrap();
        let request = crate::domain::RequestContext::new(
            owner(1),
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            &|| false,
        );
        let started =
            crate::domain::SessionProvider::start(&manager, request, profile, Capability::Terminal)
                .await
                .unwrap();
        let mut states = manager.subscribe(owner(1), started.id).unwrap().state;
        for _ in 0..100 {
            if states.current().state == crate::domain::SessionState::Active {
                break;
            }
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(100), states.recv()).await;
        }
        assert_eq!(
            states.current().state,
            crate::domain::SessionState::Active,
            "the local PTY never reached the active state"
        );
        let mut frames = engine.attach(owner(1), started.id).unwrap();
        let marker = "termera-pty-ok";
        // A fresh interactive shell prints a prompt before it reads a line, so
        // wait for the first frame instead of racing the startup banner.
        let first =
            tokio::time::timeout(std::time::Duration::from_secs(30), frames.changed()).await;
        assert!(
            first.is_ok(),
            "the local PTY never produced any output within 30s"
        );
        let command = format!("echo {marker}\r");
        manager
            .send_input(owner(1), started.id, command.as_bytes())
            .unwrap();
        let mut ready = false;
        for _ in 0..200 {
            let observed = frames.borrow_and_update().clone();
            if observed.is_some_and(|frame| {
                frame.rows.iter().any(|row| {
                    row.glyphs
                        .iter()
                        .map(|glyph| glyph.text.as_str())
                        .collect::<String>()
                        .contains(marker)
                })
            }) {
                ready = true;
                break;
            }
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(100), frames.changed()).await;
        }
        assert!(ready, "the local PTY never echoed the shell marker");
        manager.close(owner(1), started.id).await.unwrap();
    }

    #[test]
    fn typed_credentials_are_not_shared_between_owners() {
        let logins = PendingLogins::new();
        let reference = logins
            .remember(owner(1), SecretBytes::new(b"secret".to_vec()).unwrap())
            .unwrap();
        let store = LoginStore {
            owner: owner(1),
            pending: logins.take(owner(1)),
            vault: Err(Error::Unavailable),
        };
        assert_eq!(
            store.read(owner(2), reference).unwrap_err(),
            Error::Unavailable
        );
    }
}
