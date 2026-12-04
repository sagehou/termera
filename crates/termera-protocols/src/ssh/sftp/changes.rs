// SPDX-License-Identifier: GPL-3.0-only

use std::{future::Future, time::Instant};

use russh_sftp::protocol::{FileAttributes, SftpString};
use termera_domain::{Error, RequestContext, files::FilePath};

use super::{Peer, SftpFiles, bounded, check_owner, remote_path, scoped, within};

impl SftpFiles {
    pub async fn create_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        check_owner(self.owner, request)?;
        let path = entry_path(path)?;
        let peer = self.connect(request).await?;
        within(&peer.stop, request, peer.confirm_absent(&path)).await?;
        let mode = FileAttributes {
            permissions: Some(0o700),
            ..Default::default()
        };
        mutate(
            &peer,
            request,
            scoped(&peer.stop, peer.session.mkdir(path, mode)),
        )
        .await?;
        Ok(())
    }

    /// Use SFTP v3 rename, whose contract requires an unused destination.
    pub async fn rename_new(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
    ) -> Result<(), Error> {
        check_owner(self.owner, request)?;
        let source = entry_path(source)?;
        let destination = entry_path(destination)?;
        let peer = self.connect(request).await?;
        within(&peer.stop, request, peer.confirm_absent(&destination)).await?;
        mutate(
            &peer,
            request,
            scoped(&peer.stop, peer.session.rename(source, destination)),
        )
        .await?;
        Ok(())
    }

    /// Remove one non-directory entry. A symlink is removed as an entry.
    pub async fn remove_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        check_owner(self.owner, request)?;
        let path = entry_path(path)?;
        let peer = self.connect(request).await?;
        mutate(
            &peer,
            request,
            scoped(&peer.stop, peer.session.remove(path)),
        )
        .await?;
        Ok(())
    }

    /// Remove an empty directory through the server's non-recursive operation.
    pub async fn remove_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        check_owner(self.owner, request)?;
        let path = entry_path(path)?;
        let peer = self.connect(request).await?;
        mutate(&peer, request, scoped(&peer.stop, peer.session.rmdir(path))).await?;
        Ok(())
    }
}

fn entry_path(path: &FilePath) -> Result<SftpString, Error> {
    if path.components().is_empty() {
        return Err(Error::InvalidInput);
    }
    remote_path(path)
}

async fn mutate<T>(
    peer: &Peer,
    request: RequestContext<'_>,
    operation: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    request.check()?;
    let budget = request.deadline().saturating_duration_since(Instant::now());
    // The server may have committed once a mutating request is in flight.
    bounded(&peer.stop, budget, operation).await
}
