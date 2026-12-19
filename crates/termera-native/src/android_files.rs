// SPDX-License-Identifier: GPL-3.0-only

#[path = "android_files/model.rs"]
mod model;
#[path = "android_files/platform.rs"]
mod platform;
#[path = "android_files/remote.rs"]
mod remote;
#[cfg(feature = "terminal")]
pub(super) use remote::open as open_remote;
#[cfg(feature = "android-files-smoke")]
#[path = "android_files/smoke.rs"]
mod smoke;

use std::{collections::HashSet, future::Future, sync::Arc};

use slint::ComponentHandle;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::domain::Error;

use super::{
    FileRow, FileSelectionAction, FileStrings, FilesPreviewStrings, Gui, Shell, ShellWindow,
    model as rows,
};
use model::{Document, Page, PreviewError, ReadScope, preview_text};
use platform::Platform;

const MAX_DISPLAYED_DOCUMENTS: usize = 4096;
const MAX_FOLDER_DEPTH: usize = 128;

pub(super) struct Browser {
    platform: Arc<Platform>,
    runtime: Handle,
    folder: Option<Folder>,
    selected: Option<usize>,
    pub(super) busy: bool,
    remote: Option<remote::Mount>,
    operation: Option<CancellationToken>,
    notice: Option<&'static str>,
    #[cfg(feature = "android-files-smoke")]
    finished: tokio::sync::watch::Sender<u64>,
    #[cfg(feature = "android-files-smoke")]
    smoke_picker: bool,
}

#[derive(Clone)]
struct Location {
    tree: String,
    trail: Vec<Document>,
}

struct Folder {
    location: Location,
    documents: Vec<Document>,
    next: Option<i32>,
}

impl Folder {
    fn append(&mut self, page: Page) -> usize {
        let mut seen: HashSet<_> = self
            .documents
            .iter()
            .map(|document| document.id.as_str())
            .collect();
        let appended: Vec<_> = page
            .documents
            .iter()
            .filter(|document| seen.insert(document.id.as_str()))
            .cloned()
            .collect();
        let discarded =
            (self.documents.len() + appended.len()).saturating_sub(MAX_DISPLAYED_DOCUMENTS);
        self.documents.drain(..discarded);
        self.documents.extend(appended);
        self.next = page.next;
        discarded
    }
}

impl Browser {
    pub(super) fn new(app: &slint::android::AndroidApp, runtime: Handle) -> Result<Self, Error> {
        Ok(Self {
            platform: Arc::new(Platform::new(app)?),
            runtime,
            folder: None,
            selected: None,
            busy: false,
            remote: None,
            operation: None,
            notice: None,
            #[cfg(feature = "android-files-smoke")]
            finished: tokio::sync::watch::channel(0).0,
            #[cfg(feature = "android-files-smoke")]
            smoke_picker: false,
        })
    }

    pub(super) fn shutdown(&self) {
        if let Some(stop) = &self.operation {
            stop.cancel();
        }
        self.platform.shutdown();
    }

    fn forget_tree(&mut self, window: &ShellWindow) {
        self.folder = None;
        self.selected = None;
        close_preview(window);
    }

    fn select(&mut self, window: &ShellWindow, index: i32) {
        if self.busy || window.get_files_preview_open() {
            return;
        }
        self.selected = usize::try_from(index)
            .ok()
            .filter(|index| self.document(*index).is_some());
        self.render_selection(window);
        remote::selection(window, self);
    }

    fn document(&self, index: usize) -> Option<&Document> {
        self.folder.as_ref()?.documents.get(index)
    }

