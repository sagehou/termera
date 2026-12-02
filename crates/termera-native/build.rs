// SPDX-License-Identifier: GPL-3.0-only

fn main() {
    #[cfg(feature = "shell")]
    {
        let config = slint_build::CompilerConfiguration::new()
            .with_debug_info(cfg!(feature = "shell-tests"));
        slint_build::compile_with_config("ui/shell.slint", config)
            .expect("compile the Termera native shell");
    }
}
