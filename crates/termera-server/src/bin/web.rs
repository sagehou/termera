// SPDX-License-Identifier: GPL-3.0-only

use std::{env, io, path::Path};

use termera_server::{service, shutdown_signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => service::serve(shutdown_signal()?).await,
        [command, path] if command == "provision-ssh" => {
            service::provision_ssh(Path::new(path)).await
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: termera-web [provision-ssh <profile.json>]",
        )
        .into()),
    }
}
