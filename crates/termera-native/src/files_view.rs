// SPDX-License-Identifier: GPL-3.0-only

#[cfg(feature = "shell-tests")]
#[path = "files_view/batch_smoke.rs"]
mod batch_smoke;
#[path = "files_view/entry.rs"]
mod entry;
#[cfg(feature = "shell-tests")]
#[path = "files_view/large_smoke.rs"]
mod large_smoke;
#[path = "files_view/listing.rs"]
mod listing;
#[path = "files_view/preview.rs"]
mod preview;
#[cfg(feature = "shell-tests")]
#[path = "files_view/preview_smoke.rs"]
mod preview_smoke;
#[path = "files_view/remote.rs"]
pub(super) mod remote;
#[path = "files_view/scp.rs"]
mod scp;
#[path = "files_view/selection.rs"]
mod selection;

use std::{
    collections::{HashSet, VecDeque},
    future::Future,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use slint::{ComponentHandle, SharedString};
use termera_files::{LocalFiles, LocalTransfer};
use termera_i18n::FluentArgs;
use termera_protocols::ssh::SftpUpload;
use termera_storage::TransferPreferences;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    ConnectionId, ConnectionTarget, Error, HostKeyStore, Owner, RequestContext,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        FileReader,
    },
};

use super::{
    FileRow, FileStrings, FilesRemoteStrings, FilesScpStrings, FilesSelectionStrings, Gui, Shell,
    ShellWindow, WINDOW_FILES, model,
};
use remote::{RemoteProtocol, RemoteProvider};
use selection::Selection;

const BROWSE_TIMEOUT: Duration = Duration::from_secs(20);
const COPY_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PENDING_COPIES: usize = 16;
const MAX_VISIBLE_ENTRIES: usize = 4096;

pub(super) struct Browser {
    runtime: Handle,
    shutdown: CancellationToken,
    root: Option<(PathBuf, Arc<LocalFiles>)>,
    remote: remote::State,
    panes: [Pane; 2],
    // Only the UI thread holds Slint values. Refresh these on directory or
    // locale updates and reuse localized strings while typing a filter.
    row_cache: [std::cell::RefCell<Vec<FileRow>>; 2],
    busy: bool,
    active_copy: Option<ActiveCopy>,
    pending_copies: VecDeque<CopyJob>,
    interrupted: VecDeque<(CopyJob, Error)>,
    next_ticket: i32,
    preferences: TransferPreferences,
    entry_change: Option<entry::Pending>,
    preview: Option<preview::Preview>,
    notice: Option<Notice>,
    #[cfg(feature = "shell-tests")]
    finished: watch::Sender<u64>,
}

#[derive(Clone, Copy)]
enum Notice {
    Message(&'static str),
    CopyCapacity(usize),
    BatchDelete {
        deleted: usize,
        total: usize,
        error: Option<Error>,
        refresh_failed: bool,
    },
}

impl From<&'static str> for Notice {
    fn from(key: &'static str) -> Self {
        Self::Message(key)
    }
}

#[derive(Clone)]
enum FileSource {
    Local(Arc<LocalFiles>),
    Remote(Arc<RemoteProvider>),
}

