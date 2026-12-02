// SPDX-License-Identifier: GPL-3.0-only

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let smoke = match args.next().as_deref() {
        None => false,
        Some("--smoke") if args.next().is_none() => true,
        _ => return Err("usage: termera-slint-proof [--smoke]".into()),
    };
    termera_slint_native::run(smoke)
}
