// SPDX-License-Identifier: GPL-3.0-only

#![cfg(all(target_os = "linux", feature = "terminal-runtime"))]

use std::{
    fs,
    io::{ErrorKind, Write},
    num::NonZeroU32,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;
use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Session, SessionId, SessionProvider, SessionState, TenantId, UserId,
    files::FileReader,
};
use termera_session::{ConnectMode, Connector, SessionManager, SessionPolicy, Transport};
use termera_terminal::{
    TerminalRuntime,
    zmodem::{ZmodemFile, ZmodemSink, ZmodemStatus, ZmodemTarget},
};
use tokio::{
    io::{self, DuplexStream},
    process::Command,
    runtime::Handle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const LIMIT: Duration = Duration::from_secs(15);

struct Fixture(Mutex<Option<DuplexStream>>);

impl Connector for Fixture {
    fn capabilities(&self, _: &ConnectionTarget) -> &[Capability] {
        &[Capability::Terminal]
    }

    fn connect<'a>(
        &'a self,
        _: Session,
        _: &'a ConnectionProfile,
        _: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .take()
                .map(|stream| Box::new(stream) as Box<dyn Transport>)
                .ok_or(Error::Unavailable)
        })
    }
}

struct Files(PathBuf);

impl ZmodemSink for Files {
    fn open<'a>(&'a self, name: &'a str, _: u64) -> CapabilityFuture<'a, Box<dyn ZmodemTarget>> {
        Box::pin(async move {
            let file = NamedTempFile::new_in(&self.0).map_err(|_| Error::Unavailable)?;
            Ok(Box::new(Target {
                file,
                destination: self.0.join(name),
            }) as Box<dyn ZmodemTarget>)
        })
    }
}

struct Target {
    file: NamedTempFile,
    destination: PathBuf,
}

impl ZmodemTarget for Target {
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> CapabilityFuture<'a, ()> {
        Box::pin(async move { self.file.write_all(chunk).map_err(|_| Error::Unavailable) })
    }

    fn commit(self: Box<Self>) -> CapabilityFuture<'static, ()> {
        Box::pin(async move {
            self.file
                .persist_noclobber(self.destination)
                .map(|_| ())
                .map_err(|error| match error.error.kind() {
                    ErrorKind::AlreadyExists => Error::Conflict,
                    _ => Error::Unavailable,
                })
        })
    }
}

struct Memory(Vec<u8>);

impl FileReader for Memory {
    fn size(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            let end = start.saturating_add(limit.get() as usize).min(self.0.len());
            Ok(self.0.get(start..end).unwrap_or_default().to_vec())
        })
    }
}

async fn harness() -> (
    TerminalRuntime,
    SessionManager,
    Owner,
    SessionId,
    DuplexStream,
) {
    let runtime = TerminalRuntime::new().unwrap();
    let (peer, stream) = io::duplex(4096);
    let connector = runtime.connector(Arc::new(Fixture(Mutex::new(Some(stream)))));
    let manager = SessionManager::new(
        Handle::current(),
        Arc::new(connector),
        SessionPolicy {
            max_retries: 0,
            ..Default::default()
        },
    );
    let owner = Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    };
    let profile = ConnectionProfile::new(
        ConnectionId::new(1).unwrap(),
        "lrzsz fixture".into(),
        ConnectionTarget::LocalShell {
            shell: termera_domain::LocalShellKind::Default,
        },
        None,
    )
    .unwrap();
    let request = RequestContext::new(owner, Instant::now() + LIMIT, &|| false);
    let id = manager
        .start(request, profile, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut state = manager.subscribe(owner, id).unwrap().state;
    timeout(LIMIT, async {
        while state.current().state != SessionState::Active {
            state.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    (runtime, manager, owner, id, peer)
}

#[tokio::test]
#[ignore = "requires sz from lrzsz on Linux"]
async fn receives_binary_files_from_lrzsz() {
    let remote = tempfile::tempdir().unwrap();
    let received = tempfile::tempdir().unwrap();
    let names = ["lrzsz fixture.bin", "lrzsz second.bin"];
    let payloads: Vec<Vec<u8>> = (0..2)
        .map(|file| {
            (0..32_789)
                .map(|index| ((index + file * 7) % 256) as u8)
                .collect()
        })
        .collect();
    for (name, payload) in names.iter().zip(&payloads) {
        fs::write(remote.path().join(name), payload).unwrap();
    }

    let (runtime, manager, owner, id, mut peer) = harness().await;
    let mut status = runtime
        .arm_zmodem(
            owner,
            id,
            Box::new(Files(received.path().into())),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let mut sender = Command::new("sz")
        .args(["-q", "-b", names[0], names[1]])
        .current_dir(remote.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut pipe = io::join(sender.stdout.take().unwrap(), sender.stdin.take().unwrap());
    let bridge = tokio::spawn(async move { io::copy_bidirectional(&mut peer, &mut pipe).await });
    let outcome = timeout(
        LIMIT,
        status.wait_for(|state| {
            matches!(
                state,
                ZmodemStatus::Completed | ZmodemStatus::Failed(_) | ZmodemStatus::Cancelled
            )
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(outcome, ZmodemStatus::Completed);
    assert!(
        timeout(LIMIT, sender.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    for (name, payload) in names.iter().zip(&payloads) {
        assert!(fs::read(received.path().join(name)).unwrap() == *payload);
    }
    assert_eq!(fs::read_dir(received.path()).unwrap().count(), 2);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
    timeout(LIMIT, bridge).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires rz from lrzsz on Linux"]
async fn sends_binary_files_to_lrzsz() {
    let received = tempfile::tempdir().unwrap();
    let names = ["lrzsz send fixture.bin", "lrzsz send second.bin"];
    let payloads: Vec<Vec<u8>> = (0..2)
        .map(|file| {
            (0..32_789)
                .map(|index| ((index + file * 7) % 256) as u8)
                .collect()
        })
        .collect();

    let (runtime, manager, owner, id, mut peer) = harness().await;
    let files = names
        .iter()
        .zip(&payloads)
        .map(|(name, payload)| {
            ZmodemFile::new(
                *name,
                Box::new(Memory(payload.clone())) as Box<dyn FileReader>,
            )
        })
        .collect();
    let mut status = runtime
        .arm_zmodem_send(owner, id, files, CancellationToken::new())
        .await
        .unwrap();

    let mut receiver = Command::new("rz")
        .args(["-q", "-b"])
        .current_dir(received.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut pipe = io::join(
        receiver.stdout.take().unwrap(),
        receiver.stdin.take().unwrap(),
    );
    let bridge = tokio::spawn(async move { io::copy_bidirectional(&mut peer, &mut pipe).await });
    let outcome = timeout(
        LIMIT,
        status.wait_for(|state| {
            matches!(
                state,
                ZmodemStatus::Completed | ZmodemStatus::Failed(_) | ZmodemStatus::Cancelled
            )
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(outcome, ZmodemStatus::Completed);
    assert!(
        timeout(LIMIT, receiver.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    for (name, payload) in names.iter().zip(&payloads) {
        assert!(fs::read(received.path().join(name)).unwrap() == *payload);
    }
    assert_eq!(fs::read_dir(received.path()).unwrap().count(), 2);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
    timeout(LIMIT, bridge).await.unwrap().unwrap().unwrap();
}
