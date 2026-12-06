// SPDX-License-Identifier: GPL-3.0-only

mod wire;

use std::{future::Future, num::NonZeroU32, sync::Arc, time::Instant};

use termera_domain::{
    CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, Owner, RequestContext,
    files::{FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{
    CHANNEL_TIMEOUT, SshConnection, SshOptions, SshProvider,
    transport::{bounded, check_owner, within},
};
use wire::Wire;

const MAX_CONNECTIONS: usize = 8;
const MAX_REMOTE_PATH: usize = 4095;

// Only the positional argument comes from the user. It is quoted separately.
const DOWNLOAD: &[u8] = include_bytes!("scp/download.sh");
const UPLOAD: &[u8] = include_bytes!("scp/upload.sh");

/// OpenSSH legacy SCP transfers for one verified SSH profile.
/// Paths are relative to the remote account's initial directory.
pub struct ScpFiles {
    ssh: SshProvider,
    owner: Owner,
    profile: ConnectionProfile,
    options: SshOptions,
    lifetime: CancellationToken,
    slots: Arc<Semaphore>,
}

impl ScpFiles {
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
            ssh,
            owner,
            profile,
            options,
            lifetime: shutdown.child_token(),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    async fn connect(&self, request: RequestContext<'_>, command: Vec<u8>) -> Result<Peer, Error> {
        check_owner(self.owner, request)?;
        let stop = self.lifetime.child_token();
        let release = stop.clone().drop_guard();
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let (connection, channel) = within(&stop, request, async {
            let connection =
                Box::pin(
                    self.ssh
                        .connect(self.owner, &self.profile, &self.options, &stop),
                )
                .await?;
            let channel = connection.exec_channel(&stop, command).await?;
            Ok((connection, channel))
        })
        .await?;
        Ok(Peer {
            wire: Wire::new(channel),
            stop,
            _release: release,
            _connection: connection,
            _permit: permit,
        })
    }

    /// Open one file for sequential reads. Restart the download after a failed read.
    pub async fn open_read(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<ScpFile, Error> {
        check_owner(self.owner, request)?;
        let path = remote_path(path)?;
        let name = path.rsplit(|value| *value == b'/').next().unwrap();
        let mut peer = self.connect(request, command(DOWNLOAD, &path)).await?;
        let size = exchange(&peer.stop, request, async {
            peer.wire.send(vec![0]).await?;
            let size = peer.wire.header(name).await?;
            peer.wire.send(vec![0]).await?;
            Ok(size)
        })
        .await?;
        let peer = if size == 0 {
            finish_download(&mut peer, request).await?;
            None
        } else {
            Some(peer)
        };
        Ok(ScpFile {
            owner: self.owner,
            size,
            offset: 0,
            peer,
        })
    }

    /// Send a size-known regular file and publish it at a vacant remote name.
    /// The remote shell must provide the OpenSSH scp, mktemp and ln -T commands.
    pub async fn upload_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        check_owner(self.owner, request)?;
        let destination = remote_path(destination)?;
        let size = source.size().ok_or(Error::Unsupported)?;
        let mut peer = within(
            cancel,
            request,
            self.connect(request, command(UPLOAD, &destination)),
        )
        .await?;
        let stop = peer.stop.clone();
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(Error::Cancelled),
            result = within(cancel, request, upload_contents(&mut peer, request, source, size, &progress)) => result?,
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        request.check()?;
        // A disconnected SCP sink can also see EOF. Publish only after an explicit request.
        let budget = request.deadline().saturating_duration_since(Instant::now());
        bounded(&stop, budget.min(CHANNEL_TIMEOUT), async {
            peer.wire.send(b"publish\n".to_vec()).await?;
            peer.wire.finish().await
        })
        .await?;
        Ok(size)
    }
}

impl Drop for ScpFiles {
    fn drop(&mut self) {
        self.lifetime.cancel();
    }
}

struct Peer {
    wire: Wire,
    stop: CancellationToken,
    _release: DropGuard,
    _connection: SshConnection,
    _permit: OwnedSemaphorePermit,
}

pub struct ScpFile {
    owner: Owner,
    size: u64,
    offset: u64,
    peer: Option<Peer>,
}

impl FileReader for ScpFile {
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
            check_owner(self.owner, request)?;
            if offset != self.offset {
                return Err(Error::Unsupported);
            }
            if offset >= self.size {
                return Ok(Vec::new());
            }
            // A dropped read may have consumed bytes, so release that stream.
            let mut peer = self.peer.take().ok_or(Error::Unavailable)?;
            let count = (self.size - offset).min(u64::from(limit.get().min(MAX_READ_BYTES)));
            let bytes = exchange(&peer.stop, request, peer.wire.read(count as usize)).await?;
            let next = offset + bytes.len() as u64;
            if next == self.size {
                // Hold the last chunk until the sender confirms a complete file.
                finish_download(&mut peer, request).await?;
            } else {
                self.peer = Some(peer);
            }
            self.offset = next;
            Ok(bytes)
        })
    }
}

