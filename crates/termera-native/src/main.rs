// SPDX-License-Identifier: GPL-3.0-only

#[cfg(not(target_os = "android"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "terminal")]
    if std::env::args().any(|argument| argument == "--terminal-smoke") {
        return termera_native::run_terminal_smoke();
    }
    termera_native::run_desktop(std::env::args().any(|argument| argument == "--smoke"))
}

#[cfg(target_os = "android")]
fn main() {}
