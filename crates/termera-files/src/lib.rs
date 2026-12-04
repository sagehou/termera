// SPDX-License-Identifier: GPL-3.0-only

//! File providers outside the UI-independent domain.
#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod local;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use local::{LocalFiles, LocalTransfer};
