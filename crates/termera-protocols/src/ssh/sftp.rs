// SPDX-License-Identifier: GPL-3.0-only

mod changes;
mod upload;

pub use upload::SftpUpload;

use std::{collections::VecDeque, future::Future, num::NonZeroU32, sync::Arc, time::Duration};

use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as SftpError},
    extensions::{FSYNC, HARDLINK, POSIX_RENAME},
    protocol::{
        File, FileAttributes, FileType, OpenFlags, SftpHandle, SftpString, StatusCode, VERSION,
    },
};
use termera_domain::{
    CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, Owner, RequestContext,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        FileReader, MAX_READ_BYTES,
    },
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::timeout_at,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{
    SshConnection, SshOptions, SshProvider,
    transport::{ScopedIo, bounded, check_owner, within},
};

const PAGE_ENTRIES: usize = 128;
const MAX_CONNECTIONS: usize = 8;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const COPY_DATA: &str = "copy-data";

/// File access for one authenticated SSH profile. Paths start in the remote
/// account's initial directory and use that account's filesystem permissions.
pub struct SftpFiles {
    route: Route,
    owner: Owner,
    lifetime: CancellationToken,
    slots: Arc<Semaphore>,
}

enum Route {
    Dial(Box<Dial>),
    Authenticated(Arc<SshConnection>),
}

struct Dial {
    ssh: SshProvider,
    profile: ConnectionProfile,
    options: SshOptions,
}

impl SftpFiles {
    pub(super) fn authenticated(
        owner: Owner,
        connection: SshConnection,
        shutdown: &CancellationToken,
    ) -> Self {
        Self {
            owner,
            route: Route::Authenticated(Arc::new(connection)),
            lifetime: shutdown.child_token(),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }
    }

