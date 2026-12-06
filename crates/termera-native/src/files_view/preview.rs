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
    name: FileName,
    title: SharedString,
    original: Option<SharedString>,
    can_save_original: bool,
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
    size: Option<u64>,
    request: RequestContext<'_>,
) -> Result<(String, bool), TextError> {
    let (text, can_save_original) = match source {
        FileSource::Local(files) => {
            let mut file = files.open_read(request, path).await?;
            (read_text(&mut file, request).await?, true)
        }
        // SFTP reports whether the server has an atomic replace extension;
        // WebDAV replaces only when the server reports a strong snapshot tag.
        FileSource::Remote(remote) => match remote.sftp() {
            Some(files) => {
                let mut file = files.open_read(request, path).await?;
                let can_save_original = file.supports_atomic_replace();
                (read_text(&mut file, request).await?, can_save_original)
            }
            None => {
                let mut file = remote.open_read(request, path, size).await?;
                let can_save_original = remote.supports_replace();
                (read_text(file.as_mut(), request).await?, can_save_original)
            }
        },
    };
    Ok((text, can_save_original))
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
        edit_original: shell.message("files-preview-edit-original"),
        save: shell.message("files-preview-save"),
        save_original: shell.message("files-preview-save-original"),
        discard: shell.message("files-preview-discard"),
        name: shell.message("files-preview-name"),
        content: shell.message("files-preview-content"),
    });
    let preview = shell.files.preview.as_ref();
    window.set_files_preview_title(
        preview.map_or_else(SharedString::default, |preview| preview.title.clone()),
    );
    let ready = preview.filter(|preview| preview.original.is_some());
    window.set_files_preview_ready(ready.is_some());
    window.set_files_preview_can_save_original(
        ready.is_some_and(|preview| preview.can_save_original),
    );
    window.set_files_preview_open(preview.is_some());
}

fn clear_draft(window: &ShellWindow) {
    window.set_files_preview_editing(false);
    window.set_files_preview_content(SharedString::default());
    window.set_files_preview_name(SharedString::default());
}

pub(super) fn open(window: &ShellWindow, gui: &Gui, side: usize) {
    let (source, path, size, owner, stop) = {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked()
            || files.active_copy.is_some()
            || files.remote.profile.is_some()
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
        let size = entry.size;
        let directory = files.panes[side].path.clone();
        let path = directory.join(entry.name.clone());
        let stop = files.shutdown.child_token();
        files.preview = Some(Preview {
            side,
            source: source.clone(),
            directory,
            name: entry.name.clone(),
            title: visible_label(&entry.name.as_os_str().to_string_lossy()),
            original: None,
            can_save_original: false,
            stop: stop.clone(),
        });
        clear_draft(window);
        (source, path, size, shell.owner, stop)
    };

    run(
        window,
        gui,
        async move {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, Instant::now() + BROWSE_TIMEOUT, &cancelled);
            Ok(stop
                .run_until_cancelled(open_text(&source, &path, size, request))
                .await
                .unwrap_or(Err(Error::Cancelled.into())))
        },
        |window, files, text| {
            let Some(preview) = files.preview.as_mut() else {
                return;
            };
            match text {
                Ok((text, can_save_original)) => {
                    let text = SharedString::from(text);
                    window.set_files_preview_content(text.clone());
                    preview.original = Some(text);
                    preview.can_save_original = can_save_original;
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
    if files.busy
        && files
            .preview
            .as_ref()
            .is_some_and(|preview| preview.original.is_some())
    {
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

pub(super) fn save(window: &ShellWindow, gui: &Gui, name: Option<&str>, content: &str) {
    let (source, directory, destination, expected, affected, owner, stop) = {
        let mut shell = gui.borrow_mut();
        let owner = shell.owner;
        let files = &mut shell.files;
        if files.busy || files.active_copy.is_some() || !window.get_files_preview_editing() {
            return;
        }
        let Some(preview) = files.preview.as_ref() else {
            return;
        };
        let Some(original) = preview.original.as_ref() else {
            return;
        };
        if !files.shows_folder(preview.side, &preview.source, &preview.directory) {
            files.notice = Some("files-not-found".into());
            render_transfers(window, &shell);
            return;
        }
        let (name, expected) = match name {
            Some(name) => match FileName::new(name) {
                Ok(name) => (name, None),
                Err(_) => {
                    files.notice = Some("files-entry-invalid-name".into());
                    render_transfers(window, &shell);
                    return;
                }
            },
            None if preview.can_save_original => {
                (preview.name.clone(), Some(original.as_bytes().to_vec()))
            }
            None => return,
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
            expected,
            affected,
            owner,
            preview.stop.clone(),
        )
    };

    let saving_original = expected.is_some();
    let mut input = TextFile(content.to_owned());
    run(
        window,
        gui,
        async move {
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(owner, Instant::now() + BROWSE_TIMEOUT, &cancelled);
            let outcome = match (&source, expected) {
                (FileSource::Local(files), Some(expected)) => {
                    files
                        .replace_small_file(
                            request,
                            &destination,
                            expected,
                            input.0.into_bytes(),
                            &stop,
                        )
                        .await
                }
                (FileSource::Local(files), None) => files
                    .receive_new_file(
                        request,
                        &destination,
                        &mut input,
                        &stop,
                        watch::channel(0).0,
                    )
                    .await
                    .map(|_| ()),
                (FileSource::Remote(remote), Some(expected)) => {
                    remote
                        .replace_small_file(
                            request,
                            &destination,
                            &expected,
                            input.0.as_bytes(),
                            &stop,
                        )
                        .await
                }
                (FileSource::Remote(remote), None) => remote
                    .upload_new_file(
                        request,
                        &destination,
                        &mut input,
                        &stop,
                        watch::channel(0).0,
                    )
                    .await
                    .map(|_| ()),
            };
            let refreshed = if outcome.is_ok()
                || matches!(
                    outcome,
                    Err(Error::DeadlineExceeded | Error::Unavailable | Error::OutcomeUnknown)
                ) {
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
        move |window, files, (outcome, refreshed)| {
            let refresh_failed = files.apply_refreshed_panes(refreshed);
            if saving_original
                && matches!(outcome, Err(Error::Unsupported | Error::OutcomeUnknown))
                && let Some(preview) = files.preview.as_mut()
            {
                preview.can_save_original = false;
            }
            let notice = match outcome {
                Ok(_) => {
                    files.preview = None;
                    clear_draft(window);
                    match (saving_original, refresh_failed) {
                        (true, true) => "files-preview-original-saved-refresh",
                        (true, false) => "files-preview-original-saved",
                        (false, true) => "files-preview-saved-refresh",
                        (false, false) => "files-preview-saved",
                    }
                }
                Err(Error::Conflict | Error::NotFound) if saving_original => {
                    "files-preview-original-conflict"
                }
                Err(Error::Unsupported) if saving_original => "files-preview-original-unsupported",
                Err(Error::OutcomeUnknown) if saving_original => {
                    "files-preview-original-unconfirmed"
                }
                Err(Error::Conflict) => "files-entry-name-taken",
                Err(Error::InvalidInput) => "files-entry-invalid-name",
                Err(error) => TextError::File(error).message(),
            };
            files.notice = Some(notice.into());
        },
    );
}