impl FileSource {
    /// Downloads need only a readable provider; an upload additionally needs a
    /// create-only publication path, which a read-only endpoint cannot offer.
    fn accepts_upload(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Remote(provider) => provider.supports_upload(),
        }
    }

    /// Whether the pane may offer folder creation, rename, delete and save.
    fn can_modify(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Remote(provider) => provider.supports_changes(),
        }
    }

    fn provider(&self) -> &dyn FileProvider {
        match self {
            Self::Local(provider) => provider.as_ref(),
            Self::Remote(provider) => provider.as_ref(),
        }
    }

    fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => Arc::ptr_eq(a, b),
            (Self::Remote(a), Self::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

struct CopyJob {
    ticket: i32,
    route: CopyRoute,
    source: FilePath,
    destination: FilePath,
    size: Option<NonZeroU64>,
    transfer: Option<StagedTransfer>,
}

enum CopyRoute {
    Panes {
        from: FileSource,
        to: FileSource,
        target_pane: usize,
    },
    Scp(Box<scp::Transfer>),
}

enum StagedTransfer {
    Local(LocalTransfer),
    Sftp(SftpUpload),
}

impl CopyJob {
    // Only pane transfers have a separate destination name. Keep the original
    // providers and parent, even when either pane has navigated elsewhere.
    fn alternate_destination(&self) -> Option<FilePath> {
        if !matches!(self.route, CopyRoute::Panes { .. }) {
            return None;
        }
        let (_, _, parent) = self.destination_pane()?;
        let name = self.destination.components().last()?.as_os_str().to_str()?;
        Some(parent.join(sibling_name(name)?))
    }

    fn attached_to(&self, files: &Browser) -> bool {
        let CopyRoute::Panes {
            from,
            to,
            target_pane,
        } = &self.route
        else {
            return false;
        };
        files
            .source_at(*target_pane)
            .is_some_and(|current| current.same_as(to))
            && files
                .source_at(1 - *target_pane)
                .is_some_and(|current| current.same_as(from))
    }

    fn can_retry(&self, files: &Browser) -> bool {
        match &self.route {
            CopyRoute::Scp(transfer) => files
                .root
                .as_ref()
                .is_some_and(|(_, root)| Arc::ptr_eq(root, &transfer.local)),
            CopyRoute::Panes { .. } => self.attached_to(files),
        }
    }

    /// The remote provider a pane job touches, so a disconnecting mount can
    /// cancel or discard exactly its own transfers.
    fn remote(&self) -> Option<&Arc<RemoteProvider>> {
        match &self.route {
            CopyRoute::Panes {
                from: FileSource::Remote(remote),
                ..
            }
            | CopyRoute::Panes {
                to: FileSource::Remote(remote),
                ..
            } => Some(remote),
            _ => None,
        }
    }

    fn destination_pane(&self) -> Option<(usize, FileSource, FilePath)> {
        let (side, provider) = match &self.route {
            CopyRoute::Panes {
                to, target_pane, ..
            } => (*target_pane, to.clone()),
            CopyRoute::Scp(transfer) if !transfer.upload => {
                (0, FileSource::Local(transfer.local.clone()))
            }
            CopyRoute::Scp(_) => return None,
        };
        let (_, parents) = self.destination.components().split_last()?;
        let path = parents
            .iter()
            .cloned()
            .fold(FilePath::default(), |path, name| path.join(name));
        Some((side, provider, path))
    }

    fn offset(&self) -> u64 {
        match &self.transfer {
            Some(StagedTransfer::Local(transfer)) => transfer.offset(),
            Some(StagedTransfer::Sftp(transfer)) => transfer.offset(),
            None => 0,
        }
    }

    async fn transfer(
        &mut self,
        request: RequestContext<'_>,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
        total: watch::Sender<Option<NonZeroU64>>,
    ) -> Result<u64, Error> {
        let (from, to) = match &self.route {
            CopyRoute::Panes { from, to, .. } => (from, to),
            CopyRoute::Scp(transfer) => {
                return transfer
                    .run(
                        request,
                        &self.source,
                        &self.destination,
                        cancel,
                        progress,
                        total,
                    )
                    .await;
            }
        };
        let size = self.size.map(NonZeroU64::get);
        let open = async {
            let source: Box<dyn FileReader> = match from {
                FileSource::Local(from) => Box::new(from.open_read(request, &self.source).await?),
                FileSource::Remote(from) => from.open_read(request, &self.source, size).await?,
            };
            Ok::<_, Error>(source)
        };
        let mut source = cancel
            .run_until_cancelled(open)
            .await
            .ok_or(Error::Cancelled)??;
        total.send_replace(source.size().and_then(NonZeroU64::new));
        // A single-request provider publishes in one call, so nothing is staged.
        if let FileSource::Remote(to) = to
            && to.sftp().is_none()
        {
            return to
                .upload_new_file(
                    request,
                    &self.destination,
                    source.as_mut(),
                    cancel,
                    progress,
                )
                .await;
        }
        if self.transfer.is_none() {
            let size = source.size().ok_or(Error::Unsupported)?;
            self.transfer = Some(match to {
                FileSource::Local(to) => StagedTransfer::Local(
                    to.start_transfer(request, &self.destination, size).await?,
                ),
                FileSource::Remote(to) => {
                    // Only the SFTP adapter can refuse an existing destination.
                    let sftp = to.sftp().ok_or(Error::Unsupported)?;
                    StagedTransfer::Sftp(sftp.start_upload(request, &self.destination, size)?)
                }
            });
        }
        match self
            .transfer
            .as_mut()
            .expect("the transfer was initialized")
        {
            StagedTransfer::Local(transfer) => {
                transfer
                    .receive(request, source.as_mut(), cancel, progress)
                    .await
            }
            StagedTransfer::Sftp(transfer) => {
                transfer
                    .send(request, source.as_mut(), cancel, progress)
                    .await
            }
        }
    }
}

struct ActiveCopy {
    cancel: CancellationToken,
    filename: SharedString,
    progress: f32,
    remote: bool,
}

#[derive(Default)]
struct Pane {
    path: FilePath,
    entries: listing::Listing,
    reader: Option<Box<dyn DirectoryReader>>,
    selection: Selection,
}

impl Pane {
    fn selected_entries(&self) -> impl Iterator<Item = &FileEntry> {
        self.selection
            .rows()
            .map(|row| self.entries.get(row).expect("selected file"))
    }

    fn distinct_selection(&self) -> impl Iterator<Item = &FileEntry> {
        let mut names = HashSet::new();
        self.selected_entries()
            .filter(move |&entry| names.insert(entry.name.as_os_str()))
    }
}

impl Browser {
    pub(super) fn new(
        runtime: Handle,
        keys: Arc<dyn HostKeyStore>,
        preferences: TransferPreferences,
    ) -> Self {
        Self {
            runtime,
            shutdown: CancellationToken::new(),
            root: None,
            remote: remote::State::new(keys),
            panes: Default::default(),
            row_cache: Default::default(),
            busy: false,
            active_copy: None,
            pending_copies: VecDeque::new(),
            interrupted: VecDeque::new(),
            next_ticket: 1,
            preferences,
            entry_change: None,
            preview: None,
            notice: None,
            #[cfg(feature = "shell-tests")]
            finished: watch::channel(0).0,
        }
    }

    /// The folder open on the local side, when the pane has one.
    #[cfg(feature = "terminal")]
    pub(super) fn local_root(&self) -> Option<Arc<LocalFiles>> {
        self.root.as_ref().map(|(_, provider)| provider.clone())
    }

    /// The regular files selected in the local pane, in selection order.
    #[cfg(feature = "terminal")]
    pub(super) fn selected_local_files(&self) -> Vec<(String, FilePath)> {
        if self.root.is_none() {
            return Vec::new();
        }
        let pane = &self.panes[0];
        pane.distinct_selection()
            .filter(|entry| entry.kind == FileKind::File)
            .map(|entry| {
                (
                    entry.name.as_os_str().to_string_lossy().into_owned(),
                    pane.path.join(entry.name.clone()),
                )
            })
            .collect()
    }

    #[cfg(all(feature = "shell-tests", feature = "terminal"))]
    pub(super) fn file_updates(&self) -> watch::Receiver<u64> {
        self.finished.subscribe()
    }

    pub(super) fn shutdown(&mut self) {
        self.pending_copies.clear();
        self.interrupted.clear();
        if let Some(copy) = &self.active_copy {
            copy.cancel.cancel();
        }
        self.shutdown.cancel();
    }

    fn browsing_blocked(&self) -> bool {
        self.busy || self.entry_change.is_some() || self.preview.is_some()
    }

    /// Unmounts the remote side and drops every queued transfer that used it.
    /// The provider itself releases its connections when the last owner drops.
    fn disconnect_remote(&mut self) {
        self.remote.mounted = None;
        self.panes[1] = Pane::default();
        self.pending_copies.retain(|copy| copy.remote().is_none());
        self.interrupted.retain(|(copy, _)| copy.remote().is_none());
        if let Some(copy) = &self.active_copy
            && copy.remote
        {
            copy.cancel.cancel();
        }
    }

    fn source_at(&self, side: usize) -> Option<FileSource> {
        if side == 1
            && let Some(remote) = &self.remote.mounted
        {
            return Some(FileSource::Remote(remote.provider.clone()));
        }
        self.root
            .as_ref()
            .map(|(_, provider)| FileSource::Local(provider.clone()))
    }

    fn shows_folder(&self, side: usize, source: &FileSource, directory: &FilePath) -> bool {
        &self.panes[side].path == directory
            && self
                .source_at(side)
                .is_some_and(|pane| pane.same_as(source))
    }

    fn apply_refreshed_panes(&mut self, refreshed: [Option<Result<Pane, Error>>; 2]) -> bool {
        let mut refresh_failed = false;
        for (pane, updated) in self.panes.iter_mut().zip(refreshed) {
            match updated {
                Some(Ok(updated)) => *pane = updated,
                Some(Err(_)) => {
                    pane.selection = Selection::default();
                    pane.reader = None;
                    refresh_failed = true;
                }
                None => {}
            }
        }
        refresh_failed
    }

    fn copy_jobs(&self, side: usize) -> Option<impl Iterator<Item = CopyJob> + '_> {
        let target_pane = 1 - side;
        let from = &self.panes[side];
        let to = &self.panes[target_pane];
        let source = self.source_at(side)?;
        let destination = self.source_at(target_pane)?;
        if from.selection.len() == 0
            || from
                .selected_entries()
                .any(|entry| entry.kind != FileKind::File)
            || (source.same_as(&destination) && from.path == to.path)
            || !destination.accepts_upload()
        {
            return None;
        }
        Some(from.distinct_selection().map(move |entry| CopyJob {
            ticket: 0,
            route: CopyRoute::Panes {
                from: source.clone(),
                to: destination.clone(),
                target_pane,
            },
            source: from.path.join(entry.name.clone()),
            destination: to.path.join(entry.name.clone()),
            size: entry.size.and_then(NonZeroU64::new),
            transfer: None,
        }))
    }

    fn queue(&mut self, mut job: CopyJob) {
        debug_assert!(self.queue_has_space());
        // Give every admission (including retries) a fresh identity. A stale
        // button can never remove the next row when the worker advances.
        job.ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.checked_add(1).unwrap_or(1);
        self.pending_copies.push_back(job);
    }

    fn copy_slots(&self) -> usize {
        // Each interrupted job keeps its slot, including its staging file.
        MAX_PENDING_COPIES + usize::from(self.active_copy.is_none())
            - self.pending_copies.len()
            - self.interrupted.len()
    }

    fn queue_has_space(&self) -> bool {
        self.copy_slots() > 0
    }
}

