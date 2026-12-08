// SPDX-License-Identifier: GPL-3.0-only

//! Caller-owned cancellation and deadlines for log and exec streams.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::Error;

/// How often a waiting stream re-checks its cancellation token and deadline.
pub const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Releases the transport owned by a stream. It is invoked when the stream is
/// cancelled or abandoned and must be safe to call more than once.
pub type CancelHandle = Arc<dyn Fn() + Send + Sync>;

/// Caller-owned cancellation token. A view or supervising task holds it and
/// cancels an in-flight log or exec stream without dropping the connection.
#[derive(Clone, Default)]
pub struct StreamControl {
    cancelled: Arc<AtomicBool>,
}

impl StreamControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

impl fmt::Debug for StreamControl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamControl")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Shared state between a stream producer and its consumer. Dropping the
/// consumer abandons the stream and drops the transport, so a server that keeps
/// writing cannot hold buffers without a reader.
#[derive(Clone)]
pub struct StreamActivity {
    inner: Arc<StreamActivityInner>,
}

struct StreamActivityInner {
    control: StreamControl,
    deadline: Instant,
    cancel: CancelHandle,
    abandoned: AtomicBool,
    completed: AtomicBool,
}

impl StreamActivity {
    pub fn new(control: StreamControl, deadline: Instant, cancel: CancelHandle) -> Self {
        Self {
            inner: Arc::new(StreamActivityInner {
                control,
                deadline,
                cancel,
                abandoned: AtomicBool::new(false),
                completed: AtomicBool::new(false),
            }),
        }
    }

    pub fn control(&self) -> &StreamControl {
        &self.inner.control
    }

    pub fn deadline(&self) -> Instant {
        self.inner.deadline
    }

    /// Check cancellation and the deadline at a producer or consumer boundary.
    pub fn check(&self) -> Result<(), Error> {
        if self.inner.abandoned.load(Ordering::Acquire) || self.inner.control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.inner.deadline {
            return Err(Error::DeadlineExceeded);
        }
        Ok(())
    }

    /// Stop the stream and release the transport. Idempotent.
    pub fn abandon(&self) {
        self.inner.abandoned.store(true, Ordering::Release);
        (self.inner.cancel)();
    }

    pub fn is_abandoned(&self) -> bool {
        self.inner.abandoned.load(Ordering::Acquire)
    }

    /// Mark a normally finished stream. A completed stream is not abandoned
    /// when its consumer is dropped.
    pub fn complete(&self) {
        self.inner.completed.store(true, Ordering::Release);
    }

    pub fn is_completed(&self) -> bool {
        self.inner.completed.load(Ordering::Acquire)
    }

    /// Turn cancellation, a deadline, and a closed transport into the stable
    /// code the caller already saw, so a failing stream never reports a
    /// transport error after an explicit cancel.
    pub fn error(&self, fallback: Error) -> Error {
        if self.inner.abandoned.load(Ordering::Acquire) || self.inner.control.is_cancelled() {
            return Error::Cancelled;
        }
        if Instant::now() >= self.inner.deadline {
            return Error::DeadlineExceeded;
        }
        fallback
    }
}

impl fmt::Debug for StreamActivity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamActivity")
            .field("control", &self.inner.control)
            .field("abandoned", &self.is_abandoned())
            .field("completed", &self.is_completed())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Probe {
        calls: Arc<AtomicUsize>,
    }

    impl Probe {
        fn new() -> (Self, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    calls: calls.clone(),
                },
                calls,
            )
        }

        fn handle(&self) -> CancelHandle {
            let calls = self.calls.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::AcqRel);
            })
        }
    }

    #[test]
    fn cancellation_is_shared_and_stops_the_stream() {
        let (probe, calls) = Probe::new();
        let control = StreamControl::new();
        let activity = StreamActivity::new(
            control.clone(),
            Instant::now() + Duration::from_secs(30),
            probe.handle(),
        );
        assert!(activity.check().is_ok());
        control.cancel();
        assert_eq!(activity.check(), Err(Error::Cancelled));
        activity.abandon();
        activity.abandon();
        assert_eq!(calls.load(Ordering::Acquire), 2);
        assert!(format!("{activity:?}").contains("abandoned: true"));
        assert!(format!("{control:?}").contains("cancelled: true"));
    }

    #[test]
    fn deadlines_and_completion_are_explicit() {
        let (probe, _) = Probe::new();
        let activity = StreamActivity::new(
            StreamControl::new(),
            Instant::now() - Duration::from_secs(1),
            probe.handle(),
        );
        assert_eq!(activity.check(), Err(Error::DeadlineExceeded));
        assert_eq!(
            activity.error(Error::Unavailable),
            Error::DeadlineExceeded
        );

        let (probe, calls) = Probe::new();
        let activity = StreamActivity::new(
            StreamControl::new(),
            Instant::now() + Duration::from_secs(30),
            probe.handle(),
        );
        activity.complete();
        assert!(activity.is_completed());
        assert_eq!(activity.error(Error::Unavailable), Error::Unavailable);
        assert_eq!(calls.load(Ordering::Acquire), 0);
    }
}
