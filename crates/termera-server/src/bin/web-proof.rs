// SPDX-License-Identifier: GPL-3.0-only

use termera_server::{
    proof::{Config, run},
    shutdown_signal,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    run(Config::from_env()?, shutdown_signal()?).await
}