    pub fn new(
        ssh: SshProvider,
        owner: Owner,
        profile: ConnectionProfile,
        options: SshOptions,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        if !matches!(profile.target(), ConnectionTarget::Ssh { .. }) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            owner,
            route: Route::Dial(Box::new(Dial {
                ssh,
                profile,
                options,
            })),
            lifetime: shutdown.child_token(),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    async fn connect(&self, request: RequestContext<'_>) -> Result<Peer, Error> {
        check_owner(self.owner, request)?;
        let stop = self.lifetime.child_token();
        let guard = stop.clone().drop_guard();
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let (session, hardlink, fsync, copy_data, posix_rename) = within(&stop, request, async {
            let route = match &self.route {
                Route::Dial(dial) => Arc::new(
                    Box::pin(
                        dial.ssh
                            .connect(self.owner, &dial.profile, &dial.options, &stop),
                    )
                    .await?,
                ),
                // A prompt authorizes this transport only. A dead socket
                // must never trigger a background password retry.
                Route::Authenticated(connection) => connection.clone(),
            };
            let channel = route.sftp_channel(&stop).await?;
            let session = RawSftpSession::new_with_config(
                ScopedIo::new(channel, stop.clone()),
                Config {
                    request_timeout_secs: IO_TIMEOUT.as_secs(),
                    ..Config::default()
                },
            );
            let agreed = scoped(&stop, session.init()).await?;
            if agreed.version != VERSION {
                return Err(Error::Unsupported);
            }
            let hardlink = agreed
                .extensions
                .get(HARDLINK)
                .is_some_and(|value| value == "1");
            let fsync = agreed
                .extensions
                .get(FSYNC)
                .is_some_and(|value| value == "1");
            let copy_data = agreed
                .extensions
                .get(COPY_DATA)
                .is_some_and(|value| value == "1");
            let posix_rename = agreed
                .extensions
                .get(POSIX_RENAME)
                .is_some_and(|value| value == "1");
            Ok((session, hardlink, fsync, copy_data, posix_rename))
        })
        .await?;
        Ok(Peer {
            session,
            stop,
            hardlink,
            fsync,
            copy_data,
            posix_rename,
            _guard: guard,
            _permit: permit,
        })
    }

    /// Open a regular file once for multiple bounded range reads.
    pub async fn open_read(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<SftpFile, Error> {
        check_owner(self.owner, request)?;
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let path = remote_path(path)?;
        let peer = self.connect(request).await?;
        let (handle, size) = within(&peer.stop, request, async {
            let stat = scoped(&peer.stop, peer.session.stat(path.clone())).await?;
            if !stat.attrs.is_regular() {
                return Err(Error::InvalidInput);
            }
            let opened = scoped(
                &peer.stop,
                peer.session
                    .open(path, OpenFlags::READ, FileAttributes::empty()),
            )
            .await?;
            let stat = scoped(&peer.stop, peer.session.fstat(&opened.handle)).await?;
            if !stat.attrs.is_regular() {
                return Err(Error::InvalidInput);
            }
            Ok((opened.handle, stat.attrs.size))
        })
        .await?;
        Ok(SftpFile {
            owner: self.owner,
            peer,
            handle,
            size,
        })
    }
}

impl Drop for SftpFiles {
    fn drop(&mut self) {
        self.lifetime.cancel();
    }
}

struct Peer {
    session: RawSftpSession,
    stop: CancellationToken,
    hardlink: bool,
    fsync: bool,
    copy_data: bool,
    posix_rename: bool,
    _guard: DropGuard,
    _permit: OwnedSemaphorePermit,
}

pub struct SftpFile {
    owner: Owner,
    peer: Peer,
    handle: SftpHandle,
    size: Option<u64>,
}

impl SftpFile {
    /// The negotiated SFTP session can atomically replace a directory entry.
    pub fn supports_atomic_replace(&self) -> bool {
        self.peer.posix_rename
    }
}

impl FileReader for SftpFile {
    fn size(&self) -> Option<u64> {
        self.size
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(read_file_range(self, request, offset, limit))
    }
}

async fn read_file_range(
    file: &mut SftpFile,
    request: RequestContext<'_>,
    offset: u64,
    limit: NonZeroU32,
) -> Result<Vec<u8>, Error> {
    check_owner(file.owner, request)?;
    if limit.get() > MAX_READ_BYTES {
        return Err(Error::InvalidInput);
    }
    let guard = file.peer.stop.clone().drop_guard();
    let result = within(&file.peer.stop, request, async {
        bounded(&file.peer.stop, IO_TIMEOUT, async {
            match file
                .peer
                .session
                .read(&file.handle, offset, limit.get())
                .await
            {
                Ok(data) if data.data.len() <= limit.get() as usize => Ok(data.data),
                Ok(_) => Err(Error::Unavailable),
                Err(error) if is_eof(&error) => Ok(Vec::new()),
                Err(error) => Err(status_error(error)),
            }
        })
        .await
    })
    .await;
    if !matches!(result, Err(Error::Cancelled | Error::DeadlineExceeded)) {
        guard.disarm();
    }
    result
}

impl FileProvider for SftpFiles {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            check_owner(self.owner, request)?;
            let path = remote_path(path)?;
            let peer = self.connect(request).await?;
            let handle = within(
                &peer.stop,
                request,
                scoped(&peer.stop, peer.session.opendir(path)),
            )
            .await?
            .handle;
            Ok(Box::new(SftpDirectory {
                owner: self.owner,
                stop: self.lifetime.clone(),
                remote: Some((Arc::new(peer), handle)),
                pending: None,
                buffered: VecDeque::new(),
                error: None,
            }) as Box<dyn DirectoryReader>)
        })
    }

    fn read_range<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            check_owner(self.owner, request)?;
            if limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            self.open_read(request, path)
                .await?
                .read_range(request, offset, limit)
                .await
        })
    }
}

type DirectoryBatch = JoinHandle<Result<Option<Vec<FileEntry>>, Error>>;

struct SftpDirectory {
    owner: Owner,
    stop: CancellationToken,
    remote: Option<(Arc<Peer>, SftpHandle)>,
    pending: Option<DirectoryBatch>,
    buffered: VecDeque<FileEntry>,
    error: Option<Error>,
}

