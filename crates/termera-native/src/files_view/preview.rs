// SPDX-License-Identifier: GPL-3.0-only

use std::{num::NonZeroU32, time::Instant};

use slint::SharedString;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    CapabilityFuture, Error, RequestContext,
    files::{FileEntry, FileKind, FileName, FilePath, FileReader, MAX_READ_BYTES},
};

use super::super::FilesPreviewStrings;
use super::{
    BROWSE_TIMEOUT, Browser, FileSource, Gui, Shell, ShellWindow, browse_request, error_notice,
    refresh_folder, render_transfers, run, visible_label,
};

const MAX_TEXT_BYTES: usize = MAX_READ_BYTES as usize;

pub(super) struct Preview {
    side: usize,
    source: FileSource,
    directory: FilePath,
    title: SharedString,
    ready: bool,
    stop: CancellationToken,
}

enum TextError {
    File(Error),
    TooLarge,
    NotText,
}

impl From<Error> for TextError {
    fn from(error: Error) -> Self {
        Self::File(error)
    }
}

impl TextError {
    fn message(self) -> &'static str {
        match self {
            Self::File(Error::Cancelled | Error::InvalidInput) => "files-not-found",
            Self::File(error) => error_notice(error),
            Self::TooLarge => "files-preview-too-large",
            Self::NotText => "files-preview-not-text",
        }
    }
}

fn validate_text(text: &str) -> Result<(), TextError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(TextError::TooLarge);
    }
    if text
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\t' | '\n' | '\r'))
    {
        return Err(TextError::NotText);
    }
    Ok(())
}

async fn read_text(
    reader: &mut dyn FileReader,
    request: RequestContext<'_>,
) -> Result<String, TextError> {
    if reader
        .size()
        .is_some_and(|size| size > MAX_TEXT_BYTES as u64)
    {
        return Err(TextError::TooLarge);
    }
    let mut bytes = Vec::new();
    loop {
        // Check EOF even at the byte limit because a file can grow after open.
        let remaining = MAX_TEXT_BYTES + 1 - bytes.len();
        let limit = NonZeroU32::new((remaining as u32).min(MAX_READ_BYTES)).unwrap();
        let chunk = reader
            .read_range(request, bytes.len() as u64, limit)
            .await?;
        if chunk.is_empty() {
            break;
        }
        if chunk.len() >= remaining {
            return Err(TextError::TooLarge);
        }
        bytes.extend(chunk);
    }

    let text = String::from_utf8(bytes).map_err(|_| TextError::NotText)?;
    validate_text(&text)?;
    Ok(text)
}

async fn open_text(
    source: &FileSource,
    path: &FilePath,
    request: RequestContext<'_>,
) -> Result<String, TextError> {
    match source {
        FileSource::Local(files) => {
            read_text(&mut files.open_read(request, path).await?, request).await
        }
        FileSource::Sftp(files) => {
            read_text(&mut files.open_read(request, path).await?, request).await
        }
    }
}

struct TextFile(String);

impl FileReader for TextFile {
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
            let bytes = self.0.as_bytes();
            let start = offset.min(bytes.len() as u64) as usize;
            let end = start.saturating_add(limit.get() as usize).min(bytes.len());
            Ok(bytes[start..end].to_vec())
        })
    }
}

fn selected_file(files: &Browser, side: usize) -> Option<&FileEntry> {
    let pane = &files.panes[side];
    let entry = pane.entries.get(pane.selection.single()?)?;
    (entry.kind == FileKind::File).then_some(entry)
}

pub(super) fn render_availability(window: &ShellWindow, files: &Browser) {
    window.set_files_left_can_preview(selected_file(files, 0).is_some());
    window.set_files_right_can_preview(selected_file(files, 1).is_some());
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    window.set_files_preview_strings(FilesPreviewStrings {
        preview: shell.message("files-preview-action"),
        close: shell.message("files-preview-close"),
        edit: shell.message("files-preview-edit"),
        save: shell.message("files-preview-save"),
        discard: shell.message("files-preview-discard"),
        name: shell.message("files-preview-name"),
        content: shell.message("files-preview-content"),
    });
    let preview = shell.files.preview.as_ref();
    window.set_files_preview_title(
        preview.map_or_else(SharedString::default, |preview| preview.title.clone()),
    );
    window.set_files_preview_ready(preview.is_some_and(|preview| preview.ready));
    window.set_files_preview_open(preview.is_some());
}

fn clear_draft(window: &ShellWindow) {
    window.set_files_preview_editing(false);
    window.set_files_preview_content(SharedString::default());
    window.set_files_preview_name(SharedString::default());
}

