// SPDX-License-Identifier: GPL-3.0-only

use russh_sftp::{
    client::error::Error as SftpError,
    protocol::{FileAttributes, OpenFlags, SftpString, Status, StatusCode},
};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, MAX_READ_BYTES},
};
use tokio_util::sync::CancellationToken;

use super::{
    Peer, SftpFiles, UploadCleanup, WRITE_BYTES, bounded, check_owner, remote_path, scoped,
    sibling_name, within,
};
use crate::ssh::sftp::{IO_TIMEOUT, is_eof, status_error};

impl SftpFiles {
    /// Replace a text editor's original with a complete, verified draft.
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: &[u8],
        replacement: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        check_owner(self.owner, request)?;
        if path.components().is_empty()
            || expected.len() > MAX_READ_BYTES as usize
            || replacement.len() > MAX_READ_BYTES as usize
        {
            return Err(Error::InvalidInput);
        }
        let destination = remote_path(path)?;
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(self.owner, request.deadline(), &cancelled);
        let peer = within(cancel, request, self.connect(request)).await?;
        if !peer.posix_rename {
            return Err(Error::Unsupported);
        }
        let original = within(cancel, request, version(&peer, &destination)).await?;
        if original.size != expected.len() as u64 {
            return Err(Error::Conflict);
        }

        let mut cleanup = open_private(peer, request, &destination).await?;
        let written = within(
            cancel,
            request,
            write_draft(&cleanup, original, replacement),
        )
        .await;
        let closed = cleanup.close().await;
        let peer = cleanup.peer();
        let result = async {
            written?;
            closed?;
            within(
                cancel,
                request,
                check_original(peer, &destination, original, expected),
            )
            .await?;
            request.check()?;
            // Once rename is in flight, wait for the reply within the request budget.
            let budget = request
                .deadline()
                .saturating_duration_since(std::time::Instant::now())
                .min(IO_TIMEOUT);
            bounded(
                &peer.stop,
                budget,
                rename(peer, &cleanup.staged, &destination),
            )
            .await
            .map_err(|error| match error {
                Error::DeadlineExceeded | Error::Cancelled => Error::OutcomeUnknown,
                error => error,
            })
        }
        .await;
        cleanup.remove().await;
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: u32,
}

impl Version {
    fn from_attributes(attrs: FileAttributes) -> Result<Self, Error> {
        let permissions = attrs.permissions.ok_or(Error::Unsupported)?;
        if !attrs.is_regular() {
            return Err(Error::Conflict);
        }
        let mode = permissions & 0o7777;
        if mode & 0o7000 != 0 {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            size: attrs.size.ok_or(Error::Unsupported)?,
            mode,
            uid: attrs.uid.ok_or(Error::Unsupported)?,
            gid: attrs.gid.ok_or(Error::Unsupported)?,
            modified: attrs.mtime.ok_or(Error::Unsupported)?,
        })
    }
}

async fn version(peer: &Peer, path: &SftpString) -> Result<Version, Error> {
    Version::from_attributes(
        scoped(&peer.stop, peer.session.lstat(path.clone()))
            .await?
            .attrs,
    )
}

async fn open_private(
    peer: Peer,
    request: RequestContext<'_>,
    destination: &SftpString,
) -> Result<UploadCleanup, Error> {
    let directory = sibling_name(destination)?;
    let staged = directory.join("draft");
    if staged.len() > 4096 {
        return Err(Error::InvalidInput);
    }
    let mode = FileAttributes {
        permissions: Some(0o700),
        ..Default::default()
    };
    let budget = request
        .deadline()
        .saturating_duration_since(std::time::Instant::now());
    request.check()?;
    bounded(
        &peer.stop,
        budget,
        scoped(&peer.stop, peer.session.mkdir(directory.clone(), mode)),
    )
    .await?;
    let cleanup = UploadCleanup::new(peer, staged, Some(directory.clone()));
    let peer = cleanup.peer();
    let attrs = within(
        &peer.stop,
        request,
        scoped(&peer.stop, peer.session.lstat(directory)),
    )
    .await?
    .attrs;
    if !attrs.is_dir() || attrs.permissions.is_none_or(|mode| mode & 0o777 != 0o700) {
        return Err(Error::Unsupported);
    }
    cleanup.open_file(request, false).await
}