impl DirectoryReader for SftpDirectory {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage> {
        Box::pin(async move {
            check_owner(self.owner, request)?;
            if self.stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(error) = self.error {
                return Err(error);
            }
            if self.buffered.is_empty()
                && let Some((peer, handle)) = &self.remote
            {
                let pending = self.pending.get_or_insert_with(|| {
                    tokio::spawn(read_directory_batch(peer.clone(), handle.clone()))
                });
                let result = tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => return Err(Error::Cancelled),
                    result = timeout_at(request.deadline().into(), pending) => {
                        result.map_err(|_| Error::DeadlineExceeded)?.map_err(|_| Error::Internal)?
                    }
                };
                self.pending = None;
                match result {
                    Ok(Some(entries)) => self.buffered = entries.into(),
                    Ok(None) => {
                        self.remote = None;
                    }
                    Err(error) => {
                        self.remote = None;
                        self.error = Some(error);
                        return Err(error);
                    }
                }
                request.check()?;
            }
            let size = self.buffered.len().min(PAGE_ENTRIES);
            Ok(DirectoryPage {
                entries: self.buffered.drain(..size).collect(),
                has_more: self.remote.is_some() || !self.buffered.is_empty(),
            })
        })
    }
}

impl Drop for SftpDirectory {
    fn drop(&mut self) {
        if let Some((peer, _)) = &self.remote {
            peer.stop.cancel();
        }
    }
}

async fn read_directory_batch(
    peer: Arc<Peer>,
    handle: SftpHandle,
) -> Result<Option<Vec<FileEntry>>, Error> {
    bounded(&peer.stop, IO_TIMEOUT, async {
        match peer.session.readdir(&handle).await {
            Ok(page) => Ok(Some(page.files.into_iter().filter_map(entry).collect())),
            Err(error) if is_eof(&error) => {
                peer.session.close(handle).await.map_err(status_error)?;
                Ok(None)
            }
            Err(error) => Err(status_error(error)),
        }
    })
    .await
}

fn entry(file: File) -> Option<FileEntry> {
    if matches!(file.filename.as_bytes(), b"." | b"..") || file.filename.contains(&b'\\') {
        return None;
    }
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(file.filename.as_bytes())
    };
    #[cfg(not(unix))]
    let name = file.filename.to_str().ok()?;
    let name = FileName::new(name).ok()?;
    let kind = match file.attrs.file_type() {
        FileType::File => FileKind::File,
        FileType::Dir => FileKind::Directory,
        FileType::Symlink => FileKind::Symlink,
        FileType::Other => FileKind::Other,
    };
    Some(FileEntry {
        name,
        kind,
        size: file.attrs.size.filter(|_| kind == FileKind::File),
    })
}

fn remote_path(path: &FilePath) -> Result<SftpString, Error> {
    let mut result = SftpString::from(".");
    for name in path.components() {
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            name.as_os_str().as_bytes()
        };
        #[cfg(not(unix))]
        let bytes = name
            .as_os_str()
            .to_str()
            .ok_or(Error::InvalidInput)?
            .as_bytes();
        if bytes.len() >= 4096 - result.len() || bytes.contains(&b'\\') {
            return Err(Error::InvalidInput);
        }
        result.push_str(b"/");
        result.push_str(bytes);
    }
    Ok(result)
}

async fn scoped<T>(
    stop: &CancellationToken,
    work: impl Future<Output = Result<T, SftpError>>,
) -> Result<T, Error> {
    bounded(stop, IO_TIMEOUT, async { work.await.map_err(status_error) }).await
}

fn is_eof(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::Eof)
}

fn status_error(error: SftpError) -> Error {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => Error::NotFound,
            StatusCode::PermissionDenied => Error::PermissionDenied,
            StatusCode::OpUnsupported => Error::Unsupported,
            _ => Error::Unavailable,
        },
        SftpError::Timeout => Error::DeadlineExceeded,
        SftpError::Limited(_) => Error::ResourceExhausted,
        _ => Error::Unavailable,
    }
}
