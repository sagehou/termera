// SPDX-License-Identifier: GPL-3.0-only

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let flag = args.next();
    let smoke = match flag.as_deref() {
        None => false,
        Some("--smoke") if args.next().is_none() => true,
        #[cfg(feature = "remote-desktop")]
        Some(flag @ ("--remote-desktop" | "--remote-desktop-smoke" | "--vnc" | "--vnc-smoke")) => {
            return termera_slint_native::remote_desktop::run(flag, args);
        }
        _ => {
            let usage = if cfg!(feature = "remote-desktop") {
                "usage: termera-slint-proof [--smoke | --remote-desktop | --remote-desktop-smoke | --vnc PORT | --vnc-smoke PORT]"
            } else {
                "usage: termera-slint-proof [--smoke]"
            };
            return Err(usage.into());
        }
    };
    termera_slint_native::run(smoke)
}
