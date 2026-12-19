// SPDX-License-Identifier: GPL-3.0-only

//! A mobile mount retains an authenticated route, never a reusable password.
use std::{
    future::Future,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use slint::ComponentHandle;
use termera_protocols::ssh::SftpFiles;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    Browser, FileRow, Gui, MAX_DISPLAYED_DOCUMENTS, MAX_FOLDER_DEPTH, Platform, PreviewError,
    ReadScope, Shell, ShellWindow, model::MAX_PREVIEW, preview_text, rows,
};
use crate::domain::{
    CapabilityFuture, Error, Owner, RequestContext,
    files::{
        DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider, FileReader,
        MAX_READ_BYTES,
    },
};

const MAX_TRANSFER: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(45);

pub(super) struct Mount {
    label: String,
    files: Arc<SftpFiles>,
    path: FilePath,
    entries: Vec<FileEntry>,
    next: Option<Box<dyn DirectoryReader>>,
    selected: Option<usize>,
}

impl Mount {
    fn current(&self) -> Option<&FileEntry> {
        self.entries
            .get(self.selected?)
            .filter(|entry| entry.kind == FileKind::File)
    }

    async fn list(
        label: String,
        files: Arc<SftpFiles>,
        path: FilePath,
        job: &Job,
    ) -> Result<Self, Error> {
        let cancelled = || job.stop.is_cancelled();
        let request = RequestContext::new(job.owner, job.deadline, &cancelled);
        let mut reader = files.open_directory(request, &path).await?;
        let page = reader.next_page(request).await?;
        Ok(Self {
            label,
            files,
            path,
            entries: page.entries,
            next: page.has_more.then_some(reader),
            selected: None,
        })
    }
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    use super::super::FilesRemoteStrings;
    let browser = &shell.files;
    window.set_files_remote_text(FilesRemoteStrings {
        disconnect: shell.message("files-remote-disconnect"),
        upload: shell.message("files-remote-upload"),
        download: shell.message("files-remote-download"),
        ..Default::default()
    });
    if let Some(mount) = &browser.remote {
        window.set_files_remote_peer(mount.label.as_str().into());
        let mut label = String::from(".");
        for name in mount.path.components() {
            label.push('/');
            label.push_str(&name.as_os_str().to_string_lossy());
        }
        window.set_files_right_path(label.into());
        window.set_files_right_up(!mount.path.components().is_empty());
        window.set_files_right_more(mount.next.is_some());
        window.set_files_right_rows(rows(mount.entries.iter().map(|entry| {
            let detail = match entry.kind {
                FileKind::Symlink => shell.message("files-link"),
                FileKind::Other => shell.message("files-other"),
                _ => entry.size.map_or_else(Default::default, |bytes| {
                    let mut args = termera_i18n::FluentArgs::new();
                    args.set("bytes", bytes.to_string());
                    shell
                        .text
                        .message("files-size", Some(&args))
                        .expect("catalog")
                        .into()
                }),
            };
            FileRow {
                name: entry.name.as_os_str().to_string_lossy().into_owned().into(),
                directory: entry.kind == FileKind::Directory,
                detail,
            }
        })));
    } else {
        window.set_files_remote_peer(Default::default());
        window.set_files_right_rows(Default::default());
        window.set_files_right_path(Default::default());
        window.set_files_right_more(false);
        window.set_files_right_up(false);
    }
    selection(window, browser);
}

pub(super) fn selection(window: &ShellWindow, browser: &Browser) {
    let mount = browser.remote.as_ref();
    let regular = mount.and_then(Mount::current).is_some();
    window.set_files_right_selected(
        mount
            .and_then(|m| m.selected)
            .map_or(-1, |index| index as i32),
    );
    window.set_files_right_can_preview(regular);
    window.set_files_right_copy_available(regular && browser.folder.is_some());
    window.set_files_left_copy_available(
        mount.is_some()
            && browser
                .selected
                .and_then(|index| browser.document(index))
                .is_some_and(|doc| !doc.directory),
    );
}

