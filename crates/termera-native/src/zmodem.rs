// SPDX-License-Identifier: GPL-3.0-only

//! A staged local destination for a file received over ZMODEM.
//!
//! The terminal runtime pushes decoded bytes, while the local adapter publishes
//! a staged file through a `FileReader`. A bounded channel connects the two, so
//! a slow disk backpressures the transfer instead of buffering the whole file
//! in memory. Dropping an unpublished target cancels the staged transfer and
//! leaves the destination absent.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_files::{LocalFiles, LocalTransfer};
use termera_terminal::zmodem::{ZmodemSink, ZmodemTarget};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    CapabilityFuture, Error, Owner, RequestContext,
    files::{FileName, FilePath, FileReader, MAX_READ_BYTES},
};

/// One staging slot in the pipe. Eight 8 KiB subpackets bound the extra memory.
const CHANNEL_DEPTH: usize = 8;
/// The transfer must finish within this budget after the sender starts it.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Receives one file into the local folder the Files pane has open.
pub(super) struct LocalSink {
    files: Arc<LocalFiles>,
    owner: Owner,
    runtime: tokio::runtime::Handle,
}

impl LocalSink {
    pub(super) fn new(
        files: Arc<LocalFiles>,
        owner: Owner,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            files,
            owner,
            runtime,
        }
    }
}

impl ZmodemSink for LocalSink {
    fn open<'a>(&'a self, name: &'a str, size: u64) -> CapabilityFuture<'a, Box<dyn ZmodemTarget>> {
        Box::pin(async move {
            let name = FileName::new(name).map_err(|_| Error::InvalidInput)?;
            let destination = FilePath::default().join(name);
            let cancel = CancellationToken::new();
            let stopped = cancel.clone();
            let cancelled = move || stopped.is_cancelled();
            let request =
                RequestContext::new(self.owner, Instant::now() + TRANSFER_TIMEOUT, &cancelled);
            let transfer = self
                .files
                .start_transfer(request, &destination, size)
                .await?;
            let (sender, chunks) = mpsc::channel(CHANNEL_DEPTH);
            let (result, outcome) = oneshot::channel();
            let owner = self.owner;
            let stop = cancel.clone();
            self.runtime.spawn(async move {
                let mut transfer = transfer;
                let mut reader = ChannelReader::new(chunks, size);
                let (progress, _) = watch::channel(0);
                let stopped = stop.clone();
                let cancelled = move || stopped.is_cancelled();
                let request =
                    RequestContext::new(owner, Instant::now() + TRANSFER_TIMEOUT, &cancelled);
                let received = transfer
                    .receive(request, &mut reader, &stop, progress)
                    .await;
                let _ = result.send(received);
            });
            Ok(Box::new(LocalTarget {
                sender: Some(sender),
                cancel: Some(cancel),
                outcome: Some(outcome),
            }) as Box<dyn ZmodemTarget>)
        })
    }
}

struct LocalTarget {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    cancel: Option<CancellationToken>,
    outcome: Option<oneshot::Receiver<Result<u64, Error>>>,
}

impl ZmodemTarget for LocalTarget {
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            let sender = self.sender.as_ref().ok_or(Error::Internal)?;
            sender
                .send(chunk.to_vec())
                .await
                .map_err(|_| Error::Cancelled)
        })
    }

    fn commit(mut self: Box<Self>) -> CapabilityFuture<'static, ()> {
        Box::pin(async move {
            // Closing the pipe lets the staged reader reach EOF and publish.
            drop(self.sender.take());
            self.cancel.take();
            let outcome = self.outcome.take().ok_or(Error::Internal)?;
            match outcome.await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(Error::Internal),
            }
        })
    }
}

impl Drop for LocalTarget {
    fn drop(&mut self) {
        // An unpublished target releases its staging file.
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

/// Presents the received chunks to the staged transfer as one sequential file.
struct ChannelReader {
    chunks: mpsc::Receiver<Vec<u8>>,
    current: Vec<u8>,
    position: usize,
    size: Option<u64>,
    delivered: u64,
}

impl ChannelReader {
    fn new(chunks: mpsc::Receiver<Vec<u8>>, size: u64) -> Self {
        Self {
            chunks,
            current: Vec::new(),
            position: 0,
            size: Some(size),
            delivered: 0,
        }
    }
}

impl FileReader for ChannelReader {
    fn size(&self) -> Option<u64> {
        self.size
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: std::num::NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            // The staged transfer reads forward only, one range at a time.
            if offset != self.delivered {
                return Err(Error::Unsupported);
            }
            let limit = limit.get().min(MAX_READ_BYTES) as usize;
            let mut bytes = Vec::with_capacity(limit);
            while bytes.len() < limit {
                if self.position == self.current.len() {
                    self.current.clear();
                    self.position = 0;
                    let Some(chunk) = self.chunks.recv().await else {
                        break;
                    };
                    self.current = chunk;
                    continue;
                }
                let available = self.current.len() - self.position;
                let take = available.min(limit - bytes.len());
                bytes.extend_from_slice(&self.current[self.position..self.position + take]);
                self.position += take;
            }
            self.delivered = self.delivered.saturating_add(bytes.len() as u64);
            Ok(bytes)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;
    use crate::domain::{TenantId, UserId};

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        }
    }

    fn request() -> RequestContext<'static> {
        RequestContext::new(owner(), Instant::now() + Duration::from_secs(10), &|| false)
    }

    #[tokio::test]
    async fn the_reader_joins_chunks_and_reports_the_declared_size() {
        let (sender, receiver) = mpsc::channel(4);
        let mut reader = ChannelReader::new(receiver, 7);
        sender.send(b"ter".to_vec()).await.unwrap();
        sender.send(b"mera".to_vec()).await.unwrap();
        drop(sender);
        assert_eq!(reader.size(), Some(7));
        let first = reader
            .read_range(request(), 0, NonZeroU32::new(4).unwrap())
            .await
            .unwrap();
        assert_eq!(first, b"term");
        let second = reader
            .read_range(request(), 4, NonZeroU32::new(4).unwrap())
            .await
            .unwrap();
        assert_eq!(second, b"era");
        let end = reader
            .read_range(request(), 7, NonZeroU32::new(4).unwrap())
            .await
            .unwrap();
        assert!(end.is_empty());
    }

    #[tokio::test]
    async fn the_reader_refuses_a_backwards_range() {
        let (_sender, receiver) = mpsc::channel(1);
        let mut reader = ChannelReader::new(receiver, 4);
        assert_eq!(
            reader
                .read_range(request(), 2, NonZeroU32::new(2).unwrap())
                .await,
            Err(Error::Unsupported)
        );
    }
}
