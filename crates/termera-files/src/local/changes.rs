// SPDX-License-Identifier: GPL-3.0-only

use std::{io, path::Path};

use cap_std::fs::{Dir, DirBuilder};
use termera_domain::{Error, RequestContext, files::FilePath};

use super::{LocalFiles, file_error, relative};

impl LocalFiles {
    /// Create one directory inside the selected root.
    pub async fn create_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        self.change_entry(request, path, |root, path| {
            let mut options = DirBuilder::new();
            #[cfg(unix)]
            {
                use cap_std::fs::DirBuilderExt;
                options.mode(0o700);
            }
            options.recursive(false);
            root.create_dir_with(path, &options)
        })
        .await
    }

    /// Delete one non-directory entry.
    pub async fn remove_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        self.change_entry(request, path, |root, path| root.remove_file(path))
            .await
    }

    /// Delete one empty directory.
    pub async fn remove_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        self.change_entry(request, path, |root, path| root.remove_dir(path))
            .await
    }

    /// Atomically rename a directory entry to a vacant name.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub async fn rename_new(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
    ) -> Result<(), Error> {
        use rustix::fs::{RenameFlags, renameat_with};

        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let destination = relative(destination);
        self.change_entry(request, source, move |root, source| {
            let (from, name) = open_parent(root, source)?;
            let (to, new_name) = open_parent(root, &destination)?;
            renameat_with(&from, name, &to, new_name, RenameFlags::NOREPLACE)
                .map_err(io::Error::from)
        })
        .await
    }

    async fn change_entry(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        change: impl FnOnce(&Dir, &Path) -> io::Result<()> + Send + 'static,
    ) -> Result<(), Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let root = self.root.clone();
        let path = relative(path);
        let job = self
            .work
            .start(request, move || change(&root, &path).map_err(file_error))?;
        self.work.wait(request.deadline(), job).await
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_parent<'a>(root: &Dir, path: &'a Path) -> io::Result<(Dir, &'a std::ffi::OsStr)> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok((root.open_dir(parent)?, name))
}
