// SPDX-License-Identifier: GPL-3.0-only

mod replace;
mod resume;

use std::{num::NonZeroU32, time::Instant};

use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, SftpString};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, FileReader},
};
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

use super::{Peer, SftpFiles, bounded, check_owner, remote_path, scoped, within};

pub use resume::SftpUpload;

const WRITE_BYTES: u32 = 32 * 1024;

impl SftpFiles {
    /// Upload a file with an advertised size and publish it under a new name.
    /// The server must support the OpenSSH hard-link extension.
    pub async fn upload_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        check_owner(self.owner, request)?;
        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let size = source.size().ok_or(Error::Unsupported)?;
        let destination = remote_path(destination)?;
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(self.owner, request.deadline(), &cancelled);
        let peer = within(cancel, request, self.connect(request)).await?;
        if !peer.hardlink {
            return Err(Error::Unsupported);
        }
        within(cancel, request, peer.confirm_absent(&destination)).await?;
        let mut cleanup = UploadCleanup::open(peer, request, &destination, false).await?;
        let peer = cleanup.peer();
        let written = tokio::select! {
            biased;
            _ = peer.stop.cancelled() => Err(Error::Cancelled),
            result = within(
                cancel,
                request,
                write_file(peer, cleanup.handle(), request, source, size, 0, &progress),
            ) => result,
        };
        let closed = cleanup.close().await;
        let peer = cleanup.peer();
        let result = async {
            written?;
            closed?;
            // Cancellation is checked before publishing. At that point, finish
            // the in-flight mutation so an acknowledged publish reports success.
            request.check()?;
            let budget = request.deadline().saturating_duration_since(Instant::now());
            bounded(
                &peer.stop,
                budget,
                peer.publish(&cleanup.staged, &destination),
            )
            .await?;
            Ok(size)
        }
        .await;
        cleanup.remove().await;
        result
    }
}

struct UploadCleanup {
    peer: Option<Peer>,
    handle: Option<SftpHandle>,
    staged: SftpString,
    owns_stage: bool,
    private_directory: Option<SftpString>,
    runtime: Handle,
}

impl UploadCleanup {
    async fn open(
        peer: Peer,
        request: RequestContext<'_>,
        destination: &SftpString,
        read: bool,
    ) -> Result<Self, Error> {
        request.check()?;
        let staged = sibling_name(destination)?;
        Self::new(peer, staged, None).open_file(request, read).await
    }

    fn new(peer: Peer, staged: SftpString, private_directory: Option<SftpString>) -> Self {
        Self {
            peer: Some(peer),
            handle: None,
            staged,
            owns_stage: false,
            private_directory,
            runtime: Handle::current(),
        }
    }

    async fn open_file(mut self, request: RequestContext<'_>, read: bool) -> Result<Self, Error> {
        let mode = FileAttributes {
            permissions: Some(0o600),
            ..Default::default()
        };
        let mut flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
        if read {
            flags |= OpenFlags::READ;
        }
        let budget = request.deadline().saturating_duration_since(Instant::now());
        let peer = self.peer();
        let opened = bounded(
            &peer.stop,
            budget,
            scoped(
                &peer.stop,
                peer.session.open(self.staged.clone(), flags, mode),
            ),
        )
        .await?;
        self.owns_stage = true;
        self.handle = Some(opened.handle);
        Ok(self)
    }

    fn peer(&self) -> &Peer {
        self.peer.as_ref().expect("the upload owns its peer")
    }

    fn handle(&self) -> &SftpHandle {
        self.handle.as_ref().expect("the upload is open")
    }

    async fn close(&mut self) -> Result<(), Error> {
        let peer = self.peer();
        let result = scoped(&peer.stop, peer.session.close(self.handle())).await;
        self.handle = None;
        result.map(|_| ())
    }

    async fn remove(mut self) {
        let peer = self.peer();
        let _ = scoped(&peer.stop, peer.session.remove(self.staged.clone())).await;
        if let Some(directory) = &self.private_directory {
            let _ = scoped(&peer.stop, peer.session.rmdir(directory.clone())).await;
        }
        self.peer = None;
    }
}

impl Drop for UploadCleanup {
    fn drop(&mut self) {
        let Some(peer) = self.peer.take() else {
            return;
        };
        let handle = self.handle.take();
        let staged = self.staged.clone();
        let directory = self.private_directory.take();
        let owns_stage = self.owns_stage || directory.is_some();
        self.runtime.spawn(async move {
            // The peer's guard and permit must stay alive through both requests.
            let route = peer;
            if let Some(handle) = handle {
                let _ = scoped(&route.stop, route.session.close(handle)).await;
            }
            if owns_stage {
                let _ = scoped(&route.stop, route.session.remove(staged)).await;
            }
            if let Some(directory) = directory {
                let _ = scoped(&route.stop, route.session.rmdir(directory)).await;
            }
        });
    }
}

impl Peer {
    pub(super) async fn confirm_absent(&self, destination: &SftpString) -> Result<(), Error> {
        match scoped(&self.stop, self.session.lstat(destination.clone())).await {
            Ok(_) => Err(Error::Conflict),
            Err(Error::NotFound) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn publish(&self, staged: &SftpString, destination: &SftpString) -> Result<(), Error> {
        let result = scoped(
            &self.stop,
            self.session.hardlink(staged.clone(), destination.clone()),
        )
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(Error::Unavailable) => match self.confirm_absent(destination).await {
                Err(Error::Conflict) => Err(Error::Conflict),
                _ => Err(Error::Unavailable),
            },
            Err(error) => Err(error),
        }
    }
}

fn sibling_name(destination: &SftpString) -> Result<SftpString, Error> {
    let slash = destination
        .as_bytes()
        .iter()
        .rposition(|byte| *byte == b'/')
        .ok_or(Error::InvalidInput)?;
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let parent = SftpString::from(&destination.as_bytes()[..slash]);
    let staged = parent.join(format!(
        ".termera-upload-{:032x}",
        u128::from_be_bytes(random)
    ));
    if staged.len() > 4096 {
        return Err(Error::InvalidInput);
    }
    Ok(staged)
}

async fn write_file(
    peer: &Peer,
    handle: &SftpHandle,
    request: RequestContext<'_>,
    source: &mut dyn FileReader,
    size: u64,
    mut sent: u64,
    progress: &watch::Sender<u64>,
) -> Result<(), Error> {
    while sent < size {
        request.check()?;
        let remaining = (size - sent).min(u64::from(WRITE_BYTES)) as u32;
        let limit = NonZeroU32::new(remaining).ok_or(Error::Internal)?;
        let bytes = source.read_range(request, sent, limit).await?;
        if bytes.is_empty() || bytes.len() > limit.get() as usize {
            return Err(Error::Unavailable);
        }
        let length = bytes.len() as u64;
        scoped(&peer.stop, peer.session.write(handle, sent, bytes)).await?;
        sent += length;
        progress.send_replace(sent);
    }
    if peer.copy_data {
        let attrs = scoped(&peer.stop, peer.session.fstat(handle)).await?.attrs;
        if attrs.size != Some(size) {
            return Err(Error::Unavailable);
        }
    }
    if peer.fsync {
        scoped(&peer.stop, peer.session.fsync(handle)).await?;
    }
    Ok(())
}
