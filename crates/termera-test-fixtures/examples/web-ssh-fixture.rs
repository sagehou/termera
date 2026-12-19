// SPDX-License-Identifier: GPL-3.0-only

// This fixture uses the same loopback SSH server as the provider tests.
#[allow(dead_code)]
#[path = "../tests/ssh/server.rs"]
mod server;

use termera_protocols::ssh::format_fingerprint;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    #[cfg(target_os = "linux")]
    let server = if let (Some(program), Some(root)) = (
        std::env::var_os("TERMERA_FIXTURE_PROGRAM"),
        std::env::var_os("TERMERA_FIXTURE_ROOT"),
    ) {
        server::Server::start_with_openssh(program.into(), root.into()).await
    } else {
        server::Server::start(None, None).await
    };
    #[cfg(not(target_os = "linux"))]
    let server = server::Server::start(None, None).await;
    println!("{} {}", server.address, format_fingerprint(server.pin));
    if std::env::var_os("TERMERA_FIXTURE_CUT").is_some() {
        let cut = tokio::task::spawn_blocking(|| {
            let mut command = String::new();
            std::io::stdin().read_line(&mut command).is_ok() && command.trim() == "cut"
        })
        .await
        .unwrap();
        if cut {
            server.cut_network().await;
        }
    }
    std::future::pending::<()>().await;
}