// Plan from the complete loaded page set, not the filtered view. There is
// no probing, automatic retry or overwrite if the provider reports a race.
fn plan_siblings(target: &Pane, jobs: &mut [CopyJob]) {
    let existing: HashSet<_> = target
        .entries
        .loaded
        .iter()
        .map(|entry| entry.name.as_os_str())
        .collect();
    let mut reserved: HashSet<_> = jobs
        .iter()
        .filter_map(|job| {
            job.destination
                .components()
                .last()
                .map(|name| name.as_os_str().to_owned())
        })
        .collect();
    for job in jobs {
        let Some(name) = job.destination.components().last() else {
            continue;
        };
        if !existing.contains(name.as_os_str()) {
            continue;
        }
        let mut candidate = name.clone();
        for _ in 0..128 {
            let Some(next) = candidate.as_os_str().to_str().and_then(sibling_name) else {
                break;
            };
            if !existing.contains(next.as_os_str()) && reserved.insert(next.as_os_str().to_owned())
            {
                job.destination = target.path.join(next);
                break;
            }
            candidate = next;
        }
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

fn sibling_name(name: &str) -> Option<FileName> {
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 => name.split_at(index),
        _ => (name, ""),
    };
    let numbered = stem
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .and_then(|(base, number)| Some((base, number.parse::<u32>().ok()?.checked_add(1)?)));
    let (stem, number) = numbered.unwrap_or((stem, 2));
    let suffix = format!(" ({number}){extension}");
    let limit = 255_usize.checked_sub(suffix.len())?;
    let stem = &stem[..stem.floor_char_boundary(limit)];
    if stem.is_empty() {
        return None;
    }
    FileName::new(format!("{stem}{suffix}")).ok()
}

#[test]
fn sibling_names_are_bounded_and_do_not_replace_the_extension() {
    for (input, expected) in [
        ("archive.tar.gz", "archive.tar (2).gz"),
        (".env", ".env (2)"),
        ("配置 (2).txt", "配置 (3).txt"),
        ("LICENSE", "LICENSE (2)"),
    ] {
        assert_eq!(sibling_name(input).unwrap().as_os_str(), expected);
    }
    let long = sibling_name(&format!("{}.txt", "界".repeat(83))).unwrap();
    assert!(long.as_os_str().len() <= 255);
    assert!(long.as_os_str().to_str().unwrap().ends_with(" (2).txt"));
    assert!(sibling_name(&format!("x.{}", "a".repeat(253))).is_none());
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    let files = &shell.files;
    render_preferences(window, shell);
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
        filter: shell.message("files-filter-loaded"),
        no_matches: shell.message("web-file-none"),
        clear_filter: shell.message("workspace-clear-search"),
        ascending: shell.message("web-name-asc"),
        descending: shell.message("web-name-desc"),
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
    window.set_files_selection_text(FilesSelectionStrings {
        multi_select: shell.message("files-multi-select"),
        select_all: shell.message("files-select-all"),
        clear: shell.message("files-clear-selection"),
    });
    window.set_files_local_mounted(files.root.is_some());
    window.set_files_mounted(files.root.is_some() || files.remote.mounted.is_some());
    let protocol = files
        .remote
        .profile
        .as_ref()
        .and_then(|profile| remote::protocol_of(profile.target()));
    let uploads = files
        .remote
        .mounted
        .as_ref()
        .is_some_and(|mounted| mounted.protocol().supports_upload());
    window.set_files_remote_text(FilesRemoteStrings {
        choose: shell.message("files-remote-choose"),
        connect: shell.message("files-remote-connect"),
        disconnect: shell.message("files-remote-disconnect"),
        username: shell.message("files-remote-username"),
        password: shell
            .message(protocol.map_or("files-remote-password", RemoteProtocol::secret_label)),
        // Only SSH asks for a host key fingerprint, so the field is absent otherwise.
        fingerprint: match protocol {
            None | Some(RemoteProtocol::Sftp) => shell.message("files-remote-fingerprint"),
            Some(_) => SharedString::default(),
        },
        fingerprint_info: match protocol {
            None | Some(RemoteProtocol::Sftp) => shell.message("files-remote-fingerprint-info"),
            Some(_) => SharedString::default(),
        },
        working: shell.message("files-remote-connecting"),
        upload: if uploads {
            shell.message("files-remote-upload")
        } else {
            SharedString::default()
        },
        download: shell.message("files-remote-download"),
    });
    window.set_files_scp_text(FilesScpStrings {
        transfer: shell.message("files-scp-open"),
        sftp: shell.message("files-sftp-browse"),
        local_path: shell.message("files-scp-local-path"),
        remote_path: shell.message("files-scp-remote-path"),
        upload: shell.message("files-scp-upload"),
        download: shell.message("files-scp-download"),
    });
    window.set_files_remote_open(files.remote.profile.is_some());
    window.set_files_remote_connecting(files.remote.attempt.is_some());
    window.set_files_remote_profile(
        files
            .remote
            .profile
            .as_ref()
            .map(remote::label)
            .unwrap_or_default()
            .into(),
    );
    window.set_files_remote_peer(
        files
            .remote
            .mounted
            .as_ref()
            .map_or("", |mounted| mounted.label.as_str())
            .into(),
    );
    // Legacy SCP transfers are offered for a selected SSH endpoint, whether or
    // not the pane has finished mounting it.
    window.set_files_left_can_modify(files.source_at(0).is_some_and(|source| source.can_modify()));
    window.set_files_right_can_modify(files.source_at(1).is_some_and(|source| source.can_modify()));
    window.set_files_scp_capable(
        files
            .remote
            .profile
            .as_ref()
            .and_then(|profile| remote::protocol_of(profile.target()))
            .is_some_and(RemoteProtocol::supports_scp),
    );
    window.set_files_busy(files.busy);
    entry::render(window, shell);
    preview::render(window, shell);
    render_transfers(window, shell);
    for (side, pane) in files.panes.iter().enumerate() {
        let rows = pane.entries.loaded.iter().map(|entry| {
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
        });
        files.row_cache[side].replace(rows.collect());
        render_listing(window, files, side);
    }
    let [left, right] = &files.panes;
    let local_path = |pane: &Pane| {
        files
            .root
            .as_ref()
            .map_or_else(SharedString::default, |(base, _)| {
                visible_label(&resolve_path(base, &pane.path).to_string_lossy())
            })
    };
    window.set_files_left_path(local_path(left));
    if files.remote.mounted.is_some() {
        let mut path = String::from(".");
        for component in right.path.components() {
            path.push('/');
            path.push_str(&component.as_os_str().to_string_lossy());
        }
        window.set_files_right_path(visible_label(&path));
    } else {
        window.set_files_right_path(local_path(right));
    }
    window.set_files_left_more(left.reader.is_some());
    window.set_files_right_more(right.reader.is_some());
    window.set_files_left_up(!left.path.components().is_empty());
    window.set_files_right_up(!right.path.components().is_empty());
    render_selection(window, shell);
}

fn render_listing(window: &ShellWindow, files: &Browser, side: usize) {
    let listing = &files.panes[side].entries;
    let cache = files.row_cache[side].borrow();
    let rows = model(listing.visible.iter().map(|&index| cache[index].clone()));
    if side == 0 {
        window.set_files_left_query(listing.query.as_str().into());
        window.set_files_left_order(listing.order);
        window.set_files_left_rows(rows);
    } else {
        window.set_files_right_query(listing.query.as_str().into());
        window.set_files_right_order(listing.order);
        window.set_files_right_rows(rows);
    }
}

fn render_selection(window: &ShellWindow, shell: &Shell) {
    let files = &shell.files;
    let [left, right] = &files.panes;
    let count_label = |count: i32| {
        if count == 0 {
            return SharedString::default();
        }
        let mut arguments = FluentArgs::new();
        arguments.set("count", count);
        shell
            .text
            .message("files-selected", Some(&arguments))
            .expect("embedded translations")
            .into()
    };
    let left_count = left.selection.len() as i32;
    let right_count = right.selection.len() as i32;
    window.set_files_left_selected(left.selection.cursor.map_or(-1, |row| row as i32));
    window.set_files_right_selected(right.selection.cursor.map_or(-1, |row| row as i32));
    window.set_files_left_selection(model(left.selection.mask(left.entries.len())));
    window.set_files_right_selection(model(right.selection.mask(right.entries.len())));
    window.set_files_left_selection_count(left_count);
    window.set_files_right_selection_count(right_count);
    window.set_files_left_selection_label(count_label(left_count));
    window.set_files_right_selection_label(count_label(right_count));
    window.set_files_left_copy_available(files.queue_has_space() && files.copy_jobs(0).is_some());
    window.set_files_right_copy_available(files.queue_has_space() && files.copy_jobs(1).is_some());
    preview::render_availability(window, files);
}

fn render_preferences(window: &ShellWindow, shell: &Shell) {
    window.set_transfer_settings_title(shell.message("native-transfer-settings"));
    window.set_conflict_label(shell.message("native-transfer-conflict"));
    window.set_conflict_options(model([
        shell.message("native-transfer-ask"),
        shell.message("native-transfer-number"),
    ]));
    window.set_retry_policy_label(shell.message("native-transfer-retry"));
    window.set_retry_options(model([
        shell.message("native-transfer-resume"),
        shell.message("native-transfer-restart"),
    ]));
    window.set_conflict_index(i32::from(shell.files.preferences.keep_both));
    window.set_retry_index(i32::from(shell.files.preferences.restart));
}

fn save_preferences(
    window: &ShellWindow,
    gui: &Gui,
    prefs: TransferPreferences,
) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let (store, owner) = {
        let shell = gui.borrow();
        (shell.store.clone(), shell.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let state = gui.clone();
    let task = slint::spawn_local(async move {
        let result = store
            .save_transfer_preferences(Shell::request(owner), prefs)
            .await;
        let Some(window) = weak.upgrade() else { return };
        let mut shell = state.borrow_mut();
        if result.is_ok() {
            shell.files.preferences = prefs;
            window.set_status(SharedString::default());
        } else {
            window.set_status(shell.message("native-transfer-save-error"));
        }
        render_preferences(&window, &shell);
        render_transfers(&window, &shell);
        window.set_busy(false);
    });
    if task.is_err() {
        window.set_busy(false);
        render_preferences(window, &gui.borrow());
        window.set_status(gui.borrow().message("native-transfer-save-error"));
    }
    task.ok()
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
    let failed = files
        .interrupted
        .front()
        .filter(|_| files.preview.is_none());
    let row = |copy: &CopyJob, review: bool| {
        let path = resolve_path(Path::new(""), &copy.destination);
        super::TransferRow {
            ticket: copy.ticket,
            path: visible_label(&path.to_string_lossy()),
            review,
            action: shell.message(if review {
                "native-transfer-review"
            } else {
                "native-transfer-remove"
            }),
        }
    };
    window.set_transfer_rows(model(
        files
            .interrupted
            .iter()
            .map(|(copy, _)| row(copy, true))
            .chain(files.pending_copies.iter().map(|copy| row(copy, false))),
    ));
    let alternate = failed
        .filter(|(_, error)| *error == Error::Conflict)
        .and_then(|(copy, _)| copy.alternate_destination());
    let has_partial = failed.is_some_and(|(copy, _)| copy.offset() > 0);
    window.set_files_retry_label(shell.message(if alternate.is_some() {
        "web-file-both"
    } else if has_partial && files.preferences.restart {
        "native-transfer-restart"
    } else if has_partial {
        "files-resume-transfer"
    } else {
        "files-retry-copy"
    }));
    window.set_files_discard_partial_label(shell.message(if !has_partial {
        "shell-cancel"
    } else {
        "files-discard-partial"
    }));
    let retry_visible = files.notice.is_none() && files.entry_change.is_none() && failed.is_some();
    window.set_files_retry_available(retry_visible);
    window.set_files_discard_partial_available(retry_visible);
    let notice = files.notice.or_else(|| {
        failed.map(|(_, error)| {
            if has_partial && *error == Error::Cancelled {
                "files-transfer-paused".into()
            } else {
                error_notice(*error).into()
            }
        })
    });
    let (message, error) = match notice {
        Some(Notice::Message(key)) => (
            shell.message(key),
            !matches!(
                key,
                "files-copy-complete"
                    | "files-copy-cancelled"
                    | "files-transfer-paused"
                    | "files-entry-created"
                    | "files-entry-renamed"
                    | "files-entry-deleted"
                    | "files-entry-refresh"
                    | "files-preview-saved"
                    | "files-preview-saved-refresh"
                    | "files-preview-original-saved"
                    | "files-preview-original-saved-refresh"
            ),
        ),
        Some(Notice::CopyCapacity(available)) => {
            let mut args = FluentArgs::new();
            args.set("count", available as i32);
            (translate("files-copy-queue-capacity", &args), true)
        }
        Some(Notice::BatchDelete {
            deleted,
            total,
            error,
            refresh_failed,
        }) => {
            let mut args = FluentArgs::new();
            args.set("deleted", deleted as i32);
            let key = if let Some(error) = error {
                args.set("total", total as i32);
                args.set("reason", shell.message(error_notice(error)).to_string());
                if refresh_failed {
                    "files-entry-batch-partial-refresh"
                } else {
                    "files-entry-batch-partial"
                }
            } else if refresh_failed {
                "files-entry-batch-refresh"
            } else {
                "files-entry-batch-deleted"
            };
            (translate(key, &args), error.is_some())
        }
        None => (SharedString::default(), false),
    };
    window.set_files_notice_error(error);
    if let Some((copy, _)) = failed.filter(|_| retry_visible) {
        let path = resolve_path(
            Path::new(""),
            alternate.as_ref().unwrap_or(&copy.destination),
        );
        let path = visible_label(&path.to_string_lossy());
        let count = files.interrupted.len();
        let prefix = if count > 1 {
            format!("1/{count} · ")
        } else {
            String::new()
        };
        let separator = if alternate.is_some() { "→" } else { "·" };
        window.set_files_notice(format!("{prefix}{message} {separator} {path}").into());
    } else {
        window.set_files_notice(message);
    }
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
        Error::SourceChanged => "files-transfer-source-changed",
        Error::PermissionDenied => "shell-permission-denied",
        Error::ResourceExhausted => "shell-resource-limit",
        Error::Cancelled => "files-copy-cancelled",
        Error::DeadlineExceeded => "files-timed-out",
        Error::SshHostUnknown => "files-remote-host-unknown",
        Error::SshHostKeyChanged => "files-remote-host-mismatch",
        Error::AuthenticationFailed => "files-remote-auth-failed",
        Error::Unsupported => "files-operation-unsupported",
        _ => "shell-failed",
    }
}

fn run<T: Send + 'static>(
    window: &ShellWindow,
    gui: &Gui,
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
    complete: impl FnOnce(&ShellWindow, &mut Browser, T) + 'static,
) {
    let runtime = {
        let mut shell = gui.borrow_mut();
        shell.files.busy = true;
        shell.files.notice = None;
        window.set_files_busy(true);
        window.set_files_remote_connecting(shell.files.remote.attempt.is_some());
        window.set_files_notice("".into());
        shell.files.runtime.clone()
    };
    let weak = window.as_weak();
    let state = gui.clone();
    if slint::spawn_local(async move {
        let result = runtime.spawn(work).await.unwrap_or(Err(Error::Internal));
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut shell = state.borrow_mut();
        let connecting = shell.files.remote.attempt.take().is_some();
        shell.files.busy = false;
        match result {
            Ok(value) => complete(&window, &mut shell.files, value),
            Err(error) => {
                shell.files.notice = Some(Notice::Message(match (connecting, error) {
                    (true, Error::InvalidInput) => "files-remote-invalid-login",
                    (true, Error::Cancelled) => "files-remote-connect-cancelled",
                    _ => error_notice(error),
                }));
            }
        }
        render(&window, &shell);
        #[cfg(feature = "shell-tests")]
        shell.files.finished.send_modify(|revision| *revision += 1);
        drop(shell);
        start_next_copy(&window, &state);
    })
    .is_err()
    {
        let mut shell = gui.borrow_mut();
        shell.files.remote.attempt = None;
        shell.files.busy = false;
        shell.files.notice = Some(error_notice(Error::Unavailable).into());
        render(window, &shell);
    }
}