pub(super) fn select(window: &ShellWindow, gui: &Gui, row: i32) {
    let mut shell = gui.borrow_mut();
    if !shell.files.busy
        && !window.get_files_preview_open()
        && let Some(mount) = &mut shell.files.remote
    {
        mount.selected = usize::try_from(row)
            .ok()
            .filter(|&i| i < mount.entries.len());
        selection(window, &shell.files);
    }
}

struct Job {
    owner: Owner,
    stop: CancellationToken,
    platform: Arc<Platform>,
    deadline: Instant,
    progress: watch::Sender<u64>,
}

fn run<T, Work>(
    window: &ShellWindow,
    gui: &Gui,
    scope: ReadScope,
    label: &str,
    size: Option<u64>,
    work: impl FnOnce(Job) -> Work,
    done: impl FnOnce(&ShellWindow, &mut Browser, T) + 'static,
) where
    T: Send + 'static,
    Work: Future<Output = Result<T, Error>> + Send + 'static,
{
    let (stop, owner) = {
        let mut shell = gui.borrow_mut();
        if shell.files.busy || window.get_files_preview_open() {
            return;
        }
        let stop = CancellationToken::new();
        shell.files.operation = Some(stop.clone());
        window.set_files_copy_label(shell.message(label));
        (stop, shell.owner)
    };
    window.set_files_copying(true);
    window.set_files_progress(-1.);
    let (progress, mut updates) = watch::channel(0);
    if let Some(total) = size.filter(|size| *size > 0) {
        let weak = window.as_weak();
        let active = stop.clone();
        let _ = slint::spawn_local(async move {
            while updates.changed().await.is_ok() {
                let Some(window) = weak.upgrade() else { return };
                if active.is_cancelled() || !window.get_files_copying() {
                    break;
                }
                window.set_files_progress(
                    (*updates.borrow_and_update() as f32 / total as f32).min(1.),
                );
            }
        });
    }
    super::run(
        window,
        gui,
        scope,
        |platform| {
            let deadline = Instant::now() + TIMEOUT;
            let future = work(Job {
                owner,
                stop: stop.clone(),
                platform,
                deadline,
                progress,
            });
            async move {
                match tokio::time::timeout_at(deadline.into(), future).await {
                    Ok(result) => result,
                    Err(_) => {
                        stop.cancel();
                        Err(Error::DeadlineExceeded)
                    }
                }
            }
        },
        done,
    );
}

#[cfg(feature = "terminal")]
pub(in crate::shell) fn open(
    window: &ShellWindow,
    gui: &Gui,
    login: termera_protocols::ssh::PasswordTerminal,
    label: String,
) {
    run(
        window,
        gui,
        ReadScope::Connect,
        "files-remote-connecting",
        None,
        |job| async move {
            let files = Arc::new(Box::pin(login.open_files(&job.stop)).await?);
            Mount::list(label, files, FilePath::default(), &job).await
        },
        |window, browser, mount| {
            browser.remote = Some(mount);
            window.set_files_active_side(1);
        },
    );
}

pub(super) enum Action {
    Enter(i32),
    Up,
    Refresh,
    More,
}

pub(super) fn browse(window: &ShellWindow, gui: &Gui, action: Action) {
    let (path, files, label, next) = {
        let mut shell = gui.borrow_mut();
        if shell.files.busy || window.get_files_preview_open() {
            return;
        }
        let Some(mount) = &mut shell.files.remote else {
            return;
        };
        let mut path = mount.path.clone();
        let mut next = None;
        match action {
            Action::Enter(row) => {
                let Some(entry) = mount.entries.get(row as usize) else {
                    return;
                };
                if entry.kind != FileKind::Directory || path.components().len() >= MAX_FOLDER_DEPTH
                {
                    return;
                }
                path = path.join(entry.name.clone());
            }
            Action::Up => {
                let Some((_, parent)) = path.components().split_last() else {
                    return;
                };
                path = parent
                    .iter()
                    .cloned()
                    .fold(FilePath::default(), |p, n| p.join(n));
            }
            Action::Refresh => {}
            Action::More => {
                let Some(reader) = mount.next.take() else {
                    return;
                };
                next = Some(reader);
            }
        }
        (path, mount.files.clone(), mount.label.clone(), next)
    };
    if let Some(mut reader) = next {
        run(
            window,
            gui,
            ReadScope::Remote,
            "files-loading",
            None,
            |job| async move {
                let cancelled = || job.stop.is_cancelled();
                let request = RequestContext::new(job.owner, job.deadline, &cancelled);
                let page = reader.next_page(request).await?;
                Ok((page.entries, page.has_more.then_some(reader)))
            },
            |_, browser, (items, next)| {
                if let Some(mount) = &mut browser.remote {
                    mount.entries.extend(items);
                    let drop_count = mount.entries.len().saturating_sub(MAX_DISPLAYED_DOCUMENTS);
                    mount.entries.drain(..drop_count);
                    mount.next = next;
                    mount.selected = mount.selected.and_then(|i| i.checked_sub(drop_count));
                }
            },
        );
    } else {
        run(
            window,
            gui,
            ReadScope::Remote,
            "files-loading",
            None,
            |job| async move { Mount::list(label, files, path, &job).await },
            |_, browser, mount| browser.remote = Some(mount),
        );
    }
}

