// SPDX-License-Identifier: GPL-3.0-only

#[cfg(feature = "ghostty")]
use std::{env, path::PathBuf};

#[cfg(not(feature = "ghostty"))]
fn main() {}

#[cfg(feature = "ghostty")]
fn main() {
    println!("cargo:rerun-if-changed=src/ghostty/bridge.c");
    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_DIR");
    let prefix = PathBuf::from(
        env::var_os("GHOSTTY_VT_DIR")
            .expect("set GHOSTTY_VT_DIR to the pinned libghostty-vt prefix"),
    );
    let header = prefix.join("include/ghostty/vt.h");
    assert!(header.is_file(), "missing {}", header.display());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let shared = matches!(target_os.as_str(), "windows" | "android");
    let mut bridge = cc::Build::new();
    bridge
        .file("src/ghostty/bridge.c")
        .include(prefix.join("include"))
        .std("c11");
    if !shared {
        bridge.define("GHOSTTY_STATIC", None);
    }
    bridge.compile("termera_vt_bridge");

    let name = match target_os.as_str() {
        "windows" => "ghostty-vt.lib",
        "android" => "libghostty-vt.so",
        _ => "libghostty-vt.a",
    };
    let lib = prefix.join("lib").join(name);
    assert!(lib.is_file(), "missing {}", lib.display());
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", lib.display());
    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    let kind = if shared { "dylib" } else { "static" };
    println!("cargo:rustc-link-lib={kind}=ghostty-vt");
    if target_os == "linux" {
        println!("cargo:rustc-link-lib=m");
    }
}
