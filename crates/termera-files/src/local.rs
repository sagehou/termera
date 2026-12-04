// SPDX-License-Identifier: GPL-3.0-only

mod changes;
mod copy;
#[cfg(target_os = "linux")]
mod replace;
mod transfer;

use std::{
    ffi::OsStr,
    io::{self, Read, Seek, SeekFrom},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError},
    time::Instant,
};

use cap_std::{
    ambient_authority,
    fs::{Dir, DirEntry, File, OpenOptions},
};
use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        FileReader, MAX_READ_BYTES,
    },
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::timeout_at,
};

pub use transfer::LocalTransfer;

const PAGE_ENTRIES: usize = 128;
const MAX_BLOCKING_OPERATIONS: usize = 4;
const MAX_OPEN_READERS: usize = 8;

/// Local desktop files inside an explicitly selected directory.
pub struct LocalFiles {
    root: Arc<Dir>,
    work: Arc<Work>,
    readers: Arc<Semaphore>,
}

impl LocalFiles {
    /// Open a user-selected directory from a blocking worker.
    pub fn open(root: &Path, owner: Owner, runtime: Handle) -> Result<Self, Error> {
        if !root.is_absolute() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            root: Arc::new(Dir::open_ambient_dir(root, ambient_authority()).map_err(file_error)?),
            readers: Arc::new(Semaphore::new(MAX_OPEN_READERS)),
            work: Arc::new(Work {
                owner,
                runtime,
                slots: Arc::new(Semaphore::new(MAX_BLOCKING_OPERATIONS)),
            }),
        })
    }

    /// Open a file once for successive reads, retaining its original handle.
    pub async fn open_read(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<impl FileReader + use<>, Error> {
        self.work.check(request)?;
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let permit = self
            .readers
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let root = self.root.clone();
        let path = relative(path);
        let (file, size) = self
            .work
            .perform(request, move || {
                let file = open_regular(&root, &path)?;
                let size = file.metadata().map_err(file_error)?.len();
                Ok((file, size))
            })
            .await?;
        Ok(LocalFile {
            work: self.work.clone(),
            file: Arc::new(Mutex::new(file)),
            size,
            _permit: permit,
        })
    }
}

impl FileProvider for LocalFiles {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            self.work.check(request)?;
            let permit = self
                .readers
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::ResourceExhausted)?;
            let root = self.root.clone();
            let path = relative(path);
            let entries = self
                .work
                .perform(request, move || root.read_dir(path).map_err(file_error))
                .await?;
            Ok(Box::new(LocalDirectory {
                work: self.work.clone(),
                entries: Arc::new(Mutex::new(PageState {
                    reader: Box::new(
                        entries.map(|entry| entry.map_err(file_error).and_then(file_entry)),
                    ),
                    pending: None,
                    error: None,
                    exhausted: false,
                })),
                _permit: permit,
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
            if path.components().is_empty() || limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            let root = self.root.clone();
            let path = relative(path);
            self.work
                .perform(request, move || {
                    read_file_range(&root, &path, offset, limit)
                })
                .await
        })
    }
}

fn read_file_range(
    root: &Dir,
    path: &Path,
    offset: u64,
    limit: NonZeroU32,
) -> Result<Vec<u8>, Error> {
    let mut file = open_regular(root, path)?;
    read_at(&mut file, offset, limit)
}

fn read_at(file: &mut File, offset: u64, limit: NonZeroU32) -> Result<Vec<u8>, Error> {
    file.seek(SeekFrom::Start(offset)).map_err(file_error)?;
    let mut bytes = Vec::new();
    file.take(u64::from(limit.get()))
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    Ok(bytes)
}

struct LocalFile {
    work: Arc<Work>,
    file: Arc<Mutex<File>>,
    size: u64,
    _permit: OwnedSemaphorePermit,
}

impl FileReader for LocalFile {
    fn size(&self) -> Option<u64> {
        Some(self.size)
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            let file = self.file.clone();
            self.work
                .perform(request, move || {
                    read_at(&mut *exclusive(&file)?, offset, limit)
                })
                .await
        })
    }
}

fn open_regular(root: &Dir, path: &Path) -> Result<File, Error> {
    if !root.metadata(path).map_err(file_error)?.is_file() {
        return Err(Error::InvalidInput);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // Keep a replacement FIFO from blocking open while checking the actual handle.
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = root.open_with(path, &options).map_err(file_error)?;
    if !file.metadata().map_err(file_error)?.is_file() {
        return Err(Error::InvalidInput);
    }
    Ok(file)
}

fn relative(path: &FilePath) -> PathBuf {
    if path.components().is_empty() {
        PathBuf::from(".")
    } else {
        path.components().iter().map(FileName::as_os_str).collect()
    }
}

fn open_parent<'a>(root: &Dir, path: &'a Path) -> io::Result<(Dir, &'a OsStr)> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok((root.open_dir(parent)?, name))
}