pub(super) fn open(window: &ShellWindow, gui: &Gui, side: usize) {
    let (source, path, owner, stop) = {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked()
            || files.active_copy.is_some()
            || files.sftp.profile.is_some()
            || window.get_files_edit_root()
        {
            return;
        }
        let Some(entry) = selected_file(files, side) else {
            return;
        };
        let Some(source) = files.source_at(side) else {
            return;
        };
        let directory = files.panes[side].path.clone();
        let path = directory.join(entry.name.clone());
        let stop = files.shutdown.child_token();
        files.preview = Some(Preview {
            side,
            source: source.clone(),
            directory,
            title: visible_label(&entry.name.as_os_str().to_string_lossy()),
            ready: false,
            stop: stop.clone(),
        });
        clear_draft(window);
        (source, path, shell.owner, stop)
    };

    run(
        window,
        gui,
        async move {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, Instant::now() + BROWSE_TIMEOUT, &cancelled);
            Ok(stop
                .run_until_cancelled(open_text(&source, &path, request))
                .await
                .unwrap_or(Err(Error::Cancelled.into())))
        },
        |window, files, text| {
            let Some(preview) = files.preview.as_mut() else {
                return;
            };
            match text {
                Ok(text) => {
                    window.set_files_preview_content(text.into());
                    preview.ready = true;
                }
                Err(error) => {
                    files.preview = None;
                    files.notice = Some(error.message().into());
                }
            }
        },
    );
    let shell = gui.borrow();
    render(window, &shell);
    render_transfers(window, &shell);
}

pub(super) fn close(window: &ShellWindow, gui: &Gui) {
    let mut shell = gui.borrow_mut();
    let files = &mut shell.files;
    if files.busy && files.preview.as_ref().is_some_and(|preview| preview.ready) {
        return;
    }
    let Some(preview) = files.preview.take() else {
        return;
    };
    preview.stop.cancel();
    clear_draft(window);
    files.notice = None;
    super::render(window, &shell);
}

pub(super) fn save(window: &ShellWindow, gui: &Gui, name: &str, content: &str) {
    let (source, directory, destination, affected, owner, stop) = {
        let mut shell = gui.borrow_mut();
        let owner = shell.owner;
        let files = &mut shell.files;
        if files.busy || files.active_copy.is_some() || !window.get_files_preview_editing() {
            return;
        }
        let Some(preview) = files.preview.as_ref().filter(|preview| preview.ready) else {
            return;
        };
        if !files.shows_folder(preview.side, &preview.source, &preview.directory) {
            files.notice = Some("files-not-found".into());
            render_transfers(window, &shell);
            return;
        }
        let Ok(name) = FileName::new(name) else {
            files.notice = Some("files-entry-invalid-name".into());
            render_transfers(window, &shell);
            return;
        };
        if let Err(error) = validate_text(content) {
            files.notice = Some(error.message().into());
            render_transfers(window, &shell);
            return;
        }
        let affected =
            [0, 1].map(|side| files.shows_folder(side, &preview.source, &preview.directory));
        (
            preview.source.clone(),
            preview.directory.clone(),
            preview.directory.join(name),
            affected,
            owner,
            preview.stop.clone(),
        )
    };

    let mut input = TextFile(content.to_owned());
    run(
        window,
        gui,
        async move {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, Instant::now() + BROWSE_TIMEOUT, &cancelled);
            let progress = watch::channel(0).0;
            let outcome = match &source {
                FileSource::Local(files) => {
                    files
                        .receive_new_file(request, &destination, &mut input, &stop, progress)
                        .await
                }
                FileSource::Sftp(files) => {
                    files
                        .upload_new_file(request, &destination, &mut input, &stop, progress)
                        .await
                }
            };
            let refreshed = if outcome.is_ok()
                || matches!(outcome, Err(Error::DeadlineExceeded | Error::Unavailable))
            {
                stop.run_until_cancelled(refresh_folder(
                    &source,
                    &directory,
                    affected,
                    browse_request(owner),
                ))
                .await
                .unwrap_or([None, None])
            } else {
                [None, None]
            };
            Ok((outcome, refreshed))
        },
        |window, files, (outcome, refreshed)| {
            let refresh_failed = files.apply_refreshed_panes(refreshed);
            let notice = match outcome {
                Ok(_) => {
                    files.preview = None;
                    clear_draft(window);
                    if refresh_failed {
                        "files-preview-saved-refresh"
                    } else {
                        "files-preview-saved"
                    }
                }
                Err(Error::Conflict) => "files-entry-name-taken",
                Err(Error::InvalidInput) => "files-entry-invalid-name",
                Err(error) => TextError::File(error).message(),
            };
            files.notice = Some(notice.into());
        },
    );
}
