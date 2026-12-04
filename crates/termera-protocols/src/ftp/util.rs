// SPDX-License-Identifier: GPL-3.0-only

use std::{
    future::Future,
    time::{Duration, Instant},
};

use termera_domain::{Error, Owner, RequestContext};
use tokio_util::sync::CancellationToken;

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(5);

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
        result = tokio::time::timeout(duration, work) => {
            result.unwrap_or(Err(Error::DeadlineExceeded))
        }
    }
}
