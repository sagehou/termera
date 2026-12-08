// SPDX-License-Identifier: GPL-3.0-only

//! Streaming helpers shared by the SQL adapters.

use std::sync::atomic::{AtomicUsize, Ordering};

use termera_domain::{Error, RequestContext};
use tokio::sync::{mpsc, oneshot};

use crate::{
    CANCEL_POLL_INTERVAL, Column, MAX_BATCH_BYTES, MAX_BATCH_ROWS, QueryActivity, QueryResult, Row,
    RowPage, RowStream, UpdateResult,
};

pub(crate) enum Started {
    Rows(Vec<Column>),
    Affected(UpdateResult),
}

/// Accumulate rows into the framework's bounded page shape. A single oversized
/// row is delivered alone rather than truncated.
pub(crate) struct PageBuilder {
    rows: Vec<Row>,
    bytes: usize,
}

impl PageBuilder {
    pub(crate) fn new() -> Self {
        Self {
            rows: Vec::new(),
            bytes: 0,
        }
    }

    pub(crate) fn push(&mut self, row: Row) -> Result<Option<RowPage>, Error> {
        let row_bytes = row.encoded_len();
        if !self.rows.is_empty()
            && (self.rows.len() >= MAX_BATCH_ROWS
                || self.bytes.saturating_add(row_bytes) > MAX_BATCH_BYTES)
        {
            let page = RowPage::new(std::mem::take(&mut self.rows), false)?;
            self.bytes = 0;
            self.rows.push(row);
            self.bytes = row_bytes;
            return Ok(Some(page));
        }
        self.bytes = self.bytes.saturating_add(row_bytes);
        self.rows.push(row);
        if self.rows.len() >= MAX_BATCH_ROWS {
            let page = RowPage::new(std::mem::take(&mut self.rows), false)?;
            self.bytes = 0;
            return Ok(Some(page));
        }
        Ok(None)
    }

    pub(crate) fn finish(self) -> Result<RowPage, Error> {
        RowPage::new(self.rows, true)
    }
}

pub(crate) fn send_started(
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    started: Started,
) -> Result<(), Error> {
    meta.take()
        .ok_or(Error::Internal)?
        .send(Ok(started))
        .map_err(|_| Error::Cancelled)
}

pub(crate) fn send_page(
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
    page: RowPage,
    activity: &QueryActivity,
) -> Result<(), Error> {
    let sender = rows.as_ref().ok_or(Error::Internal)?;
    let mut item = Ok(page);
    loop {
        activity.check()?;
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(returned)) => {
                item = returned;
                std::thread::sleep(CANCEL_POLL_INTERVAL);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Cancelled),
        }
    }
}

/// Deliver rows that an adapter already materialized in memory. The producer
/// remains bounded by [`RowPage`] and stops promptly when the caller cancels or
/// drops the stream.
pub(crate) fn materialized_rows(
    columns: Vec<Column>,
    rows: Vec<Row>,
    activity: QueryActivity,
) -> Result<QueryResult, Error> {
    let (sender, receiver) = mpsc::channel(4);
    let worker = activity.clone();
    tokio::spawn(async move {
        let mut pages = PageBuilder::new();
        for row in rows {
            if let Err(error) = worker.check() {
                let _ = sender.try_send(Err(error));
                worker.complete();
                return;
            }
            match pages.push(row) {
                Ok(Some(page)) => {
                    if let Err(error) = send_materialized_page(&sender, page, &worker).await {
                        let _ = sender.try_send(Err(error));
                        worker.complete();
                        return;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = sender.try_send(Err(error));
                    worker.complete();
                    return;
                }
            }
        }
        match pages.finish() {
            Ok(page) => {
                let _ = send_materialized_page(&sender, page, &worker).await;
            }
            Err(error) => {
                let _ = sender.try_send(Err(error));
            }
        }
        worker.complete();
    });
    QueryResult::rows(columns, RowStream::new(receiver, activity))
}

async fn send_materialized_page(
    sender: &mpsc::Sender<Result<RowPage, Error>>,
    page: RowPage,
    activity: &QueryActivity,
) -> Result<(), Error> {
    let mut item = Ok(page);
    loop {
        activity.check()?;
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(returned)) => {
                item = returned;
                tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Cancelled),
        }
    }
}

/// Wait until driver cancellation work has settled before starting the next
/// statement. PostgreSQL cancel requests and MySQL `KILL QUERY` calls are
/// asynchronous; a late request must not cancel a newly started statement.
pub(crate) async fn wait_for_cancel_settle(
    pending: &AtomicUsize,
    request: RequestContext<'_>,
) -> Result<(), Error> {
    while pending.load(Ordering::Acquire) != 0 {
        request.check()?;
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
    Ok(())
}

pub(crate) async fn wait_for_start(
    meta: &mut oneshot::Receiver<Result<Started, Error>>,
    activity: &QueryActivity,
    request: RequestContext<'_>,
) -> Result<Started, Error> {
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + CANCEL_POLL_INTERVAL,
        CANCEL_POLL_INTERVAL,
    );
    let deadline = tokio::time::sleep_until(activity.deadline().into());
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            result = &mut *meta => {
                return result.map_err(|_| Error::Internal)?;
            }
            _ = tick.tick() => {
                activity.check()?;
                request.check()?;
            }
            () = &mut deadline => {
                return Err(Error::DeadlineExceeded);
            }
        }
    }
}

/// Abandon the active query if the caller drops `execute` before it returns a
/// stream.
pub(crate) struct QueryGuard {
    pub(crate) activity: QueryActivity,
    pub(crate) armed: bool,
}

impl Drop for QueryGuard {
    fn drop(&mut self) {
        if self.armed && !self.activity.is_completed() {
            self.activity.abandon();
        }
    }
}
