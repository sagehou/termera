// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::VecDeque,
    future::Future,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use slint::{ComponentHandle, SharedString};
use termera_files::LocalFiles;
use termera_i18n::FluentArgs;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    Error, Owner, RequestContext,
    files::{DirectoryPage, DirectoryReader, FileEntry, FileKind, FilePath, FileProvider},
};

use super::{FileRow, FileStrings, Gui, Shell, ShellWindow, model};

const COPY_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PENDING_COPIES: usize = 16;
const MAX_VISIBLE_ENTRIES: usize = 4096;

pub(super) struct Browser {
    runtime: Handle,
    root: Option<(PathBuf, Arc<LocalFiles>)>,
    panes: [Pane; 2],
    busy: bool,
    active_copy: Option<ActiveCopy>,
    pending_copies: VecDeque<CopyJob>,
    failed_copy: Option<(CopyJob, Error)>,
    notice: Option<&'static str>,
    #[cfg(feature = "shell-tests")]
    finished: watch::Sender<u64>,
}

struct CopyJob {
    provider: Arc<LocalFiles>,
    source: FilePath,
    destination: FilePath,
    target_directory: FilePath,
    target_pane: usize,
    size: Option<NonZeroU64>,
}

struct ActiveCopy {
    cancel: CancellationToken,
    filename: SharedString,
    progress: f32,
}

#[derive(Default)]
struct Pane {
    path: FilePath,
    entries: Vec<FileEntry>,
    reader: Option<Box<dyn DirectoryReader>>,
    selection: Option<usize>,
}