async fn finish_download(peer: &mut Peer, request: RequestContext<'_>) -> Result<(), Error> {
    exchange(&peer.stop, request, async {
        peer.wire.ack().await?;
        peer.wire.send(vec![0]).await?;
        peer.wire.finish().await
    })
    .await
}

async fn upload_contents(
    peer: &mut Peer,
    request: RequestContext<'_>,
    source: &mut dyn FileReader,
    size: u64,
    progress: &watch::Sender<u64>,
) -> Result<(), Error> {
    exchange(&peer.stop, request, async {
        peer.wire.ack().await?;
        peer.wire
            .send(format!("C0600 {size} file\n").into_bytes())
            .await?;
        peer.wire.ack().await
    })
    .await?;
    let mut offset = 0;
    while offset < size {
        request.check()?;
        let count = (size - offset).min(u64::from(MAX_READ_BYTES)) as u32;
        let bytes = source
            .read_range(request, offset, NonZeroU32::new(count).unwrap())
            .await?;
        if bytes.is_empty() || bytes.len() > count as usize {
            return Err(Error::Unavailable);
        }
        let received = bytes.len() as u64;
        exchange(&peer.stop, request, peer.wire.send(bytes)).await?;
        offset += received;
        progress.send_replace(offset);
    }
    exchange(&peer.stop, request, async {
        peer.wire.send(vec![0]).await?;
        peer.wire.ack().await?;
        // Finish the OpenSSH sink so the shell can read the publication decision.
        peer.wire.send(b"E\n".to_vec()).await?;
        peer.wire.ack().await
    })
    .await
}

async fn exchange<T>(
    stop: &CancellationToken,
    request: RequestContext<'_>,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    within(stop, request, bounded(stop, CHANNEL_TIMEOUT, work)).await
}

fn remote_path(path: &FilePath) -> Result<Vec<u8>, Error> {
    if path.components().is_empty() {
        return Err(Error::InvalidInput);
    }
    let mut result = vec![b'.'];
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
        if result.len() + bytes.len() >= MAX_REMOTE_PATH
            || bytes.contains(&b'\n')
            || bytes.contains(&b'\r')
        {
            return Err(Error::InvalidInput);
        }
        result.push(b'/');
        result.extend_from_slice(bytes);
    }
    Ok(result)
}

fn command(script: &[u8], path: &[u8]) -> Vec<u8> {
    let mut command = b"sh -c ".to_vec();
    quote(&mut command, script);
    command.extend_from_slice(b" termera-scp ");
    quote(&mut command, path);
    command
}

fn quote(command: &mut Vec<u8>, word: &[u8]) {
    command.push(b'\'');
    for byte in word {
        if *byte == b'\'' {
            command.extend_from_slice(b"'\\''");
        } else {
            command.push(*byte);
        }
    }
    command.push(b'\'');
}

#[cfg(test)]
mod tests {
    use termera_domain::files::FileName;

    use super::*;

    #[test]
    fn shell_quotes_keep_path_characters_inside_one_argument() {
        let name = FileName::new("-name '$special' $(literal)").unwrap();
        let path = remote_path(&FilePath::default().join(name)).unwrap();
        assert_eq!(
            command(b"exec scp -f -- \"$1\"", &path),
            b"sh -c 'exec scp -f -- \"$1\"' termera-scp './-name '\\''$special'\\'' $(literal)'",
        );
    }

    #[test]
    fn wire_paths_reject_control_line_separators_and_oversized_names() {
        assert_eq!(remote_path(&FilePath::default()), Err(Error::InvalidInput));
        for name in [
            "two\nlines".to_owned(),
            "bad\rname".to_owned(),
            "x".repeat(MAX_REMOTE_PATH),
        ] {
            let path = FilePath::default().join(FileName::new(name).unwrap());
            assert_eq!(remote_path(&path), Err(Error::InvalidInput));
        }
    }
}
