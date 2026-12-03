// SPDX-License-Identifier: GPL-3.0-only

// This fixture uses the same loopback SSH server as the provider tests.
#[allow(dead_code)]
#[path = "../tests/ssh/server.rs"]
mod server;

use termera_protocols::ssh::format_fingerprint;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let server = server::Server::start(None, None).await;
    println!("{} {}", server.address, format_fingerprint(server.pin));
    std::future::pending::<()>().await;
}
