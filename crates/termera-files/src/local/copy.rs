// SPDX-License-Identifier: GPL-3.0-only

use std::{
    ffi::OsString,
    io::{Read, Write},
    num::NonZeroU32,
    path::Path,
    time::Instant,
};

use cap_std::fs::{Dir, File, OpenOptions};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{LocalFiles, file_error, open_parent, open_regular, relative};

impl LocalFiles {
    /// Copy a regular file within the selected root. Progress counts staged
    /// bytes. A successful return means the destination has been published.
    pub async fn copy_new_file(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        if source.components().is_empty() || destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let source = relative(source);
        let destination = relative(destination);
        let root = self.root.clone();
        let deadline = request.deadline();
        let stop = cancel.child_token();
        let _cancel_on_drop = stop.clone().drop_guard();
        let job = self.work.start(request, move || {
            let check = || {
                if stop.is_cancelled() {
                    Err(Error::Cancelled)
                } else if Instant::now() >= deadline {
                    Err(Error::DeadlineExceeded)
                } else {
                    Ok(())
                }
            };
            copy_new(&root, &source, &destination, check, &progress)
        })?;
        self.work.wait(deadline, job).await
    }

    /// Publish a new local file after receiving the declared size.
    pub async fn receive_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        let size = source.size().ok_or(Error::Unsupported)?;
        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let root = self.root.clone();
        let destination = relative(destination);
        let stop = cancel.child_token();
        let _cancel_on_drop = stop.clone().drop_guard();
        let cancelled = || stop.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        let (mut stage, mut file) = self
            .work
            .perform(request, move || {
                StagingFile::at_destination(&root, &destination)
            })
            .await?;
        let mut copied = 0;
        while copied < size {
            let limit = (size - copied).min(u64::from(MAX_READ_BYTES)) as u32;
            let limit = NonZeroU32::new(limit).ok_or(Error::Internal)?;
            let read = {
                let _entered = self.work.runtime.enter();
                tokio::time::timeout_at(
                    request.deadline().into(),
                    source.read_range(request, copied, limit),
                )
            };
            let bytes = tokio::select! {
                biased;
                _ = stop.cancelled() => return Err(Error::Cancelled),
                bytes = read => bytes.map_err(|_| Error::DeadlineExceeded)??,
            };
            if bytes.is_empty() || bytes.len() > limit.get() as usize {
                return Err(Error::Unavailable);
            }
            let count = bytes.len() as u64;
            (stage, file) = self
                .work
                .perform(request, move || {
                    file.write_all(&bytes).map_err(file_error)?;
                    Ok((stage, file))
                })
                .await?;
            copied += count;
            progress.send_replace(copied);
        }
        let deadline = request.deadline();
        let publish_stop = stop.clone();
        let job = self.work.start(request, move || {
            stage.publish(file, || {
                if publish_stop.is_cancelled() {
                    Err(Error::Cancelled)
                } else if Instant::now() >= deadline {
                    Err(Error::DeadlineExceeded)
                } else {
                    Ok(())
                }
            })
        })?;
        self.work.wait(deadline, job).await?;
        Ok(copied)
    }
}

fn copy_new(
    root: &Dir,
    source: &Path,
    destination: &Path,
    check: impl Fn() -> Result<(), Error>,
    progress: &watch::Sender<u64>,
) -> Result<u64, Error> {
    check()?;
    let (staging, mut output) = StagingFile::at_destination(root, destination)?;
    let input = open_regular(root, source)?;
    let length = input.metadata().map_err(file_error)?.len();
    let mut input = input.take(length);
    let mut buffer = vec![0; MAX_READ_BYTES as usize];
    let mut copied = 0;
    loop {
        check()?;
        let bytes = input.read(&mut buffer).map_err(file_error)?;
        if bytes == 0 {
            break;
        }
        output.write_all(&buffer[..bytes]).map_err(file_error)?;
        copied += bytes as u64;
        progress.send_replace(copied);
    }
    if copied != length {
        return Err(Error::Unavailable);
    }
    staging.publish(output, check)?;
    Ok(copied)
}

pub(super) struct StagingFile {
    parent: Dir,
    name: String,
    destination: OsString,
}

pub(super) fn temporary_name(prefix: &str) -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(format!("{prefix}-{:032x}", u128::from_be_bytes(bytes)))
}

impl StagingFile {
    fn at_destination(root: &Dir, destination: &Path) -> Result<(Self, File), Error> {
        let (parent, name) = open_parent(root, destination).map_err(file_error)?;
        match parent.symlink_metadata(name) {
            Ok(_) => return Err(Error::Conflict),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(file_error(error)),
        }
        Self::create(parent, name.to_owned())
    }

    pub(super) fn create(parent: Dir, destination: OsString) -> Result<(Self, File), Error> {
        let name = temporary_name(".termera-copy")?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = parent.open_with(&name, &options).map_err(file_error)?;
        Ok((
            Self {
                parent,
                name,
                destination,
            },
            file,
        ))
    }

