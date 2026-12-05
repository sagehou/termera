// SPDX-License-Identifier: GPL-3.0-only

//! Terminal state and viewport data shared by application clients.

#[cfg(feature = "ghostty")]
pub mod ghostty;
#[cfg(feature = "ghostty")]
mod viewport;

#[cfg(feature = "ghostty")]
pub use viewport::{BackgroundRun, Glyph, Screen, Viewport, ViewportRow};

#[cfg(feature = "runtime")]
mod runtime;
#[cfg(feature = "runtime")]
pub mod zmodem;

#[cfg(feature = "runtime")]
pub use runtime::{TerminalInput, TerminalRuntime};
