// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Mutex, MutexGuard};

/// Lock a mutex and recover the value if a previous holder panicked.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
