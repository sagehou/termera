// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io::{Read, Seek, SeekFrom, Write},
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use cap_std::fs::File;
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::{
    sync::{OwnedSemaphorePermit, watch},
    time::timeout_at,
};
use tokio_util::sync::CancellationToken;

use super::{LocalFiles, Work, copy::StagingFile, exclusive, file_error, relative};

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;

/// A single staged destination. Dropping it discards any unpublished bytes.
pub struct LocalTransfer {
    work: Arc<Work>,
    size: u64,
    written: Arc<AtomicU64>,
    stage: Arc<Mutex<Option<OpenStage>>>,
}

struct OpenStage {
    // Close the Windows file handle before the staging guard removes its name.
    file: File,
    staging: StagingFile,
    _permit: OwnedSemaphorePermit,
}

impl LocalFiles {
    pub async fn start_transfer(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        size: u64,
    ) -> Result<LocalTransfer, Error> {
        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        self.work.check(request)?;
        let permit = self
            .readers
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let root = self.root.clone();
        let destination = relative(destination);
        let stage = self
            .work
            .perform(request, move || {
                let (staging, file) = StagingFile::at_destination(&root, &destination)?;
                Ok(OpenStage {
                    file,
                    staging,
                    _permit: permit,
                })
            })
            .await?;
        Ok(LocalTransfer {
            work: self.work.clone(),
            size,
            written: Arc::new(AtomicU64::new(0)),
            stage: Arc::new(Mutex::new(Some(stage))),
        })
    }
}

impl LocalTransfer {
    pub fn offset(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Check the staged prefix against this source before continuing at the
    /// last completed write. The final destination must still be vacant.
    pub async fn receive(
        &mut self,
        request: RequestContext<'_>,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        self.work.check(request)?;
        if source.size() != Some(self.size) {
            return Err(Error::SourceChanged);
        }
        let stop = cancel.child_token();
        let _cancel_on_drop = stop.clone().drop_guard();
        let cancelled = || stop.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        // A timed-out blocking write still owns the lock until it stops.
        let mut offset = self
            .with_stage(request, |stage, written| {
                let offset = written.load(Ordering::Relaxed);
                stage.file.set_len(offset).map_err(file_error)?;
                Ok(offset)
            })
            .await?;
        progress.send_replace(offset);

        let mut verified = 0;
        while verified < offset {
            let bytes = self.read(request, source, &stop, verified, offset).await?;
            let length = bytes.len() as u64;
            self.with_stage(request, move |stage, _| {
                stage
                    .file
                    .seek(SeekFrom::Start(verified))
                    .map_err(file_error)?;
                let mut staged = vec![0; bytes.len()];
                stage.file.read_exact(&mut staged).map_err(file_error)?;
                if staged != bytes {
                    return Err(Error::SourceChanged);
                }
                Ok(())
            })
            .await?;
            verified += length;
        }

        while offset < self.size {
            let bytes = self.read(request, source, &stop, offset, self.size).await?;
            let next = offset + bytes.len() as u64;
            self.with_stage(request, move |stage, written| {
                stage
                    .file
                    .seek(SeekFrom::Start(offset))
                    .map_err(file_error)?;
                stage.file.write_all(&bytes).map_err(file_error)?;
                written.store(next, Ordering::Relaxed);
                Ok(())
            })
            .await?;
            offset = next;
            progress.send_replace(offset);
        }

        self.publish(request, stop.clone()).await?;
        Ok(self.size)
    }

    async fn with_stage<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        operation: impl FnOnce(&mut OpenStage, &AtomicU64) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let slot = self.stage.clone();
        let written = self.written.clone();
        self.work
            .perform(request, move || {
                let mut slot = exclusive(&slot)?;
                operation(slot.as_mut().ok_or(Error::Unavailable)?, &written)
            })
            .await
    }

    async fn read(
        &self,
        request: RequestContext<'_>,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        offset: u64,
        end: u64,
    ) -> Result<Vec<u8>, Error> {
        let limit = NonZeroU32::new((end - offset).min(u64::from(MAX_READ_BYTES)) as u32)
            .ok_or(Error::Internal)?;
        let read = {
            let _entered = self.work.runtime.enter();
            timeout_at(
                request.deadline().into(),
                source.read_range(request, offset, limit),
            )
        };
        let bytes = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = read => result.map_err(|_| Error::DeadlineExceeded)??,
        };
        if bytes.is_empty() || bytes.len() > limit.get() as usize {
            return Err(Error::Unavailable);
        }
        Ok(bytes)
    }

    async fn publish(
        &self,
        request: RequestContext<'_>,
        stop: CancellationToken,
    ) -> Result<(), Error> {
        let slot = self.stage.clone();
        let written = self.written.clone();
        let size = self.size;
        let deadline = request.deadline();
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
            let mut slot = exclusive(&slot)?;
            check()?;
            let file = &slot.as_ref().ok_or(Error::Unavailable)?.file;
            if file.metadata().map_err(file_error)?.len() != size {
                return Err(Error::SourceChanged);
            }
            let OpenStage {
                file,
                staging,
                _permit,
            } = slot.take().ok_or(Error::Unavailable)?;
            written.store(0, Ordering::Relaxed);
            staging.publish(file, check)
        })?;
        self.work.wait(deadline, job).await
    }
}