impl Browser {
    pub(super) fn new(runtime: Handle) -> Self {
        Self {
            runtime,
            root: None,
            panes: Default::default(),
            busy: false,
            active_copy: None,
            pending_copies: VecDeque::new(),
            failed_copy: None,
            notice: None,
            #[cfg(feature = "shell-tests")]
            finished: watch::channel(0).0,
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.pending_copies.clear();
        if let Some(copy) = &self.active_copy {
            copy.cancel.cancel();
        }
    }

    fn selected_copy(&self, side: usize) -> Option<CopyJob> {
        let target_pane = 1 - side;
        let from = &self.panes[side];
        let to = &self.panes[target_pane];
        let entry = from.entries.get(from.selection?)?;
        let (_, provider) = self.root.as_ref()?;
        (entry.kind == FileKind::File && from.path != to.path).then(|| CopyJob {
            provider: provider.clone(),
            source: from.path.join(entry.name.clone()),
            destination: to.path.join(entry.name.clone()),
            target_directory: to.path.clone(),
            target_pane,
            size: entry.size.and_then(NonZeroU64::new),
        })
    }

    fn queue_has_space(&self) -> bool {
        self.pending_copies.len() < MAX_PENDING_COPIES
    }
}

fn resolve_path(base: &Path, path: &FilePath) -> PathBuf {
    let mut current = base.to_owned();
    current.extend(path.components().iter().map(|name| name.as_os_str()));
    current
}

fn visible_label(value: &str) -> SharedString {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect::<String>()
        .into()
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    let files = &shell.files;
    window.set_files_title(shell.message("files-title"));
    window.set_files_unmounted(shell.message("files-unmounted"));
    window.set_files_open_folder(shell.message("files-open-folder"));
    window.set_files_change_folder(shell.message("files-change-folder"));
    window.set_files_folder_path(shell.message("files-folder-path"));
    window.set_file_strings(FileStrings {
        left_pane: shell.message("files-left"),
        right_pane: shell.message("files-right"),
        path: shell.message("files-folder-path"),
        entries: shell.message("files-entries"),
        directory: shell.message("files-directory"),
        file: shell.message("files-file"),
        empty_directory: shell.message("files-empty"),
        open: shell.message("files-open-folder"),
        go_up: shell.message("files-go-up"),
        refresh: shell.message("files-refresh"),
        load_more: shell.message("files-load-more"),
        copy_to_other: shell.message("files-copy-to-other"),
        cancel: shell.message("files-cancel-copy"),
        working: shell.message("files-loading"),
    });
    window.set_files_mounted(files.root.is_some());
    window.set_files_busy(files.busy);
    render_transfers(window, shell);
    let mut rows = files.panes.iter().map(|pane| {
        model(pane.entries.iter().map(|entry| {
            let detail = match entry.kind {
                FileKind::Directory => SharedString::default(),
                FileKind::Symlink => shell.message("files-link"),
                FileKind::File => entry.size.map_or_else(SharedString::default, |size| {
                    let mut arguments = termera_i18n::FluentArgs::new();
                    arguments.set("bytes", size.to_string());
                    shell
                        .text
                        .message("files-size", Some(&arguments))
                        .expect("embedded translations")
                        .into()
                }),
                FileKind::Other => shell.message("files-other"),
            };
            FileRow {
                name: visible_label(&entry.name.as_os_str().to_string_lossy()),
                detail,
                directory: entry.kind == FileKind::Directory,
            }
        }))
    });
    window.set_files_left_rows(rows.next().expect("left pane"));
    window.set_files_right_rows(rows.next().expect("right pane"));
    let [left, right] = &files.panes;
    let path = |pane: &Pane| {
        files
            .root
            .as_ref()
            .map_or_else(SharedString::default, |(base, _)| {
                visible_label(&resolve_path(base, &pane.path).to_string_lossy())
            })
    };
    window.set_files_left_path(path(left));
    window.set_files_right_path(path(right));
    window.set_files_left_more(left.reader.is_some());
    window.set_files_right_more(right.reader.is_some());
    window.set_files_left_up(!left.path.components().is_empty());
    window.set_files_right_up(!right.path.components().is_empty());
    render_selection(window, files);
}

fn render_selection(window: &ShellWindow, files: &Browser) {
    let [left, right] = &files.panes;
    window.set_files_left_selected(left.selection.map_or(-1, |row| row as i32));
    window.set_files_right_selected(right.selection.map_or(-1, |row| row as i32));
    window.set_files_copy_available(
        files.queue_has_space()
            && (files.selected_copy(0).is_some() || files.selected_copy(1).is_some()),
    );
}

fn render_transfers(window: &ShellWindow, shell: &Shell) {
    let files = &shell.files;
    let translate = |key, args: &FluentArgs<'_>| {
        shell
            .text
            .message(key, Some(args))
            .expect("embedded translations")
            .into()
    };
    let active = files.active_copy.as_ref();
    window.set_files_copying(active.is_some());
    window.set_files_cancel_requested(active.is_some_and(|copy| copy.cancel.is_cancelled()));
    window.set_files_progress(active.map_or(-1.0, |copy| copy.progress));
    window.set_files_copy_label(active.map_or_else(SharedString::default, |copy| {
        let mut args = FluentArgs::new();
        args.set("name", copy.filename.as_str());
        translate("files-copy-in-progress", &args)
    }));
    let waiting = files.pending_copies.len();
    window.set_files_queue_label(if waiting == 0 {
        SharedString::default()
    } else {
        let mut args = FluentArgs::new();
        args.set("count", waiting as i32);
        translate("files-queued", &args)
    });
    window.set_files_clear_queue_label(shell.message("files-clear-queue"));
    window.set_files_retry_label(shell.message("files-retry-copy"));

    let last_failure = files.failed_copy.as_ref().map(|(_, error)| *error);
    let notice = files.notice.or_else(|| last_failure.map(error_notice));
    window.set_files_retry_available(
        files.notice.is_none() && files.failed_copy.is_some() && files.queue_has_space(),
    );
    window.set_files_notice_error(
        notice.is_some_and(|key| !matches!(key, "files-copy-complete" | "files-copy-cancelled")),
    );
    window.set_files_notice(notice.map_or_else(SharedString::default, |key| shell.message(key)));
}

fn retryable_copy_error(error: Error) -> bool {
    matches!(
        error,
        Error::Cancelled | Error::DeadlineExceeded | Error::ResourceExhausted | Error::Unavailable
    )
}