    fn publish(self, output: File, check: impl Fn() -> Result<(), Error>) -> Result<(), Error> {
        output.sync_all().map_err(file_error)?;
        drop(output);
        check()?;
        // A competing creator can win until this atomic operation.
        self.parent
            .hard_link(&self.name, &self.parent, &self.destination)
            .map_err(file_error)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn replace(
        mut self,
        output: File,
        target: &Dir,
        validate_target: impl FnOnce(&Dir, &Path) -> Result<(), Error>,
        check: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        use rustix::fs::{AtFlags, fstat, statat};

        output.sync_all().map_err(file_error)?;
        validate_target(target, Path::new(&self.destination))?;
        let written = fstat(&output).map_err(|error| file_error(error.into()))?;
        let staged = statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| file_error(error.into()))?;
        if (written.st_dev, written.st_ino) != (staged.st_dev, staged.st_ino) {
            self.name.clear();
            return Err(Error::Conflict);
        }
        check()?;
        self.parent
            .rename(&self.name, target, &self.destination)
            .map_err(file_error)?;
        self.name.clear();
        Ok(())
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if !self.name.is_empty() {
            let _ = self.parent.remove_file(&self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use cap_std::ambient_authority;

    use super::*;

    #[test]
    fn interrupted_copy_removes_staging_and_keeps_destination_absent() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("source"),
            vec![7_u8; MAX_READ_BYTES as usize * 3],
        )
        .unwrap();
        let root = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
        let checks = AtomicUsize::new(0);
        let check = || {
            if checks.fetch_add(1, Ordering::Relaxed) >= 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let (progress, state) = watch::channel(0);
        assert_eq!(
            copy_new(
                &root,
                Path::new("source"),
                Path::new("destination"),
                check,
                &progress
            ),
            Err(Error::Cancelled)
        );
        assert_eq!(*state.borrow(), u64::from(MAX_READ_BYTES));
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_concurrent_creator_keeps_its_destination() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("source"), b"source bytes").unwrap();
        let root = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
        let target = directory.path().join("destination");
        let (progress, staged) = watch::channel(0);
        let check = || {
            if *staged.borrow() > 0 && !target.exists() {
                fs::write(&target, b"concurrent file").unwrap();
            }
            Ok(())
        };
        assert_eq!(
            copy_new(
                &root,
                Path::new("source"),
                Path::new("destination"),
                check,
                &progress
            ),
            Err(Error::Conflict)
        );
        assert_eq!(fs::read(target).unwrap(), b"concurrent file");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn a_short_remote_source_leaves_no_partial_destination() {
        use termera_domain::{CapabilityFuture, TenantId, UserId, files::FileName};

        struct ShortFile;

        impl FileReader for ShortFile {
            fn size(&self) -> Option<u64> {
                Some(7)
            }

            fn read_range<'a>(
                &'a mut self,
                _: RequestContext<'a>,
                offset: u64,
                _: NonZeroU32,
            ) -> CapabilityFuture<'a, Vec<u8>> {
                Box::pin(async move {
                    Ok(if offset == 0 {
                        b"short".to_vec()
                    } else {
                        Vec::new()
                    })
                })
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let owner = termera_domain::Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let local =
            LocalFiles::open(directory.path(), owner, tokio::runtime::Handle::current()).unwrap();
        let request = RequestContext::new(
            owner,
            Instant::now() + std::time::Duration::from_secs(5),
            &|| false,
        );
        let path = FilePath::default().join(FileName::new("destination").unwrap());
        let (progress, staged) = watch::channel(0);
        let result = local
            .receive_new_file(
                request,
                &path,
                &mut ShortFile,
                &CancellationToken::new(),
                progress,
            )
            .await;
        assert_eq!(result, Err(Error::Unavailable));
        assert_eq!(*staged.borrow(), 5);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_stalled_remote_source_observes_the_transfer_deadline() {
        use std::{future::pending, time::Duration};

        use termera_domain::{CapabilityFuture, Owner, TenantId, UserId, files::FileName};

        struct StalledFile;

        impl FileReader for StalledFile {
            fn size(&self) -> Option<u64> {
                Some(1)
            }

            fn read_range<'a>(
                &'a mut self,
                _: RequestContext<'a>,
                _: u64,
                _: NonZeroU32,
            ) -> CapabilityFuture<'a, Vec<u8>> {
                Box::pin(pending())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let local =
            LocalFiles::open(directory.path(), owner, tokio::runtime::Handle::current()).unwrap();
        let request =
            RequestContext::new(owner, Instant::now() + Duration::from_millis(250), &|| {
                false
            });
        let path = FilePath::default().join(FileName::new("destination").unwrap());
        let (progress, _) = watch::channel(0);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            local.receive_new_file(
                request,
                &path,
                &mut StalledFile,
                &CancellationToken::new(),
                progress,
            ),
        )
        .await;
        assert_eq!(result.unwrap(), Err(Error::DeadlineExceeded));
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
