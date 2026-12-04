// SPDX-License-Identifier: GPL-3.0-only

//! Web service contract adapters over the shared application services.
#![forbid(unsafe_code)]

pub mod v1;

#[cfg(feature = "web-proof")]
pub mod proof;
