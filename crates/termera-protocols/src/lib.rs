// SPDX-License-Identifier: GPL-3.0-only

//! Protocol providers backed by the shared session and credential services.
#![forbid(unsafe_code)]

pub mod ftp;
pub mod s3;
pub mod smb;
pub mod ssh;
pub mod webdav;