async fn read_pane(
    provider: &dyn FileProvider,
    request: RequestContext<'_>,
    path: FilePath,
) -> Result<Pane, Error> {
    let mut reader = provider.open_directory(request, &path).await?;
    let DirectoryPage { entries, has_more } = reader.next_page(request).await?;
    let mut pane = Pane {
        path,
        reader: has_more.then_some(reader),
        ..Default::default()
    };
    pane.entries.append(entries, &mut pane.selection);
    Ok(pane)
}

async fn refresh_folder(
    source: &FileSource,
    directory: &FilePath,
    affected: [bool; 2],
    request: RequestContext<'_>,
) -> [Option<Result<Pane, Error>>; 2] {
    let mut panes = [None, None];
    for (needed, pane) in affected.into_iter().zip(&mut panes) {
        if needed {
            *pane = Some(read_pane(source.provider(), request, directory.clone()).await);
        }
    }
    panes
}

fn browse_request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + BROWSE_TIMEOUT, &|| false)
}

pub(super) fn mount(window: &ShellWindow, gui: &Gui, path: PathBuf) {
    let (owner, runtime, remote) = {
        let shell = gui.borrow();
        if shell.files.browsing_blocked() {
            return;
        }
        (
            shell.owner,
            shell.files.runtime.clone(),
            shell.files.remote.mounted.is_some(),
        )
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
            let left = read_pane(&provider, Shell::request(owner), FilePath::default()).await?;
            let right = if remote {
                None
            } else {
                Some(read_pane(&provider, Shell::request(owner), FilePath::default()).await?)
            };
            Ok(((path, Arc::new(provider)), left, right))
        },
        |window, files, (root, left, right)| {
            files.root = Some(root);
            // The new local root has a different capability. Do not keep
            // retry or rename actions against a root no longer in the UI.
            files.interrupted.clear();
            files.panes[0] = left;
            if let Some(right) = right {
                files.panes[1] = right;
            }
            window.set_files_edit_root(false);
        },
    );
}

