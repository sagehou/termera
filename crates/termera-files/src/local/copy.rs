// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io::{Read, Write},
    path::Path,
    time::Instant,
};

use cap_std::fs::{Dir, File, OpenOptions};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, MAX_READ_BYTES},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{LocalFiles, file_error, open_regular, relative};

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
}

fn copy_new(
    root: &Dir,
    source: &Path,
    destination: &Path,
    check: impl Fn() -> Result<(), Error>,
    progress: &watch::Sender<u64>,
) -> Result<u64, Error> {
    check()?;
    let name = destination.file_name().ok_or(Error::InvalidInput)?;
    let parent_path = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = root.open_dir(parent_path).map_err(file_error)?;
    match parent.symlink_metadata(name) {
        Ok(_) => return Err(Error::Conflict),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(file_error(error)),
    }

    let input = open_regular(root, source)?;
    let length = input.metadata().map_err(file_error)?.len();
    let mut input = input.take(length);
    let (staging, mut output) = StagingFile::new(&parent)?;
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
    output.sync_all().map_err(file_error)?;
    drop(output);
    check()?;
    // A competing creator can win until this atomic operation.
    parent
        .hard_link(&staging.name, &parent, name)
        .map_err(file_error)?;
    Ok(copied)
}

struct StagingFile<'a> {
    parent: &'a Dir,
    name: String,
}

impl<'a> StagingFile<'a> {
    fn new(parent: &'a Dir) -> Result<(Self, File), Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
        let name = format!(".termera-copy-{:032x}", u128::from_be_bytes(bytes));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = parent.open_with(&name, &options).map_err(file_error)?;
        Ok((Self { parent, name }, file))
    }
}

impl Drop for StagingFile<'_> {
    fn drop(&mut self) {
        let _ = self.parent.remove_file(&self.name);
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
}