async fn write_draft(
    target: &UploadCleanup,
    original: Version,
    replacement: &[u8],
) -> Result<(), Error> {
    let peer = target.peer();
    let handle = target.handle();
    let mut offset = 0;
    for chunk in replacement.chunks(WRITE_BYTES as usize) {
        scoped(
            &peer.stop,
            peer.session.write(handle, offset, chunk.to_vec()),
        )
        .await?;
        offset += chunk.len() as u64;
    }
    let staged = scoped(&peer.stop, peer.session.fstat(handle)).await?.attrs;
    let change_owner = staged.uid != Some(original.uid) || staged.gid != Some(original.gid);
    let permissions = FileAttributes {
        uid: change_owner.then_some(original.uid),
        gid: change_owner.then_some(original.gid),
        permissions: Some(original.mode),
        ..Default::default()
    };
    scoped(&peer.stop, peer.session.fsetstat(handle, permissions)).await?;
    let attrs = scoped(&peer.stop, peer.session.fstat(handle)).await?.attrs;
    if attrs.size != Some(replacement.len() as u64)
        || attrs.uid != Some(original.uid)
        || attrs.gid != Some(original.gid)
        || attrs
            .permissions
            .is_none_or(|mode| mode & 0o7777 != original.mode)
    {
        return Err(Error::Unsupported);
    }
    if peer.fsync {
        scoped(&peer.stop, peer.session.fsync(handle)).await?;
    }
    Ok(())
}

async fn check_original(
    peer: &Peer,
    path: &SftpString,
    original: Version,
    expected: &[u8],
) -> Result<(), Error> {
    if version(peer, path).await? != original {
        return Err(Error::Conflict);
    }
    let handle = scoped(
        &peer.stop,
        peer.session.open(
            path.clone(),
            OpenFlags::READ | OpenFlags::WRITE,
            FileAttributes::empty(),
        ),
    )
    .await?
    .handle;
    let checked = async {
        let opened = scoped(&peer.stop, peer.session.fstat(&handle)).await?.attrs;
        if Version::from_attributes(opened)? != original {
            return Err(Error::Conflict);
        }
        let mut offset = 0;
        while offset < expected.len() {
            let limit = (expected.len() - offset).min(WRITE_BYTES as usize) as u32;
            let data = scoped(&peer.stop, async {
                match peer.session.read(&handle, offset as u64, limit).await {
                    Err(error) if is_eof(&error) => Ok(Vec::new()),
                    result => result.map(|data| data.data),
                }
            })
            .await?;
            if data.is_empty()
                || data.len() > limit as usize
                || !expected[offset..].starts_with(&data)
            {
                return Err(Error::Conflict);
            }
            offset += data.len();
        }
        Ok(())
    }
    .await;
    let closed = scoped(&peer.stop, peer.session.close(&handle)).await;
    checked?;
    closed?;
    if version(peer, path).await? != original {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn rename(peer: &Peer, staged: &SftpString, destination: &SftpString) -> Result<(), Error> {
    rename_result(
        peer.session
            .posix_rename(staged.clone(), destination.clone())
            .await,
    )
}

fn rename_result(result: Result<Status, SftpError>) -> Result<(), Error> {
    match result {
        Ok(_) => Ok(()),
        Err(SftpError::Status(status))
            if !matches!(
                status.status_code,
                StatusCode::NoConnection | StatusCode::ConnectionLost
            ) =>
        {
            Err(status_error(SftpError::Status(status)))
        }
        Err(_) => Err(Error::OutcomeUnknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_rename_reply_is_distinct_from_a_server_rejection() {
        let refused = |status_code| {
            SftpError::Status(Status {
                id: 1,
                status_code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert_eq!(
            rename_result(Err(SftpError::Timeout)),
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(
            rename_result(Err(refused(StatusCode::ConnectionLost))),
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(
            rename_result(Err(refused(StatusCode::OpUnsupported))),
            Err(Error::Unsupported)
        );
    }
}