    fn render_selection(&self, window: &ShellWindow) {
        window.set_files_left_selected(self.selected.map_or(-1, |index| index as i32));
        window.set_files_left_can_preview(
            self.selected
                .and_then(|index| self.document(index))
                .is_some_and(|document| !document.directory),
        );
    }
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    let browser = &shell.files;
    window.set_files_title(shell.message("files-title"));
    window.set_files_unmounted(shell.message("files-unmounted"));
    window.set_files_open_folder(shell.message("files-open-folder"));
    window.set_files_change_folder(shell.message("files-change-folder"));
    window.set_file_strings(FileStrings {
        left_pane: shell.message("files-selected-folder"),
        right_pane: "SFTP".into(),
        cancel: shell.message("files-cancel-copy"),
        path: shell.message("files-folder-path"),
        entries: shell.message("files-entries"),
        directory: shell.message("files-directory"),
        file: shell.message("files-file"),
        empty_directory: shell.message("files-empty"),
        open: shell.message("files-open-folder"),
        go_up: shell.message("files-go-up"),
        refresh: shell.message("files-refresh"),
        load_more: shell.message("files-load-more"),
        working: shell.message("files-loading"),
        ..Default::default()
    });
    window.set_files_preview_strings(FilesPreviewStrings {
        preview: shell.message("files-preview-action"),
        close: shell.message("files-preview-close"),
        content: shell.message("files-preview-content"),
        ..Default::default()
    });
    window.set_files_mounted(browser.folder.is_some() || browser.remote.is_some());
    window.set_files_local_mounted(browser.folder.is_some());
    window.set_files_busy(browser.busy);
    window.set_files_notice(
        browser
            .notice
            .map_or_else(Default::default, |key| shell.message(key)),
    );
    window.set_files_notice_error(browser.notice.is_some_and(|notice| {
        !matches!(
            notice,
            "files-copy-complete"
                | "files-copy-cancelled"
                | "files-remote-connect-cancelled"
                | "files-preview-saved-refresh"
        )
    }));

    if let Some(folder) = &browser.folder {
        let mut path = shell.message("files-selected-folder").to_string();
        for document in &folder.location.trail {
            path.push_str(" / ");
            path.push_str(&document.name);
        }
        window.set_files_left_path(path.into());
        window.set_files_left_up(!folder.location.trail.is_empty());
        window.set_files_left_more(folder.next.is_some());
        window.set_files_left_rows(rows(folder.documents.iter().map(|document| {
            let detail = document.size.map_or_else(Default::default, |size| {
                let mut arguments = termera_i18n::FluentArgs::new();
                arguments.set("bytes", size.to_string());
                shell
                    .text
                    .message("files-size", Some(&arguments))
                    .expect("embedded translations")
                    .into()
            });
            FileRow {
                name: document.name.as_str().into(),
                detail,
                directory: document.directory,
            }
        })));
    } else {
        window.set_files_left_rows(Default::default());
        window.set_files_left_path(Default::default());
        window.set_files_left_more(false);
        window.set_files_left_up(false);
    }
    browser.render_selection(window);
    remote::render(window, shell);
}

fn run<T, Work>(
    window: &ShellWindow,
    gui: &Gui,
    scope: ReadScope,
    operation: impl FnOnce(Arc<Platform>) -> Work,
    done: impl FnOnce(&ShellWindow, &mut Browser, T) + 'static,
) where
    T: Send + 'static,
    Work: Future<Output = Result<T, Error>> + Send + 'static,
{
    let (runtime, platform) = {
        let mut shell = gui.borrow_mut();
        let browser = &mut shell.files;
        if browser.busy || window.get_files_preview_open() {
            return;
        }
        browser.busy = true;
        browser.notice = None;
        (browser.runtime.clone(), browser.platform.clone())
    };
    window.set_files_busy(true);
    window.set_files_notice(Default::default());
    let weak = window.as_weak();
    let state = gui.clone();
    let work = operation(platform);
    if slint::spawn_local(async move {
        let result = runtime.spawn(work).await.unwrap_or(Err(Error::Internal));
        let Some(window) = weak.upgrade() else { return };
        let mut shell = state.borrow_mut();
        let browser = &mut shell.files;
        browser.busy = false;
        browser.operation = None;
        window.set_files_copying(false);
        window.set_files_cancel_requested(false);
        match result {
            Ok(result) => done(&window, browser, result),
            Err(Error::Cancelled) => browser.notice = scope.cancel_notice(),
            Err(error) => {
                if scope.invalidates_tree(error) {
                    browser.forget_tree(&window);
                }
                browser.notice = Some(error_message(error));
            }
        }
        render(&window, &shell);
        #[cfg(feature = "android-files-smoke")]
        shell.files.finished.send_modify(|revision| *revision += 1);
    })
    .is_err()
    {
        let mut shell = gui.borrow_mut();
        shell.files.busy = false;
        shell.files.operation = None;
        window.set_files_copying(false);
        shell.files.notice = Some("shell-failed");
        render(window, &shell);
    }
}

