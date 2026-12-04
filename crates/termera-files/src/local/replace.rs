// SPDX-License-Identifier: GPL-3.0-only

use termera_domain::{
    Error, RequestContext,
    files::{FilePath, MAX_READ_BYTES},
};
use tokio_util::sync::CancellationToken;

use super::{LocalFiles, copy, file_error, open_parent, relative};

#[cfg_attr(unix, path = "replace_unix.rs")]
#[cfg_attr(windows, path = "replace_windows.rs")]
mod platform;

impl LocalFiles {
    /// Publish a replacement after checking a bounded snapshot of the original.
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: Vec<u8>,
        replacement: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if path.components().is_empty()
            || expected.len() > MAX_READ_BYTES as usize
            || replacement.len() > MAX_READ_BYTES as usize
        {
            return Err(Error::InvalidInput);
        }
        let root = self.root.clone();
        let path = relative(path);
        let owner = request.owner();
        let deadline = request.deadline();
        let stop = cancel.child_token();
        let _cancel_on_drop = stop.clone().drop_guard();
        let job = self.work.start(request, move || {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, deadline, &cancelled);
            Ok(platform::replace(
                &root,
                &path,
                &expected,
                &replacement,
                || request.check(),
            ))
        })?;
        match self.work.wait(deadline, job).await {
            Ok(result) => result,
            // A blocking filesystem call may still be completing the rename.
            Err(Error::DeadlineExceeded) => Err(Error::OutcomeUnknown),
            Err(error) => Err(error),
        }
    }
}