fn navigate(window: &ShellWindow, gui: &Gui, side: usize, path: FilePath) {
    let (owner, source) = {
        let shell = gui.borrow();
        if shell.files.browsing_blocked() {
            return;
        }
        let Some(source) = shell.files.source_at(side) else {
            return;
        };
        (shell.owner, source)
    };
    run(
        window,
        gui,
        async move { read_pane(source.provider(), browse_request(owner), path).await },
        move |_, files, pane| {
            files.panes[side] = pane;
        },
    );
}

fn show_files_surface(window: &ShellWindow) {
    if window.get_desktop_tools() {
        window.set_ai_dock_open(false);
        window.set_transfer_dock_open(false);
        window.set_files_dock_open(true);
    } else {
        window.set_page(WINDOW_FILES);
    }
}

#[cfg(all(test, feature = "shell-tests", not(target_os = "android")))]
#[test]
fn profile_files_and_transfers_share_one_dock_without_resetting_ai() {
    i_slint_backend_testing::init_no_event_loop();
    let window = ShellWindow::new().unwrap();
    window.set_page(super::WINDOW_WORKSPACE);
    window.show().unwrap();
    window
        .window()
        .set_size(slint::LogicalSize::new(1440.0, 900.0));
    window.set_ai_draft("pending".into());
    window.set_ai_target("ssh-a".into());
    window.set_ai_dock_open(true);

    show_files_surface(&window);
    assert!(window.get_files_dock_open());
    assert!(!window.get_ai_dock_open());
    assert!(!window.get_transfer_dock_open());
    window.invoke_toggle_transfer_dock();
    assert!(window.get_transfer_dock_open());
    assert!(!window.get_files_dock_open());
    show_files_surface(&window);
    assert!(window.get_files_dock_open());
    assert!(!window.get_transfer_dock_open());
    assert_eq!(window.get_page(), super::WINDOW_WORKSPACE);
    assert_eq!(window.get_ai_draft(), "pending");
    assert_eq!(window.get_ai_target(), "ssh-a");
}

pub(super) fn select_remote(window: &ShellWindow, gui: &Gui, id: ConnectionId) {
    let mut shell = gui.borrow_mut();
    if shell.files.preview.is_some() {
        drop(shell);
        show_files_surface(window);
        return;
    }
    if shell.files.busy {
        return;
    }
    let Some(item) = shell.profiles.iter().find(|item| item.profile.id() == id) else {
        return;
    };
    // Prefill the account field with whatever the saved endpoint already names.
    let username = match item.profile.target() {
        ConnectionTarget::Ssh { username, .. } => username.as_deref().unwrap_or_default(),
        ConnectionTarget::Ftp { username, .. } => username,
        ConnectionTarget::WebDav { username, .. } => username,
        ConnectionTarget::S3 { access_key, .. } => access_key,
        ConnectionTarget::Rdp { username, .. } => username,
        ConnectionTarget::X11 { username, .. } => username.as_deref().unwrap_or_default(),
        ConnectionTarget::LocalShell { .. }
        | ConnectionTarget::Vnc { .. }
        | ConnectionTarget::Spice { .. } => return,
    };
    window.set_files_remote_user(username.to_owned().into());
    shell.files.remote.profile = Some(item.profile.clone());
    shell.files.entry_change = None;
    window.set_files_entry_name(SharedString::default());
    shell.files.notice = None;
    window.set_files_edit_root(false);
    window.set_status(SharedString::default());
    show_files_surface(window);
    render(window, &shell);
}

struct LoginAttempt {
    login: remote::Login,
    owner: Owner,
    keys: Arc<dyn HostKeyStore>,
    shutdown: CancellationToken,
    stop: CancellationToken,
}

fn prepare_login(
    window: &ShellWindow,
    gui: &Gui,
    [user, password, pin]: [&str; 3],
) -> Option<LoginAttempt> {
    let mut shell = gui.borrow_mut();
    if shell.files.browsing_blocked() {
        return None;
    }
    let profile = shell.files.remote.profile.as_ref()?;
    let Ok(login) = remote::Login::new(profile, user, password, pin) else {
        shell.files.notice = Some("files-remote-invalid-login".into());
        render_transfers(window, &shell);
        return None;
    };
    let shutdown = shell.files.shutdown.clone();
    let stop = shutdown.child_token();
    shell.files.remote.attempt = Some(stop.clone());
    Some(LoginAttempt {
        login,
        owner: shell.owner,
        keys: shell.files.remote.keys.clone(),
        shutdown,
        stop,
    })
}

fn open_remote(window: &ShellWindow, gui: &Gui, user: &str, password: &str, pin: &str) {
    let Some(LoginAttempt {
        login,
        owner,
        keys,
        shutdown,
        stop,
    }) = prepare_login(window, gui, [user, password, pin])
    else {
        return;
    };
    run(
        window,
        gui,
        login.open(owner, keys, shutdown, stop),
        |_, files, (remote, pane)| {
            files.disconnect_remote();
            files.remote.profile = None;
            files.remote.mounted = Some(remote);
            files.panes[1] = pane;
        },
    );
}

fn next_page(window: &ShellWindow, gui: &Gui, side: usize) {
    let (owner, mut reader) = {
        let mut shell = gui.borrow_mut();
        if shell.files.browsing_blocked() {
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
                    files.notice = Some(error_notice(error).into());
                    if matches!(error, Error::DeadlineExceeded | Error::ResourceExhausted) {
                        pane.reader = Some(reader);
                    }
                    return;
                }
            };
            pane.entries.append(page.entries, &mut pane.selection);
            pane.reader = page.has_more.then_some(reader);
        },
    );
}