fn error_notice(error: Error) -> &'static str {
    match error {
        Error::InvalidInput => "files-invalid-path",
        Error::NotFound => "files-not-found",
        Error::Conflict => "files-destination-exists",
        Error::PermissionDenied => "shell-permission-denied",
        Error::ResourceExhausted => "shell-resource-limit",
        Error::Cancelled => "files-copy-cancelled",
        Error::DeadlineExceeded => "files-timed-out",
        _ => "shell-failed",
    }
}

fn run<T: Send + 'static>(
    window: &ShellWindow,
    gui: &Gui,
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
    complete: impl FnOnce(&ShellWindow, &mut Browser, T) + 'static,
) {
    let job = {
        let mut shell = gui.borrow_mut();
        shell.files.busy = true;
        shell.files.notice = None;
        window.set_files_busy(true);
        window.set_files_notice("".into());
        shell.files.runtime.spawn(work)
    };
    let weak = window.as_weak();
    let gui = gui.clone();
    let _ = slint::spawn_local(async move {
        let result = job.await.unwrap_or(Err(Error::Internal));
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut shell = gui.borrow_mut();
        shell.files.busy = false;
        match result {
            Ok(value) => complete(&window, &mut shell.files, value),
            Err(error) => shell.files.notice = Some(error_notice(error)),
        }
        render(&window, &shell);
        #[cfg(feature = "shell-tests")]
        shell.files.finished.send_modify(|revision| *revision += 1);
    });
}

async fn read_pane(provider: &LocalFiles, owner: Owner, path: FilePath) -> Result<Pane, Error> {
    let mut reader = provider
        .open_directory(Shell::request(owner), &path)
        .await?;
    let DirectoryPage { entries, has_more } = reader.next_page(Shell::request(owner)).await?;
    Ok(Pane {
        path,
        entries,
        reader: has_more.then_some(reader),
        selection: None,
    })
}

fn mount(window: &ShellWindow, gui: &Gui, path: PathBuf) {
    let (owner, runtime) = {
        let shell = gui.borrow();
        if shell.files.busy {
            return;
        }
        (shell.owner, shell.files.runtime.clone())
    };
    run(
        window,
        gui,
        async move {
            let chosen = path.clone();
            let provider = runtime
                .clone()
                .spawn_blocking(move || LocalFiles::open(&chosen, owner, runtime))
                .await
                .map_err(|_| Error::Internal)??;
            let left = read_pane(&provider, owner, FilePath::default()).await?;
            let right = read_pane(&provider, owner, FilePath::default()).await?;
            Ok(((path, Arc::new(provider)), [left, right]))
        },
        |window, files, (root, panes)| {
            files.root = Some(root);
            files.panes = panes;
            window.set_files_edit_root(false);
        },
    );
}

fn navigate(window: &ShellWindow, gui: &Gui, side: usize, path: FilePath) {
    let (owner, provider) = {
        let shell = gui.borrow();
        if shell.files.busy {
            return;
        }
        let Some((_, provider)) = &shell.files.root else {
            return;
        };
        (shell.owner, provider.clone())
    };
    run(
        window,
        gui,
        async move { read_pane(&provider, owner, path).await },
        move |_, files, pane| {
            files.panes[side] = pane;
        },
    );
}

fn next_page(window: &ShellWindow, gui: &Gui, side: usize) {
    let (owner, mut reader) = {
        let mut shell = gui.borrow_mut();
        if shell.files.busy {
            return;
        }
        let Some(reader) = shell.files.panes[side].reader.take() else {
            return;
        };
        (shell.owner, reader)
    };
    run(
        window,
        gui,
        async move {
            let page = reader.next_page(Shell::request(owner)).await;
            Ok((page, reader))
        },
        move |_, files, (page, reader)| {
            let pane = &mut files.panes[side];
            let page = match page {
                Ok(page) => page,
                Err(error) => {
                    files.notice = Some(error_notice(error));
                    if matches!(error, Error::DeadlineExceeded | Error::ResourceExhausted) {
                        pane.reader = Some(reader);
                    }
                    return;
                }
            };
            let discard =
                (pane.entries.len() + page.entries.len()).saturating_sub(MAX_VISIBLE_ENTRIES);
            pane.entries.drain(..discard);
            pane.entries.extend(page.entries);
            pane.selection = None;
            pane.reader = page.has_more.then_some(reader);
        },
    );
}