struct Work {
    owner: Owner,
    runtime: Handle,
    slots: Arc<Semaphore>,
}

impl Work {
    fn check(&self, request: RequestContext<'_>) -> Result<(), Error> {
        request.check()?;
        if request.owner() != self.owner {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    async fn perform<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        work: impl FnOnce() -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let job = self.start(request, work)?;
        let result = self.wait(request.deadline(), job).await;
        request.check()?;
        result
    }

    fn start<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        work: impl FnOnce() -> Result<T, Error> + Send + 'static,
    ) -> Result<JoinHandle<Result<T, Error>>, Error> {
        self.check(request)?;
        let limit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let deadline = request.deadline();
        Ok(self.runtime.spawn_blocking(move || {
            let _limit = limit;
            if Instant::now() >= deadline {
                return Err(Error::DeadlineExceeded);
            }
            work()
        }))
    }

    async fn wait<T>(
        &self,
        deadline: Instant,
        job: JoinHandle<Result<T, Error>>,
    ) -> Result<T, Error> {
        let wait = {
            let _entered = self.runtime.enter();
            timeout_at(deadline.into(), job)
        };
        wait.await
            .map_err(|_| Error::DeadlineExceeded)?
            .map_err(|_| Error::Internal)?
    }
}

struct LocalDirectory {
    work: Arc<Work>,
    entries: Arc<Mutex<PageState>>,
    _permit: OwnedSemaphorePermit,
}

fn exclusive<T>(slot: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, Error> {
    slot.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => Error::ResourceExhausted,
        TryLockError::Poisoned(_) => Error::Internal,
    })
}

struct PageState {
    reader: Box<dyn Iterator<Item = Result<FileEntry, Error>> + Send>,
    pending: Option<DirectoryPage>,
    error: Option<Error>,
    exhausted: bool,
}

impl PageState {
    fn fill_page(&mut self) -> Result<(), Error> {
        if self.pending.is_some() {
            return Ok(());
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        let mut entries = Vec::new();
        for _ in 0..PAGE_ENTRIES {
            if self.exhausted {
                break;
            }
            let Some(entry) = self.reader.next() else {
                self.exhausted = true;
                break;
            };
            match entry {
                Ok(entry) => entries.push(entry),
                Err(Error::NotFound) => {}
                Err(error) => {
                    self.error = Some(error);
                    if entries.is_empty() {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        self.pending = Some(DirectoryPage {
            entries,
            has_more: !self.exhausted,
        });
        Ok(())
    }
}

impl DirectoryReader for LocalDirectory {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage> {
        Box::pin(async move {
            let state = self.entries.clone();
            self.work
                .perform(request, move || exclusive(&state)?.fill_page())
                .await?;
            // A cancelled wait leaves the fetched page available to the owner.
            self.entries
                .lock()
                .map_err(|_| Error::Internal)?
                .pending
                .take()
                .ok_or(Error::Internal)
        })
    }
}

fn file_entry(entry: DirEntry) -> Result<FileEntry, Error> {
    let file_type = entry.file_type().map_err(file_error)?;
    let kind = if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_file() {
        FileKind::File
    } else if file_type.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    };
    let size = if kind == FileKind::File {
        Some(entry.metadata().map_err(file_error)?.len())
    } else {
        None
    };
    Ok(FileEntry {
        name: FileName::new(entry.file_name())?,
        kind,
        size,
    })
}

fn file_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        io::ErrorKind::AlreadyExists => Error::Conflict,
        io::ErrorKind::Unsupported => Error::Unsupported,
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => Error::InvalidInput,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_page_is_delivered_before_its_enumeration_error() {
        let entry = FileEntry {
            name: FileName::new("readable").unwrap(),
            kind: FileKind::File,
            size: Some(1),
        };
        let mut state = PageState {
            reader: Box::new([Ok(entry.clone()), Err(Error::PermissionDenied)].into_iter()),
            pending: None,
            error: None,
            exhausted: false,
        };
        state.fill_page().unwrap();
        state.fill_page().unwrap();
        let page = state.pending.take().unwrap();
        assert_eq!(page.entries, [entry]);
        assert!(page.has_more);
        assert_eq!(state.fill_page(), Err(Error::PermissionDenied));
    }
}
