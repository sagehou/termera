// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io::{self, Read, Seek, SeekFrom},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

use cap_std::{
    ambient_authority,
    fs::{Dir, DirEntry, OpenOptions, ReadDir},
};
use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        MAX_READ_BYTES,
    },
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout_at,
};

const PAGE_ENTRIES: usize = 128;
const MAX_BLOCKING_OPERATIONS: usize = 4;
const MAX_OPEN_LISTINGS: usize = 8;

/// Local desktop files inside an explicitly selected directory.
pub struct LocalFiles {
    root: Arc<Dir>,
    work: Arc<Work>,
    listings: Arc<Semaphore>,
}

impl LocalFiles {
    /// Open a user-selected directory from a blocking worker.
    pub fn open(root: &Path, owner: Owner, runtime: Handle) -> Result<Self, Error> {
        if !root.is_absolute() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            root: Arc::new(Dir::open_ambient_dir(root, ambient_authority()).map_err(file_error)?),
            listings: Arc::new(Semaphore::new(MAX_OPEN_LISTINGS)),
            work: Arc::new(Work {
                owner,
                runtime,
                slots: Arc::new(Semaphore::new(MAX_BLOCKING_OPERATIONS)),
            }),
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
                .listings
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
                    reader: entries,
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
    let mut file = root.open_with(path, &options).map_err(file_error)?;
    if !file.metadata().map_err(file_error)?.is_file() {
        return Err(Error::InvalidInput);
    }
    file.seek(SeekFrom::Start(offset)).map_err(file_error)?;
    let mut bytes = Vec::new();
    file.take(u64::from(limit.get()))
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    Ok(bytes)
}

fn relative(path: &FilePath) -> PathBuf {
    if path.components().is_empty() {
        PathBuf::from(".")
    } else {
        path.components().iter().map(FileName::as_os_str).collect()
    }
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
        self.check(request)?;
        let limit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let deadline = request.deadline();
        let read = self.runtime.spawn_blocking(move || {
            let _limit = limit;
            if Instant::now() >= deadline {
                return Err(Error::DeadlineExceeded);
            }
            work()
        });
        let wait = {
            let _entered = self.runtime.enter();
            timeout_at(deadline.into(), read)
        };
        let result = wait
            .await
            .map_err(|_| Error::DeadlineExceeded)?
            .map_err(|_| Error::Internal)?;
        request.check()?;
        result
    }
}

struct LocalDirectory {
    work: Arc<Work>,
    entries: Arc<Mutex<PageState>>,
    _permit: OwnedSemaphorePermit,
}

struct PageState {
    reader: ReadDir,
    pending: Option<DirectoryPage>,
    error: Option<Error>,
    exhausted: bool,
}

impl PageState {
    fn fill_page(&mut self) -> Result<(), Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.pending.is_some() {
            return Ok(());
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
            match entry.map_err(file_error).and_then(file_entry) {
                Ok(entry) => entries.push(entry),
                Err(Error::NotFound) => {}
                Err(error) => {
                    self.error = Some(error);
                    return Err(error);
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
                .perform(request, move || {
                    state.lock().map_err(|_| Error::Internal)?.fill_page()
                })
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
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => Error::InvalidInput,
        _ => Error::Unavailable,
    }
}