fn enqueue_copy(window: &ShellWindow, gui: &Gui, side: usize) {
    {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.busy || !files.queue_has_space() {
            return;
        }
        let Some(copy) = files.selected_copy(side) else {
            return;
        };
        files.pending_copies.push_back(copy);
        if files.active_copy.is_none() {
            files.notice = None;
            files.failed_copy = None;
        }
        render_transfers(window, &shell);
        render_selection(window, &shell.files);
    }
    start_next_copy(window, gui);
}

fn start_next_copy(window: &ShellWindow, gui: &Gui) {
    let (copy, owner, runtime, cancel) = {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.active_copy.is_some() {
            return;
        }
        let Some(copy) = files.pending_copies.pop_front() else {
            return;
        };
        let filename = copy
            .source
            .components()
            .last()
            .expect("copy has a filename");
        let cancel = CancellationToken::new();
        files.active_copy = Some(ActiveCopy {
            cancel: cancel.clone(),
            filename: visible_label(&filename.as_os_str().to_string_lossy()),
            progress: copy.size.map_or(-1.0, |_| 0.0),
        });
        let runtime = files.runtime.clone();
        render_transfers(window, &shell);
        render_selection(window, &shell.files);
        (copy, shell.owner, runtime, cancel)
    };

    let size = copy.size;
    let (progress, mut bytes) = watch::channel(0);
    let mut job = runtime.spawn(async move {
        let stopped = || cancel.is_cancelled();
        let request = RequestContext::new(owner, Instant::now() + COPY_TIMEOUT, &stopped);
        let result = copy
            .provider
            .copy_new_file(request, &copy.source, &copy.destination, &cancel, progress)
            .await;
        let refreshed = if result.is_ok() {
            read_pane(&copy.provider, owner, copy.target_directory.clone())
                .await
                .ok()
        } else {
            None
        };
        (copy, result, refreshed)
    });
    let weak = window.as_weak();
    let gui = gui.clone();
    let _ = slint::spawn_local(async move {
        let mut watching = true;
        let result = loop {
            tokio::select! {
                result = &mut job => break result,
                change = bytes.changed(), if watching => {
                    watching = change.is_ok();
                    if let Some(total) = size {
                        let done = *bytes.borrow_and_update();
                        let progress = (done as f64 / total.get() as f64).clamp(0.0, 1.0) as f32;
                        if let Some(copy) = &mut gui.borrow_mut().files.active_copy {
                            copy.progress = progress;
                        }
                        if let Some(window) = weak.upgrade() {
                            window.set_files_progress(progress);
                        }
                    }
                }
            }
        };
        let Some(window) = weak.upgrade() else {
            return;
        };
        {
            let mut shell = gui.borrow_mut();
            let files = &mut shell.files;
            files.active_copy = None;
            match result {
                Ok((copy, Ok(_), refreshed)) => {
                    if let Some(pane) = refreshed
                        && !files.busy
                        && files
                            .root
                            .as_ref()
                            .is_some_and(|(_, provider)| Arc::ptr_eq(provider, &copy.provider))
                        && files.panes[copy.target_pane].path == copy.target_directory
                    {
                        files.panes[copy.target_pane] = pane;
                    }
                    if files.pending_copies.is_empty()
                        && files.failed_copy.is_none()
                        && files.notice.is_none()
                    {
                        files.notice = Some("files-copy-complete");
                    }
                }
                Ok((copy, Err(error), _)) => {
                    files.failed_copy = retryable_copy_error(error).then_some((copy, error));
                    files.notice = files.failed_copy.is_none().then(|| error_notice(error));
                }
                Err(_) => files.notice = Some(error_notice(Error::Internal)),
            }
            render(&window, &shell);
            #[cfg(feature = "shell-tests")]
            shell.files.finished.send_modify(|revision| *revision += 1);
        }
        start_next_copy(&window, &gui);
    });
}

