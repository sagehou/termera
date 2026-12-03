// SPDX-License-Identifier: GPL-3.0-only

use slint::SharedString;
use termera_i18n::FluentArgs;

use crate::domain::{
    Error, RequestContext,
    files::{FileKind, FileName, FilePath},
};

use super::super::FilesEntryStrings;

use super::{
    Browser, FileSource, Gui, Shell, ShellWindow, browse_request, error_notice, read_pane,
    render_transfers, run, visible_label,
};

pub(super) struct Pending {
    side: usize,
    source: FileSource,
    directory: FilePath,
    edit: Edit,
}

enum Edit {
    Create,
    Rename(FileName),
    Delete(FileName, FileKind),
}

enum Operation {
    Create(FilePath),
    Rename(FilePath, FilePath),
    RemoveFile(FilePath),
    RemoveDirectory(FilePath),
}

impl FileSource {
    fn can_rename(&self) -> bool {
        match self {
            Self::Sftp(_) => true,
            Self::Local(_) => cfg!(any(target_os = "linux", target_os = "macos")),
        }
    }
}

impl Operation {
    async fn apply(&self, source: &FileSource, request: RequestContext<'_>) -> Result<(), Error> {
        match (source, self) {
            (FileSource::Local(files), Self::Create(path)) => {
                files.create_directory(request, path).await
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            (FileSource::Local(files), Self::Rename(from, to)) => {
                files.rename_new(request, from, to).await
            }
            #[cfg(target_os = "windows")]
            (FileSource::Local(_), Self::Rename(..)) => Err(Error::Unsupported),
            (FileSource::Local(files), Self::RemoveFile(path)) => {
                files.remove_file(request, path).await
            }
            (FileSource::Local(files), Self::RemoveDirectory(path)) => {
                files.remove_directory(request, path).await
            }
            (FileSource::Sftp(files), Self::Create(path)) => {
                files.create_directory(request, path).await
            }
            (FileSource::Sftp(files), Self::Rename(from, to)) => {
                files.rename_new(request, from, to).await
            }
            (FileSource::Sftp(files), Self::RemoveFile(path)) => {
                files.remove_file(request, path).await
            }
            (FileSource::Sftp(files), Self::RemoveDirectory(path)) => {
                files.remove_directory(request, path).await
            }
        }
    }
}

impl Pending {
    fn operation(&self, name: &str) -> Result<Operation, Error> {
        Ok(match &self.edit {
            Edit::Create => Operation::Create(self.directory.join(FileName::new(name)?)),
            Edit::Rename(original) => Operation::Rename(
                self.directory.join(original.clone()),
                self.directory.join(FileName::new(name)?),
            ),
            Edit::Delete(original, FileKind::Directory) => {
                Operation::RemoveDirectory(self.directory.join(original.clone()))
            }
            Edit::Delete(original, _) => {
                Operation::RemoveFile(self.directory.join(original.clone()))
            }
        })
    }

    fn completed(&self) -> &'static str {
        match self.edit {
            Edit::Create => "files-entry-created",
            Edit::Rename(_) => "files-entry-renamed",
            Edit::Delete(..) => "files-entry-deleted",
        }
    }

    fn label(&self, shell: &Shell) -> SharedString {
        let (key, name) = match &self.edit {
            Edit::Create => return SharedString::default(),
            Edit::Rename(name) => return visible_label(&name.as_os_str().to_string_lossy()),
            Edit::Delete(name, FileKind::Directory) => ("files-entry-delete-folder", name),
            Edit::Delete(name, _) => ("files-entry-delete-file", name),
        };
        let mut args = FluentArgs::new();
        let name = visible_label(&name.as_os_str().to_string_lossy());
        args.set("name", name.as_str());
        shell
            .text
            .message(key, Some(&args))
            .expect("embedded translations")
            .into()
    }

