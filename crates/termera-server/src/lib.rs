// SPDX-License-Identifier: GPL-3.0-only

//! Web service contract adapters over the shared application services.
#![forbid(unsafe_code)]

pub mod assistant;
pub mod v1;

#[cfg(feature = "web-proof")]
pub use web::fixture as proof;
#[cfg(feature = "web-service")]
pub mod service;
#[cfg(any(feature = "web-proof", feature = "web-service"))]
mod web;

#[cfg(feature = "web-transport")]
pub fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()> + Send> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    })
}