pub(super) fn bind(window: &ShellWindow, gui: &Gui) {
    macro_rules! on {
        ($callback:ident, |$window:ident, $gui:ident $(, $parameter:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let state = gui.clone();
            window.$callback(move |$($parameter),*| {
                let Some($window) = weak.upgrade() else { return; };
                let $gui = &state;
                $body
            });
        }};
    }
    on!(on_files_mount, |window, gui, path| {
        mount(&window, gui, PathBuf::from(path.as_str()));
    });
    on!(on_files_select, |window, gui, side, row| {
        let (Ok(side @ 0..=1), Ok(row)) = (usize::try_from(side), usize::try_from(row)) else {
            return;
        };
        let mut shell = gui.borrow_mut();
        if shell.files.busy || row >= shell.files.panes[side].entries.len() {
            return;
        }
        shell.files.panes[side].selection = Some(row);
        shell.files.panes[1 - side].selection = None;
        render_selection(&window, &shell.files);
    });
    on!(on_files_navigate, |window, gui, side, row| {
        let (Ok(side @ 0..=1), Ok(row)) = (usize::try_from(side), usize::try_from(row)) else {
            return;
        };
        let path = {
            let shell = gui.borrow();
            let pane = &shell.files.panes[side];
            pane.entries
                .get(row)
                .filter(|entry| entry.kind == FileKind::Directory)
                .map(|entry| pane.path.join(entry.name.clone()))
        };
        if let Some(path) = path {
            navigate(&window, gui, side, path);
        }
    });
    on!(on_files_up, |window, gui, side| {
        let Ok(side @ 0..=1) = usize::try_from(side) else {
            return;
        };
        let path = {
            let shell = gui.borrow();
            let Some((_, parents)) = shell.files.panes[side].path.components().split_last() else {
                return;
            };
            parents
                .iter()
                .cloned()
                .fold(FilePath::default(), |parent, name| parent.join(name))
        };
        navigate(&window, gui, side, path);
    });
    on!(on_files_refresh, |window, gui, side| {
        let Ok(side @ 0..=1) = usize::try_from(side) else {
            return;
        };
        let path = gui.borrow().files.panes[side].path.clone();
        navigate(&window, gui, side, path);
    });
    on!(on_files_more, |window, gui, side| {
        if let Ok(side @ 0..=1) = usize::try_from(side) {
            next_page(&window, gui, side);
        }
    });
    on!(on_files_copy, |window, gui, side| {
        if let Ok(side @ 0..=1) = usize::try_from(side) {
            enqueue_copy(&window, gui, side);
        }
    });
    on!(on_files_retry, |window, gui| {
        {
            let mut shell = gui.borrow_mut();
            let files = &mut shell.files;
            if !files.queue_has_space() {
                return;
            }
            let Some((copy, _)) = files.failed_copy.take() else {
                return;
            };
            files.pending_copies.push_back(copy);
            files.notice = None;
            render_transfers(&window, &shell);
            render_selection(&window, &shell.files);
        }
        start_next_copy(&window, gui);
    });
    on!(on_files_clear_queue, |window, gui| {
        let mut shell = gui.borrow_mut();
        shell.files.pending_copies.clear();
        render_transfers(&window, &shell);
        render_selection(&window, &shell.files);
    });
    on!(on_files_cancel, |window, gui| {
        let shell = gui.borrow();
        if let Some(copy) = &shell.files.active_copy {
            copy.cancel.cancel();
            window.set_files_cancel_requested(true);
        }
    });
}

