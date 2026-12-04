// SPDX-License-Identifier: GPL-3.0-only

use std::{num::NonZeroU32, sync::Arc, time::Instant};

use russh_sftp::{
    client::error::Error as SftpError,
    protocol::{FileAttributes, OpenFlags, Packet, SftpHandle, SftpString, StatusCode},
};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, FileReader},
};
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

use super::{
    Peer, SftpFiles, UploadCleanup, WRITE_BYTES, bounded, check_owner, remote_path, scoped, within,
    write_file,
};
use crate::ssh::sftp::{COPY_DATA, IO_TIMEOUT};

/// A single upload in one Files session, tied to its original SSH provider.
pub struct SftpUpload {
    files: Arc<SftpFiles>,
    destination: SftpString,
    size: u64,
    partial: Option<RemotePartial>,
}

impl SftpFiles {
    pub fn start_upload(
        self: &Arc<Self>,
        request: RequestContext<'_>,
        destination: &FilePath,
        size: u64,
    ) -> Result<SftpUpload, Error> {
        check_owner(self.owner, request)?;
        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        Ok(SftpUpload {
            files: self.clone(),
            destination: remote_path(destination)?,
            size,
            partial: None,
        })
    }
}

impl SftpUpload {
    pub fn offset(&self) -> u64 {
        self.partial.as_ref().map_or(0, |partial| partial.offset)
    }

    /// Retain acknowledged bytes on retryable errors if the server advertises
    /// copy-data. Resume by copying them into an exclusively opened new file.
    pub async fn send(
        &mut self,
        request: RequestContext<'_>,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        check_owner(self.files.owner, request)?;
        if source.size() != Some(self.size) {
            return Err(Error::SourceChanged);
        }
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        let peer = within(cancel, request, self.files.connect(request)).await?;
        if !peer.hardlink || (self.partial.is_some() && !peer.copy_data) {
            return Err(Error::Unsupported);
        }
        within(cancel, request, peer.confirm_absent(&self.destination)).await?;
        let readable = peer.copy_data;
        let mut cleanup = UploadCleanup::open(peer, request, &self.destination, readable).await?;
        let peer = cleanup.peer();
        let handle = cleanup.handle();
        let start = self.offset();
        progress.send_replace(start);
        let prepared = within(cancel, request, async {
            if let Some(partial) = &self.partial {
                copy_prefix(peer, partial.path(), handle, start).await?;
                verify_prefix(peer, handle, request, source, start).await?;
            }
            Ok(())
        })
        .await;
        let written = if prepared.is_ok() {
            // Until this point the old prefix is the only valid checkpoint.
            if let Some(partial) = self.partial.take() {
                partial.remove(peer).await;
            }
            tokio::select! {
                biased;
                _ = peer.stop.cancelled() => Err(Error::Cancelled),
                result = within(
                    cancel, request,
                    write_file(peer, handle, request, source, self.size, start, &progress),
                ) => result,
            }
        } else {
            prepared
        };
        let closed = cleanup.close().await;
        let peer = cleanup.peer();

        let result = async {
            written?;
            closed?;
            request.check()?;
            bounded(
                &peer.stop,
                request.deadline().saturating_duration_since(Instant::now()),
                peer.publish(&cleanup.staged, &self.destination),
            )
            .await?;
            Ok(self.size)
        }
        .await;
        let offset = *progress.borrow();
        if prepared.is_ok()
            && peer.copy_data
            && offset > 0
            && matches!(
                result,
                Err(Error::Cancelled
                    | Error::DeadlineExceeded
                    | Error::Unavailable
                    | Error::ResourceExhausted)
            )
        {
            self.partial = Some(RemotePartial {
                files: self.files.clone(),
                path: Some(cleanup.staged.clone()),
                offset,
                runtime: cleanup.runtime.clone(),
            });
            cleanup.peer = None;
        } else {
            cleanup.remove().await;
        }
        result
    }
}

// Retain a single opaque temporary name and clean it up even when the caller
// drops the transfer between attempts. Failed connections may leave a private file.
struct RemotePartial {
    files: Arc<SftpFiles>,
    path: Option<SftpString>,
    offset: u64,
    runtime: Handle,
}

impl RemotePartial {
    fn path(&self) -> &SftpString {
        self.path
            .as_ref()
            .expect("the partial has not been removed")
    }

    async fn remove(mut self, peer: &Peer) {
        if matches!(
            scoped(&peer.stop, peer.session.remove(self.path().clone())).await,
            Ok(_) | Err(Error::NotFound)
        ) {
            self.path = None;
        }
    }
}