async fn read(
    job: &Job,
    files: &SftpFiles,
    path: &FilePath,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    let cancelled = || job.stop.is_cancelled();
    let request = RequestContext::new(job.owner, job.deadline, &cancelled);
    let mut file = files.open_read(request, path).await?;
    if file.size().is_some_and(|bytes| bytes > limit as u64) {
        return Err(Error::ResourceExhausted);
    }
    let mut content = Vec::new();
    loop {
        let count = (limit + 1 - content.len()).min(MAX_READ_BYTES as usize);
        let bytes = file
            .read_range(
                request,
                content.len() as u64,
                NonZeroU32::new(count as u32).ok_or(Error::Internal)?,
            )
            .await?;
        if bytes.is_empty() {
            break;
        }
        if bytes.len() > count || content.len() + bytes.len() > limit {
            return Err(Error::ResourceExhausted);
        }
        content.extend(bytes);
        job.progress.send_replace(content.len() as u64);
    }
    if file.size().is_some_and(|size| size != content.len() as u64) {
        return Err(Error::SourceChanged);
    }
    Ok(content)
}

pub(super) fn preview(window: &ShellWindow, gui: &Gui) {
    let (files, path, name) = {
        let shell = gui.borrow();
        let Some(mount) = &shell.files.remote else {
            return;
        };
        let Some(entry) = mount.current() else { return };
        (
            mount.files.clone(),
            mount.path.join(entry.name.clone()),
            entry.name.as_os_str().to_string_lossy().into_owned(),
        )
    };
    run(
        window,
        gui,
        ReadScope::Remote,
        "files-loading",
        None,
        |job| async move {
            match read(&job, &files, &path, MAX_PREVIEW).await {
                Ok(bytes) => Ok(preview_text(bytes)),
                Err(Error::ResourceExhausted) => Ok(Err(PreviewError::TooLarge)),
                Err(error) => Err(error),
            }
        },
        move |window, browser, text| match text {
            Ok(text) => {
                window.set_files_preview_title(name.into());
                window.set_files_preview_content(text.into());
                window.set_files_preview_ready(true);
                window.set_files_preview_open(true);
            }
            Err(PreviewError::TooLarge) => browser.notice = Some("files-preview-too-large"),
            Err(PreviewError::NotText) => browser.notice = Some("files-preview-not-text"),
        },
    );
}

struct Upload(Vec<u8>);

impl FileReader for Upload {
    fn size(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            let start = offset.min(self.0.len() as u64) as usize;
            let end = (start + limit.get() as usize).min(self.0.len());
            Ok(self.0[start..end].to_vec())
        })
    }
}

enum TransferResult {
    Uploaded(Mount),
    Downloaded(super::Location, super::Page),
    GrantLost,
    SavedWithoutRefresh { grant_lost: bool },
}

impl Job {
    // Directory refresh is optional after an acknowledged write. A late
    // cancellation or slow provider must not turn success into a failed copy.
    async fn refresh<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        let until = self.deadline - Duration::from_secs(1);
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep_until(until.into()) => Err(Error::DeadlineExceeded),
            result = work => result,
        }
    }
}