fn error_message(error: Error) -> &'static str {
    match error {
        Error::PermissionDenied => "shell-permission-denied",
        Error::Conflict => "files-destination-exists",
        Error::AuthenticationFailed => "files-remote-auth-failed",
        Error::SshHostKeyChanged => "files-remote-host-mismatch",
        Error::SshHostUnknown => "files-remote-host-unknown",
        Error::Unsupported => "files-operation-unsupported",
        Error::SourceChanged => "files-transfer-source-changed",
        Error::InvalidInput => "files-entry-invalid-name",
        Error::NotFound => "files-not-found",
        Error::DeadlineExceeded => "files-timed-out",
        Error::ResourceExhausted => "shell-resource-limit",
        _ => "shell-failed",
    }
}

fn apply_page(browser: &mut Browser, location: Location, page: Page, action: Browse) {
    if !matches!(action, Browse::More(_)) {
        browser.selected = match action {
            Browse::Refresh => browser
                .selected
                .and_then(|index| browser.document(index))
                .and_then(|document| page.refreshed_selection(document)),
            _ => None,
        };
        browser.folder = Some(Folder {
            location,
            documents: Vec::new(),
            next: None,
        });
    }
    if let Some(folder) = browser.folder.as_mut() {
        let discarded = folder.append(page);
        browser.selected = browser
            .selected
            .and_then(|index| index.checked_sub(discarded));
    }
}

fn pick(window: &ShellWindow, gui: &Gui) {
    #[cfg(feature = "android-files-smoke")]
    let initial = gui
        .borrow()
        .files
        .smoke_picker
        .then_some(smoke::INITIAL_URI);
    #[cfg(not(feature = "android-files-smoke"))]
    let initial = None;
    run(
        window,
        gui,
        ReadScope::Picker,
        move |platform| async move {
            let tree = platform.pick(initial).await?;
            let page = platform.page(tree.clone(), None, 0).await?;
            Ok((
                Location {
                    tree,
                    trail: Vec::new(),
                },
                page,
            ))
        },
        |_, browser, (location, page)| apply_page(browser, location, page, Browse::Navigate),
    );
}

#[cfg(feature = "android-files-smoke")]
pub(super) use smoke::start as start_smoke;

enum Browse {
    Navigate,
    Refresh,
    More(i32),
}

fn browse(window: &ShellWindow, gui: &Gui, location: Location, action: Browse) {
    let offset = match action {
        Browse::More(offset) => offset,
        _ => 0,
    };
    run(
        window,
        gui,
        ReadScope::Current,
        |platform| async move {
            let parent = location.trail.last().map(|document| document.id.clone());
            let page = platform.page(location.tree.clone(), parent, offset).await?;
            Ok((location, page))
        },
        move |_, browser, (location, page)| apply_page(browser, location, page, action),
    );
}

