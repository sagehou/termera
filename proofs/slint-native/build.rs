// SPDX-License-Identifier: GPL-3.0-only

fn main() -> Result<(), slint_build::CompileError> {
    slint_build::compile_with_config(
        "ui/proof.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
}
