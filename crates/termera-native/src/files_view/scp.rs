// SPDX-License-Identifier: GPL-3.0-only

use std::{num::NonZeroU64, sync::Arc};

use termera_files::LocalFiles;
use termera_protocols::ssh::ScpFiles;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    Error, RequestContext,
    files::{FileName, FilePath, FileReader},
};

use super::{
    CopyJob, CopyRoute, Gui, LoginAttempt, Notice, ShellWindow, prepare_login, render_transfers,
    run,
};

pub(super) struct Transfer {
    pub(super) upload: bool,
    pub(super) local: Arc<LocalFiles>,
    remote: ScpFiles,
}

impl Transfer {
    pub(super) async fn run(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
        total: watch::Sender<Option<NonZeroU64>>,
    ) -> Result<u64, Error> {
        if self.upload {
            let mut source = cancel
                .run_until_cancelled(self.local.open_read(request, source))
                .await
                .ok_or(Error::Cancelled)??;
            total.send_replace(source.size().and_then(NonZeroU64::new));
            self.remote
                .upload_new_file(request, destination, &mut source, cancel, progress)
                .await
        } else {
            let mut source = cancel
                .run_until_cancelled(self.remote.open_read(request, source))
                .await
                .ok_or(Error::Cancelled)??;
            total.send_replace(source.size().and_then(NonZeroU64::new));
            self.local
                .receive_new_file(request, destination, &mut source, cancel, progress)
                .await
        }
    }
}

pub(super) fn enqueue(
    window: &ShellWindow,
    gui: &Gui,
    upload: bool,
    credentials: [&str; 3],
    [local, remote]: [&str; 2],
) {
    let (local_files, local, remote) = {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked() || files.remote.profile.is_none() {
            return;
        }
        let Some((_, local_files)) = &files.root else {
            return;
        };
        let (Ok(local), Ok(remote)) = (relative_file(local), relative_file(remote)) else {
            files.notice = Some("files-scp-invalid-path".into());
            render_transfers(window, &shell);
            return;
        };
        if !files.queue_has_space() {
            files.notice = Some(Notice::CopyCapacity(0));
            render_transfers(window, &shell);
            return;
        }
        (local_files.clone(), local, remote)
    };
    let Some(LoginAttempt {
        login,
        owner,
        keys,
        shutdown,
        stop,
    }) = prepare_login(window, gui, credentials)
    else {
        return;
    };
    let (source, destination) = if upload {
        (local, remote)
    } else {
        (remote, local)
    };
    run(
        window,
        gui,
        async move {
            let remote = login.open_scp(owner, keys, shutdown, stop).await?;
            Ok(CopyJob {
                route: CopyRoute::Scp(Box::new(Transfer {
                    upload,
                    local: local_files,
                    remote,
                })),
                source,
                destination,
                size: None,
                transfer: None,
            })
        },
        |_, files, copy| {
            files.remote.profile = None;
            if files.active_copy.is_none() {
                files.failed_copy = None;
                files.notice = None;
            }
            files.pending_copies.push_back(copy);
        },
    );
}

fn relative_file(path: &str) -> Result<FilePath, Error> {
    if path.len() > 4093 || path.bytes().any(|byte| matches!(byte, b'\r' | b'\n')) {
        return Err(Error::InvalidInput);
    }
    path.split('/')
        .try_fold(FilePath::default(), |parent, name| {
            Ok(parent.join(FileName::new(name)?))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scp_form_paths_keep_names_and_reject_traversal() {
        for invalid in [
            "",
            "/",
            "/file",
            "dir/",
            "dir//file",
            "dir/../file",
            "./file",
            "a\nb",
            "a\0b",
        ] {
            assert_eq!(relative_file(invalid), Err(Error::InvalidInput));
        }
        let path = relative_file("folder/name with spaces.txt").unwrap();
        assert_eq!(path.components()[0].as_os_str(), "folder");
        assert_eq!(path.components()[1].as_os_str(), "name with spaces.txt");
    }
}