fn preview(window: &ShellWindow, gui: &Gui) {
    let selected = {
        let shell = gui.borrow();
        let browser = &shell.files;
        browser.folder.as_ref().and_then(|folder| {
            let document = browser.document(browser.selected?)?;
            (!document.directory).then(|| (folder.location.tree.clone(), document.clone()))
        })
    };
    let Some((tree, document)) = selected else {
        return;
    };
    run(
        window,
        gui,
        ReadScope::Current,
        |platform| async move {
            let bytes = platform.preview(tree, document.id).await?;
            Ok((document.name, preview_text(bytes)))
        },
        |window, browser, (name, text)| match text {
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

pub(super) fn bind(window: &ShellWindow, gui: &Gui) {
    macro_rules! bind {
        ($callback:ident, |$window:ident, $state:ident $(, $arg:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let state = gui.clone();
            window.$callback(move |$($arg),*| {
                let Some($window) = weak.upgrade() else { return };
                let $state = &state;
                $body
            });
        }}
    }

    bind!(on_files_remote_disconnect, |window, state| {
        let mut shell = state.borrow_mut();
        if !shell.files.busy && !window.get_files_preview_open() {
            shell.files.remote = None;
            shell.files.notice = None;
            window.set_files_active_side(0);
            render(&window, &shell);
        }
    });
    bind!(on_files_copy, |window, state, side| {
        remote::copy(&window, state, side);
    });
    bind!(on_files_cancel, |window, state| {
        if let Some(stop) = &state.borrow().files.operation {
            window.set_files_cancel_requested(true);
            stop.cancel();
        }
    });
    bind!(on_files_pick_folder, |window, state| {
        pick(&window, state);
    });
    bind!(on_files_select, |window, state, side, row| {
        if side == 0 {
            state.borrow_mut().files.select(&window, row);
        } else if side == 1 {
            remote::select(&window, state, row);
        }
    });
    bind!(
        on_files_change_selection,
        |window, state, side, row, action| {
            let row = if action == FileSelectionAction::Clear {
                -1
            } else {
                row
            };
            if side == 0 {
                state.borrow_mut().files.select(&window, row);
            } else if side == 1 {
                remote::select(&window, state, row);
            }
        }
    );
    bind!(on_files_navigate, |window, state, side, row| {
        if side == 1 {
            remote::browse(&window, state, remote::Action::Enter(row));
            return;
        }
        if side != 0 {
            return;
        }
        let location = {
            let shell = state.borrow();
            let Some(folder) = &shell.files.folder else {
                return;
            };
            let Some(document) = usize::try_from(row)
                .ok()
                .and_then(|row| shell.files.document(row))
            else {
                return;
            };
            if !document.directory {
                return;
            }
            if folder.location.trail.len() >= MAX_FOLDER_DEPTH {
                window.set_files_notice(shell.message("shell-resource-limit"));
                window.set_files_notice_error(true);
                return;
            }
            let mut location = folder.location.clone();
            location.trail.push(document.clone());
            location
        };
        browse(&window, state, location, Browse::Navigate);
    });
    bind!(on_files_up, |window, state, side| {
        if side == 1 {
            remote::browse(&window, state, remote::Action::Up);
            return;
        }
        if side != 0 {
            return;
        }
        let location = state
            .borrow()
            .files
            .folder
            .as_ref()
            .map(|folder| folder.location.clone());
        if let Some(mut location) = location
            && location.trail.pop().is_some()
        {
            browse(&window, state, location, Browse::Navigate);
        }
    });
    bind!(on_files_refresh, |window, state, side| {
        if side == 1 {
            remote::browse(&window, state, remote::Action::Refresh);
            return;
        }
        if side != 0 {
            return;
        }
        let location = state
            .borrow()
            .files
            .folder
            .as_ref()
            .map(|folder| folder.location.clone());
        if let Some(location) = location {
            browse(&window, state, location, Browse::Refresh);
        }
    });
    bind!(on_files_more, |window, state, side| {
        if side == 1 {
            remote::browse(&window, state, remote::Action::More);
            return;
        }
        if side != 0 {
            return;
        }
        let next = state
            .borrow()
            .files
            .folder
            .as_ref()
            .and_then(|folder| Some((folder.location.clone(), folder.next?)));
        if let Some((location, offset)) = next {
            browse(&window, state, location, Browse::More(offset));
        }
    });
    bind!(on_files_preview_request, |window, state, side| {
        if side == 0 {
            preview(&window, state);
        } else if side == 1 {
            remote::preview(&window, state);
        }
    });
    bind!(on_files_preview_close, |window, _state| {
        close_preview(&window);
    });
}

fn close_preview(window: &ShellWindow) {
    window.set_files_preview_open(false);
    window.set_files_preview_ready(false);
    window.set_files_preview_content(Default::default());
    window.set_files_preview_title(Default::default());
}