impl Drop for RemotePartial {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        let files = self.files.clone();
        self.runtime.spawn(async move {
            let request = RequestContext::new(files.owner, Instant::now() + IO_TIMEOUT, &|| false);
            if let Ok(peer) = files.connect(request).await {
                let _ = within(
                    &peer.stop,
                    request,
                    scoped(&peer.stop, peer.session.remove(path)),
                )
                .await;
            }
        });
    }
}

async fn copy_prefix(
    peer: &Peer,
    path: &SftpString,
    output: &SftpHandle,
    size: u64,
) -> Result<(), Error> {
    // v3 cannot open an existing file for writing without following links.
    // The old name is only a reader; all writes target the exclusive handle.
    let attrs = scoped(&peer.stop, peer.session.lstat(path.clone()))
        .await
        .map_err(|error| {
            if error == Error::NotFound {
                Error::SourceChanged
            } else {
                error
            }
        })?
        .attrs;
    check_partial(&attrs, size)?;
    let donor = scoped(
        &peer.stop,
        peer.session
            .open(path.clone(), OpenFlags::READ, FileAttributes::empty()),
    )
    .await?
    .handle;
    let result = async {
        let attrs = scoped(&peer.stop, peer.session.fstat(&donor)).await?.attrs;
        check_partial(&attrs, size)?;
        let mut offset = 0;
        while offset < size {
            let length = (size - offset).min(4 * 1024 * 1024);
            let packet = copy_data_request(&donor, output, offset, length)?;
            scoped(&peer.stop, async {
                match peer.session.extended(COPY_DATA, packet).await? {
                    Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
                    Packet::Status(status) => Err(SftpError::Status(status)),
                    _ => Err(SftpError::UnexpectedPacket),
                }
            })
            .await?;
            offset += length;
        }
        Ok(())
    }
    .await;
    let closed = scoped(&peer.stop, peer.session.close(donor)).await;
    result.and(closed.map(|_| ()))
}

fn check_partial(attrs: &FileAttributes, size: u64) -> Result<(), Error> {
    if !attrs.is_regular()
        || attrs.size.is_none_or(|len| len < size)
        || attrs.permissions.is_none_or(|mode| mode & 0o777 != 0o600)
    {
        return Err(Error::SourceChanged);
    }
    Ok(())
}

fn copy_data_request(
    input: &SftpHandle,
    output: &SftpHandle,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, Error> {
    // OpenSSH PROTOCOL, "copy-data": handle, offset, length, handle, offset.
    let mut packet = Vec::new();
    for (handle, length) in [(input, Some(length)), (output, None)] {
        let bytes = handle.as_bytes();
        let len = u32::try_from(bytes.len()).map_err(|_| Error::InvalidInput)?;
        packet.extend(len.to_be_bytes());
        packet.extend_from_slice(bytes);
        packet.extend(offset.to_be_bytes());
        if let Some(length) = length {
            packet.extend(length.to_be_bytes());
        }
    }
    Ok(packet)
}

async fn verify_prefix(
    peer: &Peer,
    output: &SftpHandle,
    request: RequestContext<'_>,
    source: &mut dyn FileReader,
    size: u64,
) -> Result<(), Error> {
    let attrs = scoped(&peer.stop, peer.session.fstat(output)).await?.attrs;
    if attrs.size != Some(size) {
        return Err(Error::SourceChanged);
    }
    let mut offset = 0;
    while offset < size {
        request.check()?;
        let limit = NonZeroU32::new((size - offset).min(u64::from(WRITE_BYTES)) as u32)
            .ok_or(Error::Internal)?;
        let expected = source.read_range(request, offset, limit).await?;
        if expected.is_empty() || expected.len() > limit.get() as usize {
            return Err(Error::SourceChanged);
        }
        let mut verified = 0;
        while verified < expected.len() {
            let remaining = (expected.len() - verified) as u32;
            let data = scoped(
                &peer.stop,
                peer.session
                    .read(output, offset + verified as u64, remaining),
            )
            .await?
            .data;
            if data.is_empty() || !expected[verified..].starts_with(&data) {
                return Err(Error::SourceChanged);
            }
            verified += data.len();
        }
        offset += expected.len() as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_data_encodes_two_opaque_handles_and_the_range() {
        let request = copy_data_request(
            &SftpHandle::from(&[0xff_u8, 0]),
            &SftpHandle::from(&[0x80_u8]),
            0x0102_0304_0506_0708,
            0x1112_1314_1516_1718,
        )
        .unwrap();
        assert_eq!(
            request,
            [
                0, 0, 0, 2, 0xff, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16,
                0x17, 0x18, 0, 0, 0, 1, 0x80, 1, 2, 3, 4, 5, 6, 7, 8,
            ]
        );
    }
}