fn enqueue_copy(window: &ShellWindow, gui: &Gui, side: usize) {
    {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked() {
            return;
        }
        let available = files.copy_slots();
        let Some(jobs) = files.copy_jobs(side) else {
            return;
        };
        let mut jobs: Vec<_> = jobs.take(available + 1).collect();
        if jobs.len() > available {
            files.notice = Some(Notice::CopyCapacity(available));
            render_transfers(window, &shell);
            return;
        }

        if files.preferences.keep_both {
            plan_siblings(&files.panes[1 - side], &mut jobs);
        }
        for job in jobs {
            files.queue(job);
        }
        if files.active_copy.is_none() {
            files.notice = None;
        } else {
            if matches!(files.notice, Some(Notice::CopyCapacity(_))) {
                files.notice = None;
            }
            render_transfers(window, &shell);
            render_selection(window, &shell);
        }
    }
    start_next_copy(window, gui);
}

fn start_next_copy(window: &ShellWindow, gui: &Gui) {
    let (mut copy, owner, runtime, cancel) = {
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
            progress: transfer_progress(copy.offset(), copy.size),
            remote: copy.remote().is_some(),
        });
        let runtime = files.runtime.clone();
        render_transfers(window, &shell);
        render_selection(window, &shell);
        (copy, shell.owner, runtime, cancel)
    };

    let (progress, mut bytes) = watch::channel(copy.offset());
    let (total, mut size) = watch::channel(copy.size);
    let mut job = runtime.spawn(async move {
        let stopped = || cancel.is_cancelled();
        let request = RequestContext::new(owner, Instant::now() + COPY_TIMEOUT, &stopped);
        let result = copy.transfer(request, &cancel, progress, total).await;
        let refreshed = if result.is_ok()
            && let Some((side, source, path)) = copy.destination_pane()
        {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                pane = read_pane(source.provider(), browse_request(owner), path.clone()) => {
                    pane.ok().map(|pane| (side, source, path, pane))
                }
            }
        } else {
            None
        };
        (copy, result, refreshed)
    });
    let weak = window.as_weak();
    let gui = gui.clone();
    let _ = slint::spawn_local(async move {
        let mut watching_bytes = true;
        let mut watching_size = true;
        let result = loop {
            tokio::select! {
                result = &mut job => break result,
                change = bytes.changed(), if watching_bytes => watching_bytes = change.is_ok(),
                change = size.changed(), if watching_size => watching_size = change.is_ok(),
            }
            let progress = transfer_progress(*bytes.borrow_and_update(), *size.borrow_and_update());
            if let Some(copy) = &mut gui.borrow_mut().files.active_copy {
                copy.progress = progress;
            }
            if let Some(window) = weak.upgrade() {
                window.set_files_progress(progress);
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
                Ok((copy, _, _))
                    if copy.remote().is_some_and(|remote| {
                        files
                            .remote
                            .mounted
                            .as_ref()
                            .is_none_or(|mounted| !Arc::ptr_eq(&mounted.provider, remote))
                    }) => {}
                Ok((_, Ok(_), refreshed)) => {
                    if let Some((side, source, path, pane)) = refreshed
                        && !files.busy
                        && files.shows_folder(side, &source, &path)
                    {
                        files.panes[side] = pane;
                    }
                    if files.pending_copies.is_empty()
                        && files.interrupted.is_empty()
                        && files.notice.is_none()
                    {
                        files.notice = Some("files-copy-complete".into());
                    }
                }
                Ok((mut copy, Err(error), _)) => {
                    if copy.offset() == 0 || error == Error::Conflict {
                        copy.transfer = None;
                    }
                    let keep_both = error == Error::Conflict
                        && copy.attached_to(files)
                        && copy.alternate_destination().is_some();
                    if keep_both || retryable_copy_error(error) && copy.can_retry(files) {
                        files.interrupted.push_back((copy, error));
                        if matches!(files.notice, Some(Notice::CopyCapacity(_))) {
                            files.notice = None;
                        }
                    } else {
                        files.notice = Some(error_notice(error).into());
                    }
                }
                Err(_) => files.notice = Some(error_notice(Error::Internal).into()),
            }
            render(&window, &shell);
            #[cfg(feature = "shell-tests")]
            shell.files.finished.send_modify(|revision| *revision += 1);
        }
        start_next_copy(&window, &gui);
    });
}

