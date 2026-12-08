// SPDX-License-Identifier: GPL-3.0-only

//! Owned call scope used by provider, tool and MCP work.
//!
//! [`CallScope`] carries the owner, an absolute deadline and a cancellation flag
//! that outlives a borrowed [`RequestContext`](termera_domain::RequestContext).
//! Adapters map the scope onto their own request contract.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::{Error, Owner};

/// A shared cancellation flag.
#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    flag: Arc<AtomicBool>,
}

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
}

/// Owner, deadline and cancellation for one operation.
#[derive(Clone, Debug)]
pub struct CallScope {
    owner: Owner,
    deadline: Instant,
    cancellation: Cancellation,
}

impl CallScope {
    pub fn new(owner: Owner, deadline: Instant, cancellation: Cancellation) -> Self {
        Self {
            owner,
            deadline,
            cancellation,
        }
    }

    pub fn with_timeout(owner: Owner, timeout: Duration) -> Self {
        Self::new(owner, Instant::now() + timeout, Cancellation::new())
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn cancellation(&self) -> &Cancellation {
        &self.cancellation
    }

    /// Remaining time before the deadline, never negative.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::DeadlineExceeded);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use termera_domain::{TenantId, UserId};

    use super::*;

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        }
    }

    #[test]
    fn cancellation_and_deadlines_are_reported() {
        let scope = CallScope::with_timeout(owner(), Duration::from_secs(30));
        assert!(scope.check().is_ok());
        scope.cancellation().cancel();
        assert_eq!(scope.check(), Err(Error::Cancelled));

        let expired = CallScope::new(
            owner(),
            Instant::now() - Duration::from_secs(1),
            Cancellation::new(),
        );
        assert_eq!(expired.check(), Err(Error::DeadlineExceeded));
        assert_eq!(expired.remaining(), Duration::ZERO);
    }
}
