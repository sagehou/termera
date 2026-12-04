// SPDX-License-Identifier: GPL-3.0-only

use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use termera_domain::{Error, Owner, RequestContext};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::{CancellationToken, DropGuard, WaitForCancellationFutureOwned};

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn check_owner(owner: Owner, request: RequestContext<'_>) -> Result<(), Error> {
    request.check()?;
    if owner == request.owner() {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

pub(super) async fn within<T>(
    stop: &CancellationToken,
    request: RequestContext<'_>,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    request.check()?;
    let budget = request.deadline().saturating_duration_since(Instant::now());
    let result = bounded(stop, budget, work).await;
    request.check()?;
    result
}

pub(super) async fn bounded<T>(
    stop: &CancellationToken,
    duration: Duration,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Error::Cancelled),
        result = tokio::time::timeout(duration, work) => result.unwrap_or(Err(Error::DeadlineExceeded)),
    }
}

/// Dropping the connection owner wakes the SSH worker even during key exchange.
/// Russh moves the stream into its own task before returning the client handle.
pub(super) struct ScopedIo<T> {
    io: T,
    read_stop: Pin<Box<WaitForCancellationFutureOwned>>,
    write_stop: Pin<Box<WaitForCancellationFutureOwned>>,
    _release: Option<DropGuard>,
}

impl<T> ScopedIo<T> {
    pub(super) fn new(io: T, stop: CancellationToken) -> Self {
        Self {
            io,
            read_stop: Box::pin(stop.clone().cancelled_owned()),
            write_stop: Box::pin(stop.cancelled_owned()),
            _release: None,
        }
    }

    /// Cancel the bridge when its consumer drops the transport.
    pub(super) fn owned(io: T, stop: CancellationToken) -> Self {
        let mut scoped = Self::new(io, stop.clone());
        scoped._release = Some(stop.drop_guard());
        scoped
    }
}

fn closed() -> io::Error {
    io::ErrorKind::ConnectionAborted.into()
}

impl<T: AsyncRead + Unpin> AsyncRead for ScopedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(closed()));
        }
        Pin::new(&mut self.io).poll_read(cx, buffer)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ScopedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write_stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(closed()));
        }
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(closed()));
        }
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(closed()));
        }
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