    fn matches(&self, files: &Browser, side: usize) -> bool {
        files.panes[side].path == self.directory
            && files
                .source_at(side)
                .is_some_and(|source| source.same_as(&self.source))
    }
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    let files = &shell.files;
    window.set_files_entry_text(FilesEntryStrings {
        create: shell.message("files-entry-create"),
        rename: shell.message("files-entry-rename"),
        delete: shell.message("files-entry-delete"),
        name: shell.message("files-entry-name"),
    });
    window.set_files_left_can_rename(files.source_at(0).is_some_and(|source| source.can_rename()));
    window.set_files_right_can_rename(files.source_at(1).is_some_and(|source| source.can_rename()));
    let pending = files.entry_change.as_ref();
    window.set_files_entry_label(
        pending.map_or_else(SharedString::default, |entry| entry.label(shell)),
    );
    window.set_files_entry_action(pending.map_or(0, |entry| match entry.edit {
        Edit::Create => 1,
        Edit::Rename(_) => 2,
        Edit::Delete(..) => 3,
    }));
}

pub(super) fn request(window: &ShellWindow, gui: &Gui, side: usize, action: i32) {
    let mut shell = gui.borrow_mut();
    let files = &mut shell.files;
    if files.browsing_blocked()
        || files.active_copy.is_some()
        || files.sftp.profile.is_some()
        || window.get_files_edit_root()
    {
        return;
    }
    let Some(source) = files.source_at(side) else {
        return;
    };
    let pane = &files.panes[side];
    let selected = pane.selection.and_then(|index| pane.entries.get(index));
    let edit = match (action, selected) {
        (1, _) => Edit::Create,
        (2, Some(entry)) if source.can_rename() => Edit::Rename(entry.name.clone()),
        (3, Some(entry)) => Edit::Delete(entry.name.clone(), entry.kind),
        _ => return,
    };
    let initial_name = match &edit {
        Edit::Rename(original) => original
            .as_os_str()
            .to_str()
            .filter(|name| !name.chars().any(char::is_control))
            .unwrap_or_default(),
        _ => "",
    };
    window.set_files_entry_name(initial_name.into());
    files.notice = None;
    files.entry_change = Some(Pending {
        side,
        source,
        directory: pane.path.clone(),
        edit,
    });
    render(window, &shell);
    render_transfers(window, &shell);
}

pub(super) fn cancel(window: &ShellWindow, gui: &Gui) {
    let mut shell = gui.borrow_mut();
    if shell.files.busy || shell.files.entry_change.take().is_none() {
        return;
    }
    window.set_files_entry_name(SharedString::default());
    shell.files.notice = None;
    render(window, &shell);
    render_transfers(window, &shell);
}

pub(super) fn confirm(window: &ShellWindow, gui: &Gui, name: &str) {
    let (pending, operation, affected, shutdown, owner) = {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.busy || files.active_copy.is_some() {
            return;
        }
        let Some(pending) = files.entry_change.as_ref() else {
            return;
        };
        if !pending.matches(files, pending.side) {
            files.entry_change = None;
            window.set_files_entry_name(SharedString::default());
            files.notice = Some(error_notice(Error::NotFound));
            render(window, &shell);
            render_transfers(window, &shell);
            return;
        }
        let operation = match pending.operation(name) {
            Ok(operation) => operation,
            Err(_) => {
                files.notice = Some("files-entry-invalid-name");
                render_transfers(window, &shell);
                return;
            }
        };
        let affected = [pending.matches(files, 0), pending.matches(files, 1)];
        (
            files.entry_change.take().unwrap(),
            operation,
            affected,
            files.shutdown.clone(),
            shell.owner,
        )
    };
    run(
        window,
        gui,
        async move {
            shutdown
                .run_until_cancelled(async move {
                    let result = operation
                        .apply(&pending.source, browse_request(owner))
                        .await;
                    let mut panes = [None, None];
                    if result.is_ok()
                        || matches!(
                            result,
                            Err(Error::NotFound | Error::DeadlineExceeded | Error::Unavailable)
                        )
                    {
                        for (needed, pane) in affected.into_iter().zip(&mut panes) {
                            if needed {
                                *pane = Some(
                                    read_pane(
                                        pending.source.provider(),
                                        browse_request(owner),
                                        pending.directory.clone(),
                                    )
                                    .await,
                                );
                            }
                        }
                    }
                    (pending, result, panes)
                })
                .await
                .ok_or(Error::Cancelled)
        },
        |window, files, (pending, result, panes)| {
            let mut refresh_failed = false;
            for (pane, updated) in files.panes.iter_mut().zip(panes) {
                match updated {
                    Some(Ok(updated)) => *pane = updated,
                    Some(Err(_)) => {
                        pane.selection = None;
                        pane.reader = None;
                        refresh_failed = true;
                    }
                    None => {}
                }
            }
            let retry_name = !matches!(pending.edit, Edit::Delete(..));
            files.notice = Some(match result {
                Ok(()) if refresh_failed => "files-entry-refresh",
                Ok(()) => pending.completed(),
                Err(Error::Conflict) if retry_name => "files-entry-name-taken",
                Err(Error::InvalidInput) if retry_name => "files-entry-invalid-name",
                Err(error) => error_notice(error),
            });
            if retry_name && matches!(result, Err(Error::Conflict | Error::InvalidInput)) {
                files.entry_change = Some(pending);
            } else {
                window.set_files_entry_name(SharedString::default());
            }
        },
    );
}

