// SPDX-License-Identifier: GPL-3.0-only

//! The terminal connector used by the native shell.
//!
//! A local shell runs in a native PTY. An SSH target dials through
//! [`termera_protocols::ssh::SshProvider`], which already enforces pinned host
//! keys, owner-scoped credentials and the connection timeout. Neither route
//! replays a preview stream; a target that cannot be reached reports a real
//! error instead of a fabricated session.

use std::sync::{Arc, Mutex};

use crate::domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, HostKeyStore,
    LocalShellKind, Owner, RequestContext, Session,
};
use crate::shell::Login;
use termera_protocols::ssh::SshOptions;
use termera_session::{CHUNK_BYTES, ConnectMode, Connector, PtySize, TerminalTransport, Transport};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct TerminalConnector {
    login: Option<Attempt>,
}

struct Attempt {
    owner: Owner,
    profile: ConnectionProfile,
    keys: Arc<dyn HostKeyStore>,
    login: Mutex<Option<Login>>,
}

/// Bind one login to an immutable profile snapshot. The session worker owns
/// the secret until it is consumed or the attempt is dropped.
pub fn ssh_terminal(
    owner: Owner,
    profile: &ConnectionProfile,
    keys: Arc<dyn HostKeyStore>,
    account: &str,
    secret: &str,
    fingerprint: &str,
) -> Result<Arc<dyn Connector>, Error> {
    if !matches!(profile.target(), ConnectionTarget::Ssh { .. })
        || account.trim().is_empty()
        || fingerprint.is_empty()
    {
        return Err(Error::InvalidInput);
    }
    let login = Login::new(profile, account, secret, fingerprint)?;
    Ok(Arc::new(TerminalConnector {
        login: Some(Attempt {
            owner,
            profile: profile.clone(),
            keys,
            login: Mutex::new(Some(login)),
        }),
    }))
}

impl Attempt {
    async fn connect(
        &self,
        session: Session,
        profile: &ConnectionProfile,
    ) -> Result<TerminalTransport, Error> {
        if self.owner != session.owner || self.profile != *profile {
            return Err(Error::NotFound);
        }
        let mut login = self
            .login
            .lock()
            .map_err(|_| Error::Internal)?
            .take()
            .ok_or(Error::AuthenticationFailed)?;
        let stop = CancellationToken::new();
        let _guard = stop.clone().drop_guard();
        let (provider, transient) = login
            .authorize(request(self.owner), self.keys.clone(), &stop)
            .await?;
        provider
            .connector(|_, _| Ok(SshOptions::default()))
            .connect_terminal(session, &transient, ConnectMode::Start)
            .await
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
                ConnectionTarget::LocalShell { shell } if self.login.is_none() => {
                    local_shell(*shell)
                }
                ConnectionTarget::Ssh { .. } => {
                    self.login
                        .as_ref()
                        .ok_or(Error::AuthenticationFailed)?
                        .connect(session, profile)
                        .await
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
    // Resolve system shells explicitly, even if the current directory contains
    // a program with the same file name.
    let root = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(Error::Unavailable)?;
    let system = root.join("System32");
    let path = if program == "powershell.exe" {
        system.join("WindowsPowerShell").join("v1.0").join(program)
    } else {
        system.join(program)
    };
    let mut command = CommandBuilder::new(path);
    for argument in arguments {
        command.arg(argument);
    }
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|_| Error::Unavailable)?;
    let mut writer = pair.master.take_writer().map_err(|_| Error::Unavailable)?;
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|_| Error::Unavailable)?;
    // The slave handle must be dropped or the console never reports exit.
    drop(pair.slave);
    // One thread owns resizing and the child while the I/O threads drain the pipes.
    let master = pair.master;
    let (output_tx, mut output_rx) = mpsc::channel::<Vec<u8>>(16);
    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(16);

    std::thread::Builder::new()
        .name("termera-conpty".into())
        .spawn(move || {
            use std::io::{Read, Write};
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
            drop(master);
            let _ = reading.join();
            let _ = writing.join();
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

    // ConPTY can render the startup banner and clear the screen long before
    // the stock Windows shell is ready. Only the fixture assumes its default
    // prompt. Production input has no dependency on a prompt format.
    fn fixture_prompt(kind: LocalShellKind, frame: &termera_terminal::Viewport) -> bool {
        if kind.resolved() == LocalShellKind::Bash {
            return frame.rows.iter().any(|row| !row.glyphs.is_empty());
        }
        frame
            .rows
            .get(usize::from(frame.state.cursor_y))
            .is_some_and(|row| {
                row.glyphs
                    .iter()
                    .rev()
                    .find(|glyph| !glyph.text.trim().is_empty())
                    .is_some_and(|glyph| glyph.text == ">")
            })
    }

    #[test]
    fn windows_banner_does_not_start_the_input_probe() {
        let now = std::time::Instant::now();
        let mut screen = termera_terminal::Screen::new(80, 24, Default::default()).unwrap();
        screen.ingest(b"Windows PowerShell\r\n", now).unwrap();
        let banner = screen.viewport(now).unwrap().unwrap();
        assert!(!fixture_prompt(LocalShellKind::PowerShell, &banner));
        screen.ingest(b"PS C:\\work> ", now).unwrap();
        let shell = screen.viewport(now).unwrap().unwrap();
        assert!(fixture_prompt(LocalShellKind::PowerShell, &shell));
        screen.ingest(b"\r\nC:\\work>", now).unwrap();
        assert!(fixture_prompt(
            LocalShellKind::Cmd,
            &screen.viewport(now).unwrap().unwrap()
        ));
    }

    #[tokio::test]
    async fn a_local_shell_runs_a_real_pty_that_answers_input() {
        for kind in [LocalShellKind::Default, LocalShellKind::Cmd] {
            if kind.available() {
                exercise_shell(kind).await;
            }
        }
    }

    async fn exercise_shell(kind: LocalShellKind) {
        use termera_session::{SessionManager, SessionPolicy};

        let connector = TerminalConnector::default();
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
            ConnectionTarget::LocalShell { shell: kind },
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
        // The result never occurs in the input, so console echo cannot pass.
        let (command, marker) = match kind.resolved() {
            LocalShellKind::PowerShell => ("Write-Output (87123 + 4567)\r", "91690"),
            LocalShellKind::Cmd => ("set /a 82123+4567\r", "86690"),
            _ => ("echo $((77123+4567))\r", "81690"),
        };
        // wait_for also checks a prompt published before attach().
        let first = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            frames.wait_for(|frame| {
                frame
                    .as_ref()
                    .is_some_and(|frame| fixture_prompt(kind, frame))
            }),
        )
        .await;
        assert!(
            matches!(first, Ok(Ok(_))),
            "{kind:?} did not produce a prompt"
        );
        drop(first);
        manager
            .send_input(owner(1), started.id, command.as_bytes())
            .unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            frames.wait_for(|frame| {
                frame.as_ref().is_some_and(|frame| {
                    frame.rows.iter().any(|row| {
                        row.glyphs
                            .iter()
                            .map(|glyph| glyph.text.as_str())
                            .collect::<String>()
                            .contains(marker)
                    })
                })
            }),
        )
        .await;
        assert!(
            matches!(result, Ok(Ok(_))),
            "{kind:?} never returned the calculated value"
        );
        drop(result);
        manager.close(owner(1), started.id).await.unwrap();
    }
}
