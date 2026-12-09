// SPDX-License-Identifier: GPL-3.0-only

fn main() {
    #[cfg(feature = "shell")]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|target| target == "android") {
            println!("cargo:rustc-link-arg-cdylib=-Wl,--no-undefined");
        }
        let config = slint_build::CompilerConfiguration::new()
            .with_style("fluent".into())
            .with_debug_info(cfg!(feature = "shell-tests"));
        slint_build::compile_with_config("ui/shell.slint", config)
            .expect("compile the Termera native shell");
    }
}