#[cfg(feature = "shell-tests")]
pub(super) async fn smoke(
    window: &ShellWindow,
    gui: &Gui,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;

    use slint::Model;

    async fn applied(
        finished: &mut watch::Receiver<u64>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (elapsed, deadline) = tokio::sync::oneshot::channel();
        slint::Timer::single_shot(Duration::from_secs(8), move || {
            let _ = elapsed.send(());
        });
        tokio::select! {
            changed = finished.changed() => { changed?; }
            _ = deadline => return Err("file action timed out".into()),
        }
        Ok(())
    }

    let fixture = tempfile::tempdir()?;
    fs::create_dir(fixture.path().join("source"))?;
    fs::create_dir(fixture.path().join("destination"))?;
    let payload = b"file-workspace smoke";
    fs::write(fixture.path().join("source/sample.txt"), payload)?;
    for index in 1..140 {
        fs::write(fixture.path().join(format!("source/file-{index}")), [])?;
    }
    let mut finished = gui.borrow().files.finished.subscribe();
    window.set_page(super::WINDOW_FILES);
    window.invoke_files_mount(fixture.path().to_string_lossy().as_ref().into());
    applied(&mut finished).await?;
    assert!(window.get_files_mounted());

    let directory_at = |side, name| {
        let rows = if side == 0 {
            window.get_files_left_rows()
        } else {
            window.get_files_right_rows()
        };
        rows.iter()
            .position(|row| row.directory && row.name == name)
            .expect("fixture directory") as i32
    };
    window.invoke_files_navigate(0, directory_at(0, "source"));
    applied(&mut finished).await?;
    window.invoke_files_navigate(1, directory_at(1, "destination"));
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_rows().row_count(), 128);
    assert!(window.get_files_left_more());
    window.invoke_files_more(0);
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_rows().row_count(), 140);

    let file_row = |name| {
        window
            .get_files_left_rows()
            .iter()
            .position(|row| row.name == name)
            .expect("fixture file") as i32
    };
    window.invoke_files_select(0, file_row("sample.txt"));
    assert!(window.get_files_copy_available());
    window.invoke_files_copy(0);
    assert!(window.get_files_copying());
    assert!(!window.get_files_busy());

    window.invoke_files_select(0, file_row("file-1"));
    for _ in 0..=MAX_PENDING_COPIES {
        window.invoke_files_copy(0);
    }
    assert_eq!(gui.borrow().files.pending_copies.len(), MAX_PENDING_COPIES);
    assert!(!window.get_files_copy_available());
    assert!(!window.get_files_queue_label().is_empty());
    window.invoke_files_clear_queue();
    assert!(window.get_files_queue_label().is_empty());
    assert!(window.get_files_copying());
    assert!(window.get_files_copy_available());

    window.invoke_files_copy(0);
    assert!(!window.get_files_queue_label().is_empty());
    window.invoke_files_up(1);
    assert!(window.get_files_busy());
    window.set_page(super::WINDOW_WORKSPACE);
    while window.get_files_copying() || window.get_files_busy() {
        applied(&mut finished).await?;
    }
    window.set_page(super::WINDOW_FILES);
    assert!(window.get_files_queue_label().is_empty());
    assert!(!window.get_files_right_up());
    window.invoke_files_navigate(1, directory_at(1, "destination"));
    applied(&mut finished).await?;
    assert_eq!(
        fs::read(fixture.path().join("destination/sample.txt"))?,
        payload
    );
    assert!(fixture.path().join("destination/file-1").is_file());
    assert_eq!(window.get_files_right_rows().row_count(), 2);

    window.invoke_files_select(0, file_row("file-2"));
    {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        files.failed_copy = Some((files.selected_copy(0).unwrap(), Error::Cancelled));
        files.notice = None;
        render_transfers(window, &shell);
    }
    assert!(window.get_files_retry_available());
    window.invoke_files_retry();
    applied(&mut finished).await?;
    assert!(fixture.path().join("destination/file-2").is_file());
    assert!(!window.get_files_retry_available());

    window.invoke_files_select(0, file_row("sample.txt"));
    window.invoke_files_copy(0);
    window.invoke_files_select(0, file_row("file-3"));
    window.invoke_files_copy(0);
    while window.get_files_copying() {
        applied(&mut finished).await?;
    }
    assert!(fixture.path().join("destination/file-3").is_file());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-destination-exists")
    );
    assert!(window.get_files_notice_error());
    assert!(!window.get_files_retry_available());
    assert_eq!(
        fs::read(fixture.path().join("destination/sample.txt"))?,
        payload
    );
    window.set_page(super::WINDOW_WORKSPACE);
    Ok(())
}