pub(super) fn copy(window: &ShellWindow, gui: &Gui, side: i32) {
    let (location, files, peer, remote_path, name, size, source) = {
        let shell = gui.borrow();
        let browser = &shell.files;
        let (Some(folder), Some(mount)) = (&browser.folder, &browser.remote) else {
            return;
        };
        let (name, size, source) = if side == 0 {
            let Some(doc) = browser
                .selected
                .and_then(|index| browser.document(index))
                .filter(|d| !d.directory)
            else {
                return;
            };
            (doc.name.clone(), doc.size, Some(doc.id.clone()))
        } else if side == 1 {
            let Some(entry) = mount.current() else { return };
            let Some(name) = entry.name.as_os_str().to_str() else {
                window.set_files_notice(shell.message("files-entry-invalid-name"));
                window.set_files_notice_error(true);
                return;
            };
            (name.to_owned(), entry.size, None)
        } else {
            return;
        };
        if size.is_some_and(|size| size > MAX_TRANSFER as u64) {
            window.set_files_notice(shell.message("web-limit"));
            window.set_files_notice_error(true);
            return;
        }
        (
            folder.location.clone(),
            mount.files.clone(),
            mount.label.clone(),
            mount.path.clone(),
            name,
            size,
            source,
        )
    };
    let label = if side == 0 {
        "files-remote-upload"
    } else {
        "files-remote-download"
    };
    run(
        window,
        gui,
        ReadScope::Transfer,
        label,
        size,
        |job| async move {
            if name.contains('\\') || name.chars().any(char::is_control) {
                return Err(Error::InvalidInput);
            }
            let path = remote_path.join(FileName::new(name.clone())?);
            if let Some(id) = source {
                let data = match job
                    .platform
                    .read_document(location.tree, id, MAX_TRANSFER, &job.stop)
                    .await
                {
                    Err(Error::PermissionDenied) => return Ok(TransferResult::GrantLost),
                    result => result?,
                };
                if data.len() > MAX_TRANSFER {
                    return Err(Error::ResourceExhausted);
                }
                if size.is_some_and(|size| size != data.len() as u64) {
                    return Err(Error::SourceChanged);
                }
                let cancelled = || job.stop.is_cancelled();
                let request = RequestContext::new(job.owner, job.deadline, &cancelled);
                files
                    .upload_new_file(
                        request,
                        &path,
                        &mut Upload(data),
                        &job.stop,
                        job.progress.clone(),
                    )
                    .await?;
                Ok(
                    match job
                        .refresh(Mount::list(peer, files, remote_path, &job))
                        .await
                    {
                        Ok(mount) => TransferResult::Uploaded(mount),
                        Err(_) => TransferResult::SavedWithoutRefresh { grant_lost: false },
                    },
                )
            } else {
                let data = read(&job, &files, &path, MAX_TRANSFER).await?;
                let parent = location.trail.last().map(|doc| doc.id.clone());
                match job
                    .platform
                    .save_download(location.tree.clone(), parent.clone(), name, data, &job.stop)
                    .await
                {
                    Err(Error::PermissionDenied) => return Ok(TransferResult::GrantLost),
                    result => result?,
                }
                Ok(
                    match job
                        .refresh(job.platform.page(location.tree.clone(), parent, 0))
                        .await
                    {
                        Ok(page) => TransferResult::Downloaded(location, page),
                        Err(error) => TransferResult::SavedWithoutRefresh {
                            grant_lost: error == Error::PermissionDenied,
                        },
                    },
                )
            }
        },
        |window, browser, result| {
            browser.notice = Some("files-copy-complete");
            match result {
                TransferResult::Uploaded(mount) => browser.remote = Some(mount),
                TransferResult::Downloaded(location, page) => {
                    super::apply_page(browser, location, page, super::Browse::Refresh)
                }
                TransferResult::GrantLost => {
                    browser.forget_tree(window);
                    browser.notice = Some("shell-permission-denied");
                }
                TransferResult::SavedWithoutRefresh { grant_lost } => {
                    if grant_lost {
                        browser.forget_tree(window);
                    }
                    browser.notice = Some("files-preview-saved-refresh");
                }
            }
        },
    );
}
