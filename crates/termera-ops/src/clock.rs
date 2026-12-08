// SPDX-License-Identifier: GPL-3.0-only

use std::time::{Instant, SystemTime};

pub(crate) trait Clock: Send + Sync {
    fn instant(&self) -> Instant;
    fn system_time(&self) -> SystemTime;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn instant(&self) -> Instant {
        Instant::now()
    }

    fn system_time(&self) -> SystemTime {
        SystemTime::now()
    }
}

#[cfg(test)]
pub(crate) struct ManualClock {
    origin: Instant,
    system_origin: SystemTime,
    offset: std::sync::Mutex<std::time::Duration>,
}

#[cfg(test)]
impl ManualClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
            system_origin: SystemTime::now(),
            offset: std::sync::Mutex::new(std::time::Duration::ZERO),
        }
    }

    pub(crate) fn advance(&self, duration: std::time::Duration) {
        *crate::sync::lock(&self.offset) += duration;
    }
}

#[cfg(test)]
impl Clock for ManualClock {
    fn instant(&self) -> Instant {
        self.origin + *crate::sync::lock(&self.offset)
    }

    fn system_time(&self) -> SystemTime {
        self.system_origin + *crate::sync::lock(&self.offset)
    }
}