fn transfer_progress(copied: u64, total: Option<NonZeroU64>) -> f32 {
    total.map_or(-1.0, |total| {
        (copied as f64 / total.get() as f64).clamp(0.0, 1.0) as f32
    })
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
    on!(on_transfer_preferences, |window, gui, conflict, retry| {
        if matches!(conflict, 0 | 1) && matches!(retry, 0 | 1) {
            let _ = save_preferences(
                &window,
                gui,
                TransferPreferences {
                    keep_both: conflict == 1,
                    restart: retry == 1,
                },
            );
        }
    });
    on!(on_files_mount, |window, gui, path| {
        mount(&window, gui, PathBuf::from(path.as_str()));
    });
    on!(
        on_files_remote_connect,
        |window, gui, user, password, pin| {
            open_remote(&window, gui, user.as_str(), password.as_str(), pin.as_str());
        }
    );
    on!(
        on_files_scp_transfer,
        |window, gui, upload, user, password, pin, local, remote| {
            scp::enqueue(
                &window,
                gui,
                upload,
                [user.as_str(), password.as_str(), pin.as_str()],
                [local.as_str(), remote.as_str()],
            );
        }
    );
    on!(on_files_preview_request, |window, gui, side| {
        if let Ok(side @ 0..=1) = usize::try_from(side) {
            preview::open(&window, gui, side);
        }
    });
    on!(on_files_preview_close, |window, gui| {
        preview::close(&window, gui);
    });
    on!(on_files_preview_save, |window, gui, name, content| {
        preview::save(&window, gui, Some(name.as_str()), content.as_str());
    });
    on!(on_files_preview_save_original, |window, gui, content| {
        preview::save(&window, gui, None, content.as_str());
    });
    on!(on_files_entry_request, |window, gui, side, action| {
        if let Ok(side @ 0..=1) = usize::try_from(side) {
            entry::request(&window, gui, side, action);
        }
    });
    on!(on_files_entry_confirm, |window, gui, name| {
        entry::confirm(&window, gui, name.as_str());
    });
    on!(on_files_entry_cancel, |window, gui| {
        entry::cancel(&window, gui);
    });
    on!(on_files_remote_cancel, |window, gui| {
        let mut shell = gui.borrow_mut();
        if let Some(attempt) = &shell.files.remote.attempt {
            attempt.cancel();
        } else {
            shell.files.remote.profile = None;
            shell.files.notice = None;
            render(&window, &shell);
        }
    });
    on!(on_files_remote_disconnect, |window, gui| {
        {
            let mut shell = gui.borrow_mut();
            if shell.files.browsing_blocked() || shell.files.remote.mounted.is_none() {
                return;
            }
            shell.files.disconnect_remote();
            shell.files.notice = None;
            render(&window, &shell);
        }
        navigate(&window, gui, 1, FilePath::default());
    });
    on!(on_files_filter, |window, gui, side, query, order| {
        let Ok(side @ 0..=1) = usize::try_from(side) else {
            return;
        };
        let mut shell = gui.borrow_mut();
        if !shell.files.browsing_blocked() && (0..=2).contains(&order) {
            let pane = &mut shell.files.panes[side];
            pane.entries
                .filter(query.as_str(), order, &mut pane.selection);
        }
        render_listing(&window, &shell.files, side);
        render_selection(&window, &shell);
    });
    on!(on_files_select, |window, gui, side, row| {
        let (Ok(side @ 0..=1), Ok(row)) = (usize::try_from(side), usize::try_from(row)) else {
            return;
        };
        let mut shell = gui.borrow_mut();
        if shell.files.browsing_blocked() || row >= shell.files.panes[side].entries.len() {
            return;
        }
        shell.files.panes[side].selection.select(row);
        render_selection(&window, &shell);
    });
    on!(
        on_files_change_selection,
        |window, gui, side, row, action| {
            let Ok(side @ 0..=1) = usize::try_from(side) else {
                return;
            };
            let mut shell = gui.borrow_mut();
            if shell.files.browsing_blocked() {
                return;
            }
            let pane = &mut shell.files.panes[side];
            pane.selection.change(action, row, pane.entries.len());
            render_selection(&window, &shell);
        }
    );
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
    on!(on_transfer_action, |window, gui, ticket, review| {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked() {
            return;
        }
        if review {
            let Some(index) = files
                .interrupted
                .iter()
                .position(|(job, _)| job.ticket == ticket)
            else {
                return;
            };
            files.interrupted.rotate_left(index);
            files.notice = None;
        } else {
            let Some(index) = files
                .pending_copies
                .iter()
                .position(|job| job.ticket == ticket)
            else {
                return;
            };
            files.pending_copies.remove(index);
            if matches!(files.notice, Some(Notice::CopyCapacity(_))) {
                files.notice = None;
            }
        }
        render_transfers(&window, &shell);
        render_selection(&window, &shell);
    });
    on!(on_files_retry, |window, gui| {
        {
            let mut shell = gui.borrow_mut();
            let files = &mut shell.files;
            if files.browsing_blocked() || files.notice.is_some() {
                return;
            }
            let Some((mut copy, error)) = files.interrupted.pop_front() else {
                return;
            };
            if !copy.can_retry(files) {
                render_transfers(&window, &shell);
                render_selection(&window, &shell);
                return;
            }
            if error == Error::Conflict {
                let Some(destination) = copy.alternate_destination() else {
                    return;
                };
                copy.destination = destination;
            } else if files.preferences.restart {
                copy.transfer = None;
            }
            files.queue(copy);
            files.notice = None;
            render_transfers(&window, &shell);
            render_selection(&window, &shell);
        }
        start_next_copy(&window, gui);
    });
    on!(on_files_discard_partial, |window, gui| {
        let mut shell = gui.borrow_mut();
        let files = &mut shell.files;
        if files.browsing_blocked() || files.notice.is_some() {
            return;
        }
        files.interrupted.pop_front();
        render_transfers(&window, &shell);
        render_selection(&window, &shell);
    });
    on!(on_files_clear_queue, |window, gui| {
        let mut shell = gui.borrow_mut();
        shell.files.pending_copies.clear();
        if matches!(shell.files.notice, Some(Notice::CopyCapacity(_))) {
            shell.files.notice = None;
        }
        render_transfers(&window, &shell);
        render_selection(&window, &shell);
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
pub(super) async fn applied(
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

#[cfg(feature = "shell-tests")]
pub(super) async fn smoke(
    window: &ShellWindow,
    gui: &Gui,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, num::NonZeroU32};

    use slint::Model;

    use crate::domain::{CapabilityFuture, files::MAX_READ_BYTES};

    struct InterruptedSource<T>(T);

    impl<T: FileReader> FileReader for InterruptedSource<T> {
        fn size(&self) -> Option<u64> {
            self.0.size()
        }

        fn read_range<'a>(
            &'a mut self,
            request: RequestContext<'a>,
            offset: u64,
            limit: NonZeroU32,
        ) -> CapabilityFuture<'a, Vec<u8>> {
            if offset == 0 {
                self.0.read_range(request, offset, limit)
            } else {
                Box::pin(async { Err(Error::Cancelled) })
            }
        }
    }

    preview_smoke::run(window, gui).await?;
    batch_smoke::run(window, gui).await?;
    large_smoke::run(window, gui).await?;

    let fixture = tempfile::tempdir()?;
    fs::create_dir(fixture.path().join("source"))?;
    fs::create_dir(fixture.path().join("destination"))?;
    let payload = b"file-workspace smoke";
    fs::write(fixture.path().join("source/sample.txt"), payload)?;
    for index in 1..140 {
        fs::write(fixture.path().join(format!("source/file-{index}")), [])?;
    }
    let resumed = vec![42_u8; MAX_READ_BYTES as usize + 17];
    fs::write(fixture.path().join("source/file-4"), &resumed)?;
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
    window.invoke_files_select(0, 0);
    let first_name = window.get_files_left_rows().row_data(0).unwrap().name;
    window.invoke_files_more(0);
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_rows().row_count(), 140);
    assert_eq!(
        window.get_files_left_rows().row_data(0).unwrap().name,
        first_name
    );
    assert_eq!(window.get_files_left_selection().row_data(0), Some(true));
    assert_eq!(window.get_files_left_selection_count(), 1);

    let file_row = |name| {
        window
            .get_files_left_rows()
            .iter()
            .position(|row| row.name == name)
            .expect("fixture file") as i32
    };
    window.invoke_files_select(0, file_row("sample.txt"));
    assert!(window.get_files_left_copy_available());
    window.invoke_files_copy(0);
    assert!(window.get_files_copying());
    assert!(!window.get_files_busy());
    window.invoke_files_entry_request(0, 1);
    assert_eq!(window.get_files_entry_action(), 0);

    window.invoke_files_select(0, file_row("file-1"));
    for _ in 0..=MAX_PENDING_COPIES {
        window.invoke_files_copy(0);
    }
    assert_eq!(window.get_transfer_rows().row_count(), MAX_PENDING_COPIES);
    let row = window.get_transfer_rows().row_data(1).unwrap();
    assert!(!row.review && row.path.contains("file-1"));
    window.invoke_transfer_action(row.ticket, true);
    assert_eq!(window.get_transfer_rows().row_count(), MAX_PENDING_COPIES);
    window.invoke_transfer_action(row.ticket, false);
    window.invoke_transfer_action(row.ticket, false);
    assert_eq!(
        window.get_transfer_rows().row_count(),
        MAX_PENDING_COPIES - 1
    );
    assert!(window.get_files_left_copy_available());
    window.invoke_files_copy(0);
    assert_eq!(gui.borrow().files.pending_copies.len(), MAX_PENDING_COPIES);
    assert!(!window.get_files_left_copy_available());
    assert!(!window.get_files_queue_label().is_empty());
    window.invoke_files_clear_queue();
    assert!(window.get_files_queue_label().is_empty());
    assert!(window.get_files_copying());
    assert!(window.get_files_left_copy_available());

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
        let copy = files.copy_jobs(0).unwrap().next().unwrap();
        files.interrupted.push_back((copy, Error::Cancelled));
        files.notice = None;
        render_transfers(window, &shell);
    }
    assert!(window.get_files_retry_available());
    window.invoke_files_retry();
    applied(&mut finished).await?;
    assert!(fixture.path().join("destination/file-2").is_file());
    assert!(!window.get_files_retry_available());

    window.invoke_files_select(0, file_row("file-4"));
    let (runtime, owner, mut copy) = {
        let shell = gui.borrow();
        let copy = shell.files.copy_jobs(0).unwrap().next().unwrap();
        (shell.files.runtime.clone(), shell.owner, copy)
    };
    let staged = runtime
        .spawn(async move {
            let CopyRoute::Panes {
                from: FileSource::Local(files),
                ..
            } = &copy.route
            else {
                return Err(Error::Internal);
            };
            let request = browse_request(owner);
            let reader = files.open_read(request, &copy.source).await?;
            let size = reader.size().ok_or(Error::Internal)?;
            let mut transfer = files
                .start_transfer(request, &copy.destination, size)
                .await?;
            let result = transfer
                .receive(
                    request,
                    &mut InterruptedSource(reader),
                    &CancellationToken::new(),
                    watch::channel(0).0,
                )
                .await;
            assert_eq!(result, Err(Error::Cancelled));
            assert_eq!(transfer.offset(), u64::from(MAX_READ_BYTES));
            copy.transfer = Some(StagedTransfer::Local(transfer));
            Ok(copy)
        })
        .await??;
    assert!(!fixture.path().join("destination/file-4").exists());
    {
        let mut shell = gui.borrow_mut();
        shell
            .files
            .interrupted
            .push_back((staged, Error::Cancelled));
        shell.files.notice = None;
        render_transfers(window, &shell);
    }
    assert!(window.get_files_retry_available());
    assert!(window.get_files_discard_partial_available());
    save_preferences(
        window,
        gui,
        TransferPreferences {
            keep_both: false,
            restart: true,
        },
    )
    .ok_or("unable to select restart")?
    .await;
    assert_eq!(
        window.get_files_retry_label(),
        gui.borrow().message("native-transfer-restart")
    );
    assert_eq!(window.get_retry_index(), 1);
    // Changing the setting does not discard the existing partial.
    save_preferences(window, gui, TransferPreferences::default())
        .ok_or("unable to select resume")?
        .await;
    assert_eq!(
        window.get_files_retry_label(),
        gui.borrow().message("files-resume-transfer")
    );
    window.invoke_files_retry();
    assert!(window.get_files_progress() > 0.5);
    applied(&mut finished).await?;
    assert_eq!(
        fs::read(fixture.path().join("destination/file-4"))?,
        resumed
    );
    assert!(!window.get_files_discard_partial_available());

    // Two different conflicts must survive the later success, even if the
    // dock is closed. Reviewing one cannot discard or retry the other.
    window.invoke_files_select(0, file_row("sample.txt"));
    window.invoke_files_copy(0);
    window.invoke_files_select(0, file_row("file-1"));
    window.invoke_files_copy(0);
    window.invoke_files_select(0, file_row("file-3"));
    window.invoke_files_copy(0);
    while window.get_files_copying() {
        applied(&mut finished).await?;
    }
    assert!(fixture.path().join("destination/file-3").is_file());
    assert_eq!(window.get_transfer_rows().row_count(), 2);
    assert_eq!(gui.borrow().files.copy_slots(), MAX_PENDING_COPIES - 1);
    let conflict = window.get_transfer_rows().row_data(1).unwrap();
    assert!(conflict.review && conflict.path.contains("file-1"));
    window.invoke_files_clear_queue();
    window.invoke_transfer_action(conflict.ticket, true);
    assert!(window.get_files_notice().contains("file-1 (2)"));
    window.invoke_files_discard_partial();
    window.invoke_transfer_action(conflict.ticket, true);
    assert!(!fixture.path().join("destination/file-1 (2)").exists());
    assert_eq!(window.get_transfer_rows().row_count(), 1);
    assert!(window.get_files_notice().contains("sample (2).txt"));
    assert!(window.get_files_notice_error());
    assert!(window.get_files_retry_available());
    assert_eq!(
        window.get_files_retry_label(),
        gui.borrow().message("web-file-both")
    );
    // A competing creator wins the proposed name after the notice appears.
    fs::write(fixture.path().join("destination/sample (2).txt"), b"other")?;
    window.invoke_files_retry();
    applied(&mut finished).await?;
    assert!(window.get_files_notice().contains("sample (3).txt"));
    window.invoke_files_retry();
    applied(&mut finished).await?;
    assert_eq!(
        fs::read(fixture.path().join("destination/sample (2).txt"))?,
        b"other"
    );
    assert_eq!(
        fs::read(fixture.path().join("destination/sample (3).txt"))?,
        payload
    );
    assert!(!window.get_files_retry_available());
    assert_eq!(
        fs::read(fixture.path().join("destination/sample.txt"))?,
        payload
    );
    assert_eq!(window.get_transfer_rows().row_count(), 0);
    assert_eq!(gui.borrow().files.copy_slots(), MAX_PENDING_COPIES + 1);
    let auto = TransferPreferences {
        keep_both: true,
        restart: false,
    };
    save_preferences(window, gui, auto)
        .ok_or("unable to select automatic numbering")?
        .await;
    assert_eq!(window.get_conflict_index(), 1);
    // Hidden rows still reserve their names, including a competing creator.
    window.invoke_files_filter(1, "no such file".into(), 0);
    assert_eq!(window.get_files_right_rows().row_count(), 0);
    window.invoke_files_select(0, file_row("sample.txt"));
    window.invoke_files_copy(0);
    applied(&mut finished).await?;
    assert_eq!(
        fs::read(fixture.path().join("destination/sample (4).txt"))?,
        payload
    );
    assert_eq!(
        fs::read(fixture.path().join("destination/sample (2).txt"))?,
        b"other"
    );
    assert!(gui.borrow().files.interrupted.is_empty());
    save_preferences(window, gui, TransferPreferences::default())
        .ok_or("unable to restore copy settings")?
        .await;
    entry::smoke(window, fixture.path(), &mut finished).await?;

    let profile_id = ConnectionId::new(100)?;
    let (app, owner) = {
        let shell = gui.borrow();
        (shell.app.clone(), shell.owner)
    };
    let profile = crate::domain::ConnectionProfile::new(
        profile_id,
        "SFTP fixture".into(),
        ConnectionTarget::Ssh {
            host: "127.0.0.1".into(),
            port: std::num::NonZeroU16::new(22).unwrap(),
            username: Some("fixture".into()),
        },
        None,
    )?;
    app.save_connection(Shell::request(owner), profile).await?;
    let profiles = app.list_connections(Shell::request(owner)).await?;
    let index = profiles
        .iter()
        .position(|item| item.profile.id() == profile_id)
        .unwrap();
    {
        let mut shell = gui.borrow_mut();
        shell.profiles = profiles;
        shell.render(window);
    }
    assert!(window.get_connections().row_data(index).unwrap().files);
    window.invoke_connection_requested(index as i32, 1);
    assert_eq!(window.get_page(), WINDOW_FILES);
    assert!(window.get_files_remote_open());
    assert_eq!(window.get_files_remote_user(), "fixture");

    let activate = |key| {
        let label = gui.borrow().message(key);
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(window, label.as_str())
            .next()
            .expect("SSH Files mode action")
            .invoke_accessible_default_action();
    };
    activate("files-scp-open");
    let remote_path = gui.borrow().message("files-scp-remote-path");
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            remote_path.as_str()
        )
        .next()
        .is_some()
    );
    window.invoke_files_scp_transfer(
        false,
        "fixture".into(),
        "fixture-password".into(),
        SharedString::default(),
        "../outside.txt".into(),
        "remote.txt".into(),
    );
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-scp-invalid-path")
    );
    assert!(!window.get_files_copying());
    window.invoke_files_scp_transfer(
        true,
        "fixture".into(),
        "fixture-password".into(),
        SharedString::default(),
        "source/sample.txt".into(),
        "remote.txt".into(),
    );
    applied(&mut finished).await?;
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-remote-host-unknown")
    );
    assert!(!window.get_files_copying());
    activate("files-sftp-browse");

    window.invoke_files_remote_connect(
        "fixture".into(),
        "fixture-password".into(),
        "invalid pin".into(),
    );
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-remote-invalid-login")
    );
    window.invoke_files_remote_connect(
        "fixture".into(),
        "fixture-password".into(),
        SharedString::default(),
    );
    applied(&mut finished).await?;
    assert!(window.get_files_remote_peer().is_empty());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-remote-host-unknown")
    );
    window.invoke_files_remote_cancel();
    assert!(!window.get_files_remote_open());
    assert!(window.get_files_local_mounted());

    window.set_page(super::WINDOW_WORKSPACE);
    Ok(())
}