#[cfg(feature = "shell-tests")]
pub(super) async fn smoke(
    window: &ShellWindow,
    root: &std::path::Path,
    finished: &mut tokio::sync::watch::Receiver<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    use slint::Model;
    use std::fs;

    use super::applied;

    window.invoke_files_up(0);
    applied(finished).await?;
    window.invoke_files_up(1);
    applied(finished).await?;
    let find = |side, name| {
        let rows = if side == 0 {
            window.get_files_left_rows()
        } else {
            window.get_files_right_rows()
        };
        rows.iter()
            .position(|entry| entry.name == name)
            .map(|index| index as i32)
    };

    window.invoke_files_entry_confirm("scratch".into());
    assert!(!root.join("scratch").exists());
    window.invoke_files_entry_request(0, 1);
    assert_eq!(window.get_files_entry_action(), 1);
    window.invoke_files_navigate(0, find(0, "source").unwrap());
    assert!(!window.get_files_busy());
    window.invoke_files_entry_confirm("../source".into());
    assert_eq!(window.get_files_entry_action(), 1);
    assert!(window.get_files_notice_error());
    window.invoke_files_entry_confirm("scratch".into());
    applied(finished).await?;
    assert_eq!(window.get_files_entry_action(), 0);
    assert!(root.join("scratch").is_dir());
    assert!(find(0, "scratch").is_some() && find(1, "scratch").is_some());

    window.invoke_files_select(0, find(0, "scratch").unwrap());
    window.invoke_files_entry_request(0, 2);
    let name = if window.get_files_left_can_rename() {
        assert_eq!(window.get_files_entry_action(), 2);
        assert_eq!(window.get_files_entry_name(), "scratch");
        window.invoke_files_entry_confirm("source".into());
        applied(finished).await?;
        assert_eq!(window.get_files_entry_action(), 2);
        assert!(window.get_files_notice_error());
        assert!(root.join("source/sample.txt").is_file());
        window.invoke_files_entry_confirm("renamed".into());
        applied(finished).await?;
        assert!(!root.join("scratch").exists());
        assert!(find(0, "renamed").is_some() && find(1, "renamed").is_some());
        "renamed"
    } else {
        assert_eq!(window.get_files_entry_action(), 0);
        "scratch"
    };

    let folder = root.join(name);
    let contents = folder.join("keep.txt");
    fs::write(&contents, b"keep")?;
    window.invoke_files_select(1, find(1, name).unwrap());
    window.invoke_files_entry_request(1, 3);
    assert_eq!(window.get_files_entry_action(), 3);
    window.invoke_files_entry_confirm(SharedString::default());
    applied(finished).await?;
    assert!(window.get_files_notice_error());
    assert_eq!(fs::read(&contents)?, b"keep");

    window.invoke_files_navigate(1, find(1, name).unwrap());
    applied(finished).await?;
    window.invoke_files_select(1, find(1, "keep.txt").unwrap());
    window.invoke_files_entry_request(1, 3);
    window.invoke_files_entry_cancel();
    assert_eq!(window.get_files_entry_action(), 0);
    assert!(contents.is_file());
    window.invoke_files_entry_request(1, 3);
    window.invoke_files_entry_confirm(SharedString::default());
    applied(finished).await?;
    assert!(!contents.exists());

    window.invoke_files_up(1);
    applied(finished).await?;
    window.invoke_files_select(1, find(1, name).unwrap());
    window.invoke_files_entry_request(1, 3);
    window.invoke_files_entry_confirm(SharedString::default());
    applied(finished).await?;
    assert!(!folder.exists());
    assert!(find(0, name).is_none() && find(1, name).is_none());
    Ok(())
}
