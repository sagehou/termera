// SPDX-License-Identifier: GPL-3.0-only

#[cfg(not(target_os = "android"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    termera_native::run_desktop(std::env::args().any(|argument| argument == "--smoke"))
}

#[cfg(target_os = "android")]
fn main() {}
