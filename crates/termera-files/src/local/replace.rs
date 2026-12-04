// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

use cap_std::fs::Dir;
use rustix::{
    fs::{
        AtFlags, FileType, FlockOperation, Gid, Mode, OFlags, Stat, Uid, fchmod, fchown,
        flistxattr_query, flock, fstat, mkdirat, openat, statat,
    },
    io::Errno,
};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, MAX_READ_BYTES},
};
use tokio_util::sync::CancellationToken;

use super::{
    LocalFiles,
    copy::{StagingFile, temporary_name},
    file_error, open_parent, relative,
};

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;

impl LocalFiles {
    /// Replace a bounded regular file after comparing its current bytes with
    /// the caller's snapshot. The completed replacement is published atomically.
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: Vec<u8>,
        replacement: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if path.components().is_empty()
            || expected.len() > MAX_READ_BYTES as usize
            || replacement.len() > MAX_READ_BYTES as usize
        {
            return Err(Error::InvalidInput);
        }
        let root = self.root.clone();
        let path = relative(path);
        let owner = request.owner();
        let deadline = request.deadline();
        let stop = cancel.child_token();
        let _cancel_on_drop = stop.clone().drop_guard();
        let job = self.work.start(request, move || {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, deadline, &cancelled);
            replace(&root, &path, &expected, &replacement, || request.check())
        })?;
        self.work.wait(deadline, job).await
    }
}

fn replace(
    root: &Dir,
    path: &Path,
    expected: &[u8],
    replacement: &[u8],
    check: impl Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    check()?;
    let (parent, name) = open_parent(root, path).map_err(file_error)?;
    let mut original = open_original(&parent, Path::new(name))?;
    let version = fstat(&original).map_err(local_error)?;
    let mode = Mode::from_raw_mode(version.st_mode);
    if FileType::from_raw_mode(version.st_mode) != FileType::RegularFile {
        return Err(Error::Conflict);
    }
    if version.st_nlink != 1
        || mode.intersects(Mode::SUID | Mode::SGID | Mode::SVTX)
        || has_extended_attributes(&original)?
    {
        return Err(Error::Unsupported);
    }
    if version.st_size != expected.len() as i64 {
        return Err(Error::Conflict);
    }

    let (_directory, scratch) = EditDirectory::create(&parent)?;
    let (staging, mut output) = StagingFile::create(scratch, name.to_owned())?;
    output.write_all(replacement).map_err(file_error)?;
    let metadata = fstat(&output).map_err(local_error)?;
    if (metadata.st_uid, metadata.st_gid) != (version.st_uid, version.st_gid) {
        fchown(
            &output,
            Some(Uid::from_raw(version.st_uid)),
            Some(Gid::from_raw(version.st_gid)),
        )
        .map_err(local_error)?;
    }
    if has_extended_attributes(&output)? {
        return Err(Error::Unsupported);
    }
    fchmod(&output, mode).map_err(local_error)?;

    staging.replace(
        output,
        &parent,
        |parent, name| {
            check()?;
            let mut bytes = Vec::with_capacity(expected.len());
            (&mut original)
                .take(expected.len() as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(file_error)?;
            if bytes != expected {
                return Err(Error::Conflict);
            }
            let current = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(replace_error)?;
            if !same_version(&version, &current) {
                return Err(Error::Conflict);
            }
            Ok(())
        },
        &check,
    )
}

struct EditDirectory<'a> {
    parent: &'a Dir,
    name: String,
}

impl<'a> EditDirectory<'a> {
    fn create(parent: &'a Dir) -> Result<(Self, Dir), Error> {
        let name = temporary_name(".termera-edit")?;
        mkdirat(parent, name.as_str(), Mode::RWXU).map_err(local_error)?;
        let directory = Self { parent, name };
        let fd = openat(
            parent,
            directory.name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(local_error)?;
        // Keep the draft private even after applying the original file mode.
        let metadata = fstat(&fd).map_err(local_error)?;
        if Mode::from_raw_mode(metadata.st_mode).intersects(Mode::RWXG | Mode::RWXO) {
            return Err(Error::PermissionDenied);
        }
        Ok((directory, Dir::from_std_file(File::from(fd))))
    }
}

impl Drop for EditDirectory<'_> {
    fn drop(&mut self) {
        let _ = self.parent.remove_dir(&self.name);
    }
}

fn open_original(parent: &Dir, name: &Path) -> Result<File, Error> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(replace_error)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(Error::Conflict);
    }
    let file = File::from(
        openat(
            parent,
            name,
            OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(replace_error)?,
    );
    // The lock serializes cooperating writers. The snapshot and directory
    // entry checks also detect changes made without taking the lock.
    flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|error| match error {
        Errno::WOULDBLOCK => Error::Conflict,
        _ => local_error(error),
    })?;
    if !same_version(&stat, &fstat(&file).map_err(local_error)?) {
        return Err(Error::Conflict);
    }
    Ok(file)
}

fn same_version(original: &Stat, current: &Stat) -> bool {
    (original.st_dev, original.st_ino) == (current.st_dev, current.st_ino)
        && (original.st_ctime, original.st_ctime_nsec) == (current.st_ctime, current.st_ctime_nsec)
        && (original.st_mtime, original.st_mtime_nsec) == (current.st_mtime, current.st_mtime_nsec)
        && original.st_size == current.st_size
        && (original.st_mode, original.st_nlink) == (current.st_mode, current.st_nlink)
        && (original.st_uid, original.st_gid) == (current.st_uid, current.st_gid)
}

fn has_extended_attributes(file: impl std::os::fd::AsFd) -> Result<bool, Error> {
    match flistxattr_query(file) {
        Ok(length) => Ok(length != 0),
        Err(Errno::NOTSUP) => Ok(false),
        Err(error) => Err(local_error(error)),
    }
}

fn replace_error(error: Errno) -> Error {
    match error {
        Errno::NOENT | Errno::LOOP | Errno::ISDIR => Error::Conflict,
        _ => local_error(error),
    }
}

fn local_error(error: Errno) -> Error {
    file_error(io::Error::from(error))
}
