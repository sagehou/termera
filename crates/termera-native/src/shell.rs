// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::RefCell,
    error::Error as StdError,
    num::NonZeroU16,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(not(target_os = "android"))]
use std::path::PathBuf;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use termera_i18n::{
    FluentArgs, Translations, language_label, resolve_language, supported_languages,
};
use termera_settings::{
    AppearanceSettings, BuiltinTerminalTheme, Rgb, SettingsDocument, TerminalTheme, UiTheme,
};
use termera_storage::{SqliteStore, TerminalPreferences};

#[cfg(not(feature = "terminal"))]
use crate::domain::{CapabilityFuture, SessionProvider, SessionStart};

#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
use crate::connector::TerminalConnector;
#[cfg(feature = "terminal")]
use crate::domain::HostKeyStore;
#[cfg(feature = "terminal")]
use crate::terminal::{Terminals, visible_text};
use crate::{
    Application, AvailableConnection,
    domain::{
        Capability, ConnectionId, ConnectionOrganization, ConnectionProfile, ConnectionTarget,
        Error, LocalShellKind, LocalePreference, Owner, RequestContext, Session, SessionId,
        SessionState, Store, TenantId, UserId,
    },
    workspace::{SplitDirection, Workspace},
};

#[cfg(target_os = "android")]
#[path = "android_files.rs"]
mod android_files;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[path = "files_view.rs"]
mod files_view;
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub(crate) use files_view::remote::Login;
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[path = "zmodem.rs"]
mod zmodem;
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
use crate::domain::files::FilePath;
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
use termera_terminal::zmodem::{ZmodemFile, ZmodemStatus};
#[cfg(feature = "terminal")]
use termera_terminal::{
    TerminalInput,
    ghostty::{MouseButton, MouseButtonEvent},
};
#[cfg(feature = "terminal")]
use tokio_util::sync::CancellationToken;

#[cfg(all(
    feature = "shell-tests",
    feature = "terminal",
    not(target_os = "android")
))]
#[path = "visual_smoke.rs"]
mod visual_smoke;

#[cfg(not(target_os = "android"))]
#[path = "ai_dock.rs"]
mod ai_dock;

#[cfg(all(windows, feature = "terminal"))]
#[path = "monitor.rs"]
mod monitor;

#[cfg(feature = "terminal")]
#[path = "trust.rs"]
mod trust;

slint::include_modules!();
#[cfg(all(test, feature = "shell-tests", not(target_os = "android")))]
#[path = "phone_tests.rs"]
mod phone_tests;

#[cfg(feature = "terminal")]
struct SshPrompt {
    retry: Option<(u32, SessionId)>,
    #[cfg(target_os = "android")]
    files: bool,
    profile: ConnectionProfile,
    stop: CancellationToken,
    offered: Option<(crate::domain::SshFingerprint, bool)>,
}

#[cfg(feature = "terminal")]
impl SshPrompt {
    fn reviewed_key(
        &self,
        fingerprint: &str,
        unknown: bool,
    ) -> Result<crate::domain::SshFingerprint, Error> {
        let (key, first_use) = self.offered.ok_or(Error::Conflict)?;
        if self.stop.is_cancelled()
            || unknown != first_use
            || termera_protocols::ssh::format_fingerprint(key) != fingerprint
        {
            return Err(Error::Conflict);
        }
        Ok(key)
    }
}

#[cfg(not(feature = "terminal"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(feature = "terminal"))]
struct PreviewSessions {
    enabled: bool,
    last_session: AtomicU64,
}

#[cfg(not(feature = "terminal"))]
impl SessionProvider for PreviewSessions {
    fn capabilities(&self, _: &ConnectionTarget) -> &[Capability] {
        if self.enabled {
            &[Capability::Terminal]
        } else {
            &[]
        }
    }

    fn start<'a>(
        &'a self,
        request: RequestContext<'a>,
        _: ConnectionProfile,
        _: Capability,
    ) -> CapabilityFuture<'a, SessionStart> {
        Box::pin(async move {
            request.check()?;
            if !self.enabled {
                return Err(Error::Unsupported);
            }
            let id = self
                .last_session
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |number| {
                    number.checked_add(1)
                })
                .map_err(|_| Error::ResourceExhausted)?
                + 1;
            Ok(SessionStart {
                id: SessionId::new(u128::from(id))?,
                state: SessionState::Active,
            })
        })
    }
}

const WINDOW_WORKSPACE: i32 = 1;
const WINDOW_FILES: i32 = 4;
type Gui = Rc<RefCell<Shell>>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum RunMode {
    Normal,
    Smoke,
    /// Constructed only by the visual acceptance entry point.
    #[cfg_attr(
        not(all(
            feature = "shell-tests",
            feature = "terminal",
            not(target_os = "android")
        )),
        allow(dead_code)
    )]
    Visual,
}

struct Shell {
    app: Application,
    store: Arc<SqliteStore>,
    owner: Owner,
    settings: SettingsDocument,
    display: TerminalPreferences,
    preferred_languages: Box<dyn Fn() -> Vec<String>>,
    preference: LocalePreference,
    text: Translations,
    profiles: Vec<AvailableConnection>,
    recent: Vec<ConnectionId>,
    workspace: Workspace,
    #[cfg(not(target_os = "android"))]
    ai: ai_dock::Workbench,
    split: Option<SplitDirection>,
    confirmation: Option<SessionId>,
    commands: Vec<Command>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    files: files_view::Browser,
    #[cfg(target_os = "android")]
    files: android_files::Browser,
    #[cfg(feature = "terminal")]
    terminals: Terminals,
    #[cfg(feature = "terminal")]
    ssh_prompt: Option<SshPrompt>,
    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    zmodem: Option<ZmodemTransfer>,
}

/// One armed ZMODEM transfer for a session in the current workspace.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
struct ZmodemTransfer {
    session: SessionId,
    direction: ZmodemDirection,
    cancel: CancellationToken,
    status: tokio::sync::watch::Receiver<ZmodemStatus>,
    name: Option<String>,
    files: u32,
}

#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[derive(Clone, Copy, Eq, PartialEq)]
enum ZmodemDirection {
    Receive,
    Send,
}

enum Command {
    Page(i32),
    Open(ConnectionId, Capability),
    Session(SessionId),
    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    Zmodem(SessionId),
    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    ZmodemSend(SessionId, Vec<(String, FilePath)>),
    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    ZmodemCancel,
}

impl Shell {
    fn request(owner: Owner) -> RequestContext<'static> {
        RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false)
    }

    fn message(&self, key: &str) -> SharedString {
        self.text
            .message(key, None)
            .expect("embedded translations")
            .into()
    }

    fn profile_name(&self, id: ConnectionId) -> SharedString {
        self.profiles
            .iter()
            .find(|item| item.profile.id() == id)
            .map_or_else(|| id.to_string().into(), |item| item.profile.name().into())
    }

    fn session_name(&self, id: SessionId) -> SharedString {
        self.workspace
            .sessions()
            .find(|(session, _)| session.id == id)
            .map_or_else(
                || id.to_string().into(),
                |(session, _)| self.profile_name(session.connection_id),
            )
    }

    fn report(&self, window: &ShellWindow, error: Error) {
        let key = match error {
            Error::PermissionDenied => "shell-permission-denied",
            Error::ResourceExhausted => "shell-resource-limit",
            Error::AuthenticationFailed => "shell-ssh-auth-failed",
            Error::SshHostUnknown => "shell-ssh-host-unknown",
            Error::SshHostKeyChanged => "shell-ssh-fingerprint-changed",
            Error::Cancelled => "shell-ssh-connect-cancelled",
            _ => "shell-failed",
        };
        window.set_status(self.message(key));
    }

    fn render(&self, window: &ShellWindow) {
        let message = |key| self.message(key);
        #[cfg(target_os = "windows")]
        window.set_interface_font_family(windows_interface_font(self.text.language()).into());
        window.set_ai_labels(AiStrings {
            title: message("native-ai-title"),
            new_chat: message("web-ai-new"),
            close_chat: message("web-ai-close"),
            confirm: message("web-ai-confirm"),
            cancel: message("shell-cancel"),
            close: message("native-ai-hide"),
            jump: message("native-ai-jump"),
            stage: message("web-ai-draft"),
            draft: message("native-command-draft"),
            copy: message("native-command-copy"),
            discard: message("files-preview-discard"),
            user: message("web-ai-you"),
            history: message("native-ai-history"),
            rebind: message("native-ai-rebind"),
            reset_chat: message("native-ai-reset-chat"),
            confirm_rebind: message("native-ai-confirm-rebind"),
            attach: message("native-ai-attach"),
            detach: message("native-ai-detach"),
            review: message("native-ai-review"),
            share: message("native-ai-share"),
            privacy: message("native-ai-privacy"),
            prompt: message("web-ai-prompt"),
            send: message("terminal-send"),
            stop: message("web-ai-stop"),
            model: message("native-ai-model"),
            gateway: message("native-ai-gateway"),
            address: message("native-ai-address"),
            names: message("native-ai-names"),
            apply: message("native-ai-apply"),
            applied: message("native-ai-applied"),
            invalid: message("native-ai-invalid"),
            locked: message("native-ai-locked"),
            protocol: message("native-ai-protocol"),
            local: message("native-ai-local"),
            key: message("native-ai-key"),
            save: message("native-ai-save"),
            load: message("native-ai-load"),
            forget: message("native-ai-forget"),
            remove: message("native-ai-remove"),
            using_vault: message("native-ai-using-vault"),
            removed: message("native-ai-removed"),
            unavailable: message("native-ai-unavailable"),
            missing: message("native-ai-missing"),
            working: message("native-ai-working"),
        });
        window.set_text(ShellStrings {
            commands: message("shell-commands"),
            search_commands: message("shell-search-commands"),
            no_commands: message("shell-no-commands"),
            connections: message("shell-connections"),
            hosts: message("shell-hosts"),
            find_hosts: message("shell-find-hosts"),
            operations_workspace: message("shell-operations-workspace"),
            local_workspace: message("shell-local-workspace"),
            workspace: message("shell-workspace"),
            activity: message("shell-activity"),
            settings: message("settings-title"),
            active: message("shell-active"),
            inactive: message("shell-inactive"),
            saved_connections: message("shell-saved-connections"),
            all_connections: message("shell-all-connections"),
            recent_connections: message("shell-recent-connections"),
            new_tab: message("shell-new-tab"),
            group: message("shell-group"),
            tags: message("shell-tags"),
            ungrouped: message("shell-ungrouped"),
            un_grouped_placeholder: message("shell-group-placeholder"),
            tags_hint: message("shell-tags-hint"),
            files_open_full: message("shell-files-open-full"),
            local_shell: message("shell-local-shell"),
            address_column: message("shell-address-column"),
            favorite: message("shell-favorite"),
            unfavorite: message("shell-unfavorite"),
            copy_address: message("shell-copy-address"),
            edit_connection: message("shell-edit-connection"),
            delete_connection: message("shell-delete-connection"),
            connection_menu_unavailable: message("shell-connection-menu-unavailable"),
            required_field: message("shell-required-field"),
            connection_saved: message("shell-connection-saved"),
            connection_deleted: message("shell-connection-deleted"),
            favorite_saved: message("shell-favorite-saved"),
            address_copied: message("shell-address-copied"),
            search_connections: message("shell-search-connections"),
            protocol: message("shell-protocol"),
            general: message("shell-general"),
            appearance: message("shell-appearance"),
            theme: message("shell-theme"),
            terminal_settings: message("web-settings-terminal"),
            terminal_font: message("web-terminal-font"),
            terminal_history: message("native-history-new"),
            cursor_shape: message("web-terminal-cursor-style"),
            cursor_blink: message("web-terminal-cursor-blink"),
            terminal_reset: message("native-display-reset"),
            terminal_palette: message("web-terminal-palette"),
            diagnostics: message("native-diagnostics"),
            copy_diagnostics: message("native-copy-diagnostics"),
            trusted_hosts: message("native-trust-title"),
            trust_empty: message("native-trust-empty"),
            trust_remove: message("native-trust-remove"),
            trust_review: message("native-trust-review"),
            trust_conflict: message("native-trust-conflict"),
            trust_failed: message("shell-failed"),
            trust_refresh: message("files-refresh"),
            no_connections: message("shell-no-connections"),
            no_matching_connections: message("workspace-no-matches"),
            clear_connection_filters: message("workspace-clear-search"),
            back_to_connections: message("workspace-back-connections"),
            session_actions: message("workspace-session-actions"),
            monitor_start: message("native-monitor-start"),
            monitor_stop: message("native-monitor-stop"),
            monitor_memory: message("native-monitor-memory"),
            monitor_network: message("native-monitor-network"),
            monitor_denied: message("shell-permission-denied"),
            monitor_unavailable: message("native-monitor-unavailable"),
            transfer_title: message("web-transfer-title"),
            transfer_empty: message("web-transfer-empty"),
            ai_title: message("native-ai-title"),
            no_panes: message("shell-no-panes"),
            no_activity: message("shell-no-activity"),
            create_connection: message("shell-create-connection"),
            open_connection: message("shell-open-connection"),
            open_terminal: message("shell-open-terminal"),
            open_files: message("shell-open-files"),
            open_desktop: message("shell-open-desktop"),
            split_right: message("shell-split-right"),
            split_below: message("shell-split-below"),
            close_pane: message("shell-close-pane"),
            close_tab: message("shell-close-tab"),
            reattach: message("shell-reattach"),
            end_session: message("shell-end-session"),
            cancel: message("shell-cancel"),
            cancel_connection: message("workspace-cancel-connection"),
            reconnect_terminal: message("workspace-reopen-host"),
            save: message("shell-save"),
            name: message("shell-name"),
            host: message("shell-host"),
            port: message("shell-port"),
            username: message("shell-username"),
            server_url: message("shell-server-url"),
            endpoint: message("shell-endpoint"),
            region: message("shell-region"),
            bucket: message("shell-bucket"),
            prefix: message("shell-prefix"),
            access_key: message("shell-access-key"),
            insecure_ftp: message("shell-insecure-ftp"),
            language: message("language-label"),
            fallback_language: message("language-fallback"),
            legal: message("shell-legal"),
            license_text: message("shell-license-text"),
            about_copyright: message("shell-copyright"),
            about_warranty: message("shell-warranty"),
            connecting: message("shell-working"),
            working: message("shell-working"),
            capture_terminal: message("shell-terminal-capture"),
            release_terminal: message("shell-terminal-release"),
            terminal_input: message("shell-terminal-input"),
            terminal_select: message("shell-terminal-select"),
            terminal_find: message("shell-terminal-find"),
            terminal_more_keys: message("terminal-more-keys"),
            terminal_paste: message("terminal-paste"),
            terminal_broadcast: message("shell-terminal-broadcast"),
            terminal_open_link: message("shell-terminal-open-link"),
            ssh_login: message("shell-ssh-login"),
            ssh_login_account: message("shell-ssh-account"),
            ssh_login_endpoint: message("shell-endpoint"),
            ssh_login_password: message("shell-ssh-password"),
            ssh_login_connect: message("shell-ssh-connect"),
            ssh_trust_connect: message("shell-ssh-trust-connect"),
            ssh_fingerprint: message("shell-ssh-fingerprint"),
            ssh_fingerprint_info: message("shell-ssh-fingerprint-info"),
            ssh_fingerprint_observed: message("shell-ssh-fingerprint-observed"),
            ssh_fingerprint_changed: message("shell-ssh-fingerprint-changed"),
            ssh_host_unknown: message("shell-ssh-host-unknown"),
            ssh_login_unknown_title: message("shell-ssh-login-unknown-title"),
            ssh_auth_failed: message("shell-ssh-auth-failed"),
            ssh_connect_cancelled: message("shell-ssh-connect-cancelled"),
        });
        let mut choices = vec![message("language-system-default")];
        choices.extend(supported_languages().map(|tag| language_label(tag).unwrap_or(tag).into()));
        let language_index = match self.preference.tag() {
            None => 0,
            Some(_) => {
                let resolved = resolve_language(&self.preference, std::iter::empty::<&str>());
                supported_languages()
                    .position(|candidate| candidate == resolved)
                    .and_then(|index| i32::try_from(index).ok())
                    .map_or(0, |index| index + 1)
            }
        };
        window.set_fallback_labels(model(choices[1..].iter().cloned()));
        window.set_selected_fallback(fallback_index(&self.text));
        window.set_language_labels(model(choices));
        window.set_selected_language(language_index);
        self.render_palette(window);
        self.render_display(window);
        let mut group_labels = vec![message("shell-all-groups")];
        let mut groups: Vec<String> = self
            .profiles
            .iter()
            .filter_map(|item| item.profile.organization().group().map(str::to_owned))
            .collect();
        groups.sort_by_key(|group| group.to_lowercase());
        groups.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        group_labels.extend(groups.into_iter().map(Into::into));
        window.set_group_labels(model(group_labels));
        window.set_cursor_options(model([
            message("web-cursor-underline"),
            message("web-cursor-bar"),
            message("web-cursor-block"),
        ]));
        window.set_theme_labels(model([
            message("shell-theme-system"),
            message("shell-theme-light"),
            message("shell-theme-dark"),
            message("shell-theme-high-contrast"),
        ]));
        // Only shells this host can actually start are offered; the label
        // order is the same order `shell_choice` reads back.
        window.set_shell_labels(model(
            local_shell_kinds()
                .into_iter()
                .map(|kind| match kind {
                    LocalShellKind::Default => message("shell-shell-default"),
                    LocalShellKind::Bash => "bash".into(),
                    LocalShellKind::PowerShell => "PowerShell".into(),
                    LocalShellKind::Cmd => "cmd".into(),
                })
                .collect::<Vec<_>>(),
        ));
        window
            .set_connections(self.connection_model(window, window.get_connection_query().as_str()));
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        files_view::render(window, self);
        #[cfg(target_os = "android")]
        android_files::render(window, self);
        self.render_workspace(window);
    }

    fn connection_model(&self, window: &ShellWindow, query: &str) -> ModelRc<ConnectionRow> {
        let query = query.trim().to_lowercase();
        let filter = window.get_connection_filter();
        let group = window.get_group_filter().to_string();
        let group = group.trim().to_lowercase();
        model(
            self.profiles
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let (endpoint, protocol): (SharedString, SharedString) = match item
                        .profile
                        .target()
                    {
                        ConnectionTarget::LocalShell { shell } => {
                            // The name column already says "Local shell", so
                            // the address column carries only the program.
                            let label = match shell.resolved() {
                                LocalShellKind::Bash => "bash".into(),
                                LocalShellKind::PowerShell => "PowerShell".into(),
                                LocalShellKind::Cmd => "cmd".into(),
                                LocalShellKind::Default => self.message("shell-local-shell"),
                            };
                            (label, "LOCAL".into())
                        }
                        ConnectionTarget::Ssh { host, port, .. } => {
                            let endpoint = if port.get() == 22 {
                                host.clone()
                            } else {
                                ssh_address(host, *port)
                            };
                            (endpoint.into(), "SSH".into())
                        }
                        ConnectionTarget::Vnc { host, .. } => (host.as_str().into(), "VNC".into()),
                        ConnectionTarget::Rdp { host, .. } => (host.as_str().into(), "RDP".into()),
                        ConnectionTarget::Spice { host, .. } => {
                            (host.as_str().into(), "SPICE".into())
                        }
                        ConnectionTarget::X11 { host, .. } => (host.as_str().into(), "X11".into()),
                        ConnectionTarget::Ftp {
                            host,
                            port,
                            explicit_tls,
                            ..
                        } => {
                            let scheme = if *explicit_tls { "ftps" } else { "ftp" };
                            let protocol = if *explicit_tls { "FTPS" } else { "FTP" };
                            (format!("{scheme}://{host}:{port}").into(), protocol.into())
                        }
                        ConnectionTarget::WebDav { url, .. } => {
                            (url.as_str().into(), "WebDAV".into())
                        }
                        ConnectionTarget::S3 { region, bucket, .. } => {
                            (format!("s3://{bucket} · {region}").into(), "S3".into())
                        }
                    };
                    let account: SharedString = match item.profile.target() {
                        ConnectionTarget::Ssh { username, .. } => {
                            username.as_deref().unwrap_or("—").into()
                        }
                        ConnectionTarget::Ftp { username, .. }
                        | ConnectionTarget::WebDav { username, .. } => {
                            if username.is_empty() {
                                "—".into()
                            } else {
                                username.as_str().into()
                            }
                        }
                        ConnectionTarget::S3 { access_key, .. } => {
                            if access_key.is_empty() {
                                "—".into()
                            } else {
                                access_key.as_str().into()
                            }
                        }
                        _ => "—".into(),
                    };
                    if !query.is_empty()
                        && !item.profile.name().to_lowercase().contains(&query)
                        && !endpoint.to_lowercase().contains(&query)
                        && !protocol.to_lowercase().contains(&query)
                        && !account.to_lowercase().contains(&query)
                    {
                        return None;
                    }
                    if !group.is_empty()
                        && item
                            .profile
                            .organization()
                            .group()
                            .map(str::to_lowercase)
                            .as_deref()
                            != Some(group.as_str())
                    {
                        return None;
                    }
                    if filter > 0 {
                        let matches_protocol = match filter {
                            1 => protocol == "SSH",
                            2 => protocol == "FTP" || protocol == "FTPS",
                            3 => protocol == "WebDAV",
                            4 => protocol == "S3",
                            _ => false,
                        };
                        let matches_recent =
                            filter == 5 && self.recent.contains(&item.profile.id());
                        if !matches_protocol && !matches_recent {
                            return None;
                        }
                    }
                    Some(ConnectionRow {
                        source_index: index as i32,
                        title: item.profile.name().into(),
                        endpoint,
                        protocol,
                        account,
                        group: item.profile.organization().group().unwrap_or("").into(),
                        tags: item.profile.organization().tags().join(" · ").into(),
                        favorite: item.profile.organization().favorite(),
                        active: self
                            .workspace
                            .sessions()
                            .any(|(session, _)| session.connection_id == item.profile.id()),
                        terminal: item.capabilities.contains(&Capability::Terminal),
                        files: window.get_files_supported()
                            && (!window.get_files_system_picker()
                                || (cfg!(feature = "terminal")
                                    && matches!(
                                        item.profile.target(),
                                        ConnectionTarget::Ssh { .. }
                                    )))
                            && item.profile.target().supports_files(),
                        desktop: item.capabilities.contains(&Capability::RemoteDesktop),
                    })
                }),
        )
    }

    fn render_palette(&self, window: &ShellWindow) {
        let theme = self.settings.appearance().terminal_theme();
        let mut labels = vec![
            self.message("shell-theme-dark"),
            self.message("shell-theme-light"),
            self.message("shell-theme-high-contrast"),
        ];
        let index = match theme {
            TerminalTheme::Builtin(id) => BuiltinTerminalTheme::ALL
                .iter()
                .position(|item| item == id)
                .expect("known palette"),
            TerminalTheme::Custom(custom) => {
                let mut args = FluentArgs::new();
                args.set("name", custom.name());
                labels.push(
                    self.text
                        .message("settings-terminal-theme-custom", Some(&args))
                        .expect("embedded translations")
                        .into(),
                );
                3
            }
        };
        window.set_palette_options(model(labels));
        window.set_palette_index(index as i32);
        let palette = theme.palette();
        let color = |c: Rgb| slint::Color::from_rgb_u8(c.red(), c.green(), c.blue());
        window.invoke_apply_terminal_colors(
            color(palette.background()),
            color(palette.foreground()),
            color(palette.cursor()),
        );
        #[cfg(feature = "terminal")]
        self.terminals.set_palette(theme);
    }

    fn render_display(&self, window: &ShellWindow) {
        window.set_font_pixels(i32::from(self.display.font_px));
        window.set_font_index(i32::from(
            self.display.font_px - *TerminalPreferences::FONTS.start(),
        ));
        let index = TerminalPreferences::HISTORY
            .iter()
            .position(|lines| *lines == self.display.history_lines)
            .unwrap_or(1);
        window.set_history_index(index as i32);
        window.set_cursor_index(i32::from(self.display.cursor_shape));
        window.set_cursor_blink(self.display.cursor_blink);
    }

    fn render_workspace(&self, window: &ShellWindow) {
        #[cfg(not(target_os = "android"))]
        ai_dock::render(window, self);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        if window.get_desktop_tools()
            && (window.get_files_dock_open() || window.get_transfer_dock_open())
        {
            files_view::render(window, self);
        }
        window
            .set_connections(self.connection_model(window, window.get_connection_query().as_str()));
        window.set_tab_info(model(self.workspace.tabs().map(|id| {
            let session = self.workspace.session(id);
            let state = session.map_or(SessionState::Closed, |session| self.session_state(session));
            SessionTabInfo {
                suffix: self
                    .workspace
                    .session_ordinal(id)
                    .map_or_else(SharedString::default, |ordinal| {
                        format!(" #{ordinal}").into()
                    }),
                live: state == SessionState::Active,
                state_label: self.session_state_label(state),
            }
        })));
        window.set_tab_labels(model(self.workspace.tabs().map(|id| self.session_name(id))));
        window.set_active_tab(self.workspace.selected_tab().map_or(-1, |tab| tab as i32));
        let panes = self.workspace.pane_layout(false);
        window.set_pane_labels(model(
            panes
                .iter()
                .map(|item| self.session_name(item.pane.session)),
        ));
        window.set_pane_ids(model(panes.iter().map(|item| item.pane.id as i32)));
        let active = panes.iter().position(|item| item.active);
        window.set_active_pane(active.map_or(-1, |index| index as i32));
        window.set_active_pane_id(active.map_or(-1, |index| panes[index].pane.id as i32));
        // A filtered library row may have a different index than its source profile.
        // Keep the editor's selection independent of the focused workspace pane.
        let active_profile = active
            .and_then(|index| self.workspace.session(panes[index].pane.session))
            .and_then(|session| {
                self.profiles
                    .iter()
                    .position(|item| item.profile.id() == session.connection_id)
            });
        window.set_workspace_host_source(active_profile.map_or(-1, |index| index as i32));
        let visible_panes = self.workspace.pane_layout(window.get_compact());
        #[cfg(feature = "terminal")]
        window.set_terminal_pane_count(
            visible_panes
                .iter()
                .filter(|item| self.workspace.is_terminal(item.pane.session))
                .count() as i32,
        );
        #[cfg(feature = "terminal")]
        self.terminals.keep_views(|id| {
            window.get_page() == WINDOW_WORKSPACE
                && visible_panes.iter().any(|item| item.pane.session == id)
        });
        window.set_panes(model(visible_panes.into_iter().map(|item| {
            let [x_ratio, y_ratio, width_ratio, height_ratio] = item.bounds;
            let state = self
                .workspace
                .sessions()
                .find(|(session, _)| session.id == item.pane.session)
                .map_or(SessionState::Closed, |(session, _)| {
                    self.session_state(session)
                });
            #[cfg(feature = "terminal")]
            let terminal_frames = if window.get_page() == WINDOW_WORKSPACE
                && self.workspace.is_terminal(item.pane.session)
            {
                self.terminals.view(self.owner, item.pane.session)
            } else {
                ModelRc::default()
            };
            #[cfg(not(feature = "terminal"))]
            let terminal_frames = ModelRc::default();
            PaneRow {
                id: item.pane.id as i32,
                title: self.session_name(item.pane.session),
                x_ratio,
                y_ratio,
                width_ratio,
                height_ratio,
                active: item.active,
                broadcast: item.pane.broadcast,
                state_label: if state == SessionState::Active {
                    SharedString::default()
                } else {
                    self.session_state_label(state)
                },
                cancellable: matches!(
                    state,
                    SessionState::Connecting | SessionState::Created | SessionState::Reconnecting
                ),
                retryable: matches!(state, SessionState::Failed(_) | SessionState::Closed),
                terminal_frames,
            }
        })));
        window.set_sessions(model(self.workspace.sessions().map(|(session, views)| {
            let state = self.session_state(session);
            ActivityRow {
                title: self.profile_name(session.connection_id),
                status: if state == SessionState::Active && views == 0 {
                    self.message("shell-detached")
                } else {
                    self.session_state_label(state)
                },
            }
        })));
        window.set_split_pending(self.split.is_some());
    }

    fn session_state(&self, session: &Session) -> SessionState {
        #[cfg(feature = "terminal")]
        if let Ok(live) = self.terminals.manager().snapshot(self.owner, session.id) {
            return live.state;
        }
        session.state
    }

    fn session_state_label(&self, state: SessionState) -> SharedString {
        self.message(match state {
            SessionState::Created | SessionState::Connecting => "session-state-connecting",
            SessionState::Active => "shell-active",
            SessionState::Reconnecting => "session-state-reconnecting",
            SessionState::Closing => "session-state-closing",
            SessionState::Closed => "session-state-closed",
            SessionState::Failed(Error::SshHostKeyChanged) => "shell-ssh-fingerprint-changed",
            SessionState::Failed(Error::AuthenticationFailed) => "shell-ssh-auth-failed",
            SessionState::Failed(_) => "session-state-failed",
        })
    }

    #[cfg(any(
        feature = "terminal",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    ))]
    fn active_connection(&self) -> Option<ConnectionId> {
        let session = self.workspace.pane_layout(true).first()?.pane.session;
        self.workspace
            .sessions()
            .find(|(candidate, _)| candidate.id == session)
            .map(|(candidate, _)| candidate.connection_id)
    }

    fn filter_commands(&mut self, window: &ShellWindow, query: &str) {
        let filter = query.to_lowercase();
        let mut labels = Vec::new();
        self.commands.clear();
        let mut push = |command, label: SharedString| {
            if label.to_lowercase().contains(&filter) {
                self.commands.push(command);
                labels.push(label);
            }
        };
        let show = |key| self.text.message(key, None).expect("catalog").into();
        for (page, key) in [
            "shell-connections",
            "shell-workspace",
            "shell-activity",
            "settings-title",
        ]
        .into_iter()
        .enumerate()
        {
            push(Command::Page(page as i32), show(key));
        }
        if window.get_files_supported() {
            push(Command::Page(WINDOW_FILES), show("files-title"));
        }
        for item in &self.profiles {
            if let Some(&capability) = item.capabilities.first() {
                let mut arguments = FluentArgs::new();
                arguments.set("profile", item.profile.name());
                let label = self
                    .text
                    .message("shell-open-command", Some(&arguments))
                    .expect("catalog");
                push(Command::Open(item.profile.id(), capability), label.into());
            }
        }
        for (session, _) in self.workspace.sessions() {
            let name = self
                .profiles
                .iter()
                .find(|item| item.profile.id() == session.connection_id)
                .map_or_else(
                    || session.connection_id.to_string(),
                    |item| item.profile.name().to_owned(),
                );
            push(
                Command::Session(session.id),
                format!("{} · {name}", show("shell-workspace")).into(),
            );
        }
        #[cfg(all(
            feature = "terminal",
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        ))]
        for action in zmodem_actions(
            self.zmodem.as_ref().map(|transfer| transfer.direction),
            active_terminal(&self.workspace, window),
            self.files.local_root().is_some(),
            self.files.selected_local_files(),
        ) {
            match action {
                ZmodemAction::Cancel => push(Command::ZmodemCancel, show("terminal-zmodem-cancel")),
                ZmodemAction::Receive(id) => {
                    push(Command::Zmodem(id), show("terminal-zmodem-receive"))
                }
                ZmodemAction::Send(id, files) => {
                    let mut arguments = FluentArgs::new();
                    let key = match files.as_slice() {
                        [(name, _)] => {
                            arguments.set("name", name.clone());
                            "terminal-zmodem-send"
                        }
                        _ => {
                            arguments.set("count", files.len() as i32);
                            "terminal-zmodem-send-many"
                        }
                    };
                    let label = self.text.message(key, Some(&arguments)).expect("catalog");
                    push(Command::ZmodemSend(id, files), label.into());
                }
            }
        }
        window.set_command_labels(model(labels));
    }
}

pub(super) fn model<T: Clone + 'static>(values: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values.into_iter().collect::<Vec<_>>()))
}

fn with_action(
    window: &ShellWindow,
    state: &Gui,
    action: impl FnOnce(&mut Shell) -> Result<(), Error>,
) {
    let mut state = state.borrow_mut();
    match action(&mut state) {
        Ok(()) => window.set_status(SharedString::default()),
        Err(error) => state.report(window, error),
    }
    state.render_workspace(window);
}

fn start(window: &ShellWindow, state: &Gui, id: ConnectionId, capability: Capability) {
    start_in(window, state, id, capability, None);
}

fn start_in(
    window: &ShellWindow,
    state: &Gui,
    id: ConnectionId,
    capability: Capability,
    retry: Option<(u32, SessionId)>,
) {
    if window.get_busy() {
        return;
    }
    if capability == Capability::FileTransfer
        && !cfg!(all(target_os = "android", feature = "terminal"))
    {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        files_view::select_remote(window, state, id);
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        state.borrow().report(window, Error::Unsupported);
        return;
    }
    #[cfg(feature = "terminal")]
    let profile = state
        .borrow()
        .profiles
        .iter()
        .find(|item| item.profile.id() == id)
        .map(|item| item.profile.clone());
    // An SSH terminal needs a verified host key and a credential before the
    // session can start; both are collected explicitly instead of guessing.
    #[cfg(feature = "terminal")]
    let Some(profile) = profile else {
        state.borrow().report(window, Error::NotFound);
        return;
    };
    #[cfg(feature = "terminal")]
    if matches!(profile.target(), ConnectionTarget::Ssh { .. }) {
        if let Err(error) = ask_ssh(window, state, profile, capability, retry) {
            state.borrow().report(window, error);
        }
        return;
    }
    open_session(window, state, id, capability, retry);
}

#[cfg(feature = "terminal")]
fn ask_ssh(
    window: &ShellWindow,
    state: &Gui,
    profile: ConnectionProfile,
    capability: Capability,
    retry: Option<(u32, SessionId)>,
) -> Result<(), Error> {
    let files = capability == Capability::FileTransfer;
    if files && (window.get_files_busy() || window.get_files_preview_open()) {
        return Err(Error::Conflict);
    }
    let ConnectionTarget::Ssh {
        host,
        port,
        username,
    } = profile.target()
    else {
        return Err(Error::Unsupported);
    };
    let endpoint = crate::domain::SshEndpoint::new(host, *port)?;
    let stop = CancellationToken::new();
    let (store, owner, runtime, index) = {
        let mut shell = state.borrow_mut();
        let index = shell
            .profiles
            .iter()
            .position(|item| item.profile == profile)
            .ok_or(Error::NotFound)?;
        if let Some(old) = shell.ssh_prompt.replace(SshPrompt {
            retry,
            #[cfg(target_os = "android")]
            files,
            profile: profile.clone(),
            stop: stop.clone(),
            offered: None,
        }) {
            old.stop.cancel();
        }
        (
            shell.store.clone(),
            shell.owner,
            shell.terminals.runtime().clone(),
            index as i32,
        )
    };
    window.invoke_open_ssh_login(
        index,
        if files {
            format!("SFTP · {}", profile.name()).into()
        } else {
            profile.name().into()
        },
        ssh_address(endpoint.host(), *port).into(),
        username.as_deref().unwrap_or_default().into(),
        "".into(),
        false,
        !cfg!(target_os = "android") && profile.credential().is_some(),
    );
    let weak = window.as_weak();
    let gui = state.clone();
    let probe = stop.clone();
    let task = runtime.spawn(async move {
        use termera_protocols::ssh::inspect_host_key;

        let saved = store
            .trusted_host_key(Shell::request(owner), &endpoint)
            .await?;
        let offered = inspect_host_key(&endpoint, &probe).await?;
        if saved.is_some_and(|pin| pin != offered) {
            return Err(Error::SshHostKeyChanged);
        }
        Ok((offered, saved.is_none()))
    });
    slint::spawn_local(async move {
        let result = task.await.unwrap_or(Err(Error::Internal));
        let Some(window) = weak.upgrade() else { return };
        if stop.is_cancelled() {
            return;
        }
        match result {
            Ok((pin, unknown)) => {
                if let Some(prompt) = gui.borrow_mut().ssh_prompt.as_mut() {
                    prompt.offered = Some((pin, unknown));
                }
                window.set_ssh_login_unknown(unknown);
                window.set_ssh_login_fingerprint(
                    termera_protocols::ssh::format_fingerprint(pin).into(),
                );
            }
            Err(error) => {
                window.invoke_ssh_login_cancel();
                gui.borrow().report(&window, error);
            }
        }
    })
    .map_err(|_| Error::Unavailable)?;
    Ok(())
}

#[cfg(feature = "terminal")]
fn connect_ssh(
    window: &ShellWindow,
    state: &Gui,
    index: i32,
    account: &str,
    secret: &str,
    fingerprint: &str,
) -> Result<(), Error> {
    let mut shell = state.borrow_mut();
    let prompt = shell.ssh_prompt.as_ref().ok_or(Error::Cancelled)?;
    let profile = &prompt.profile;
    let retry = prompt.retry;
    let unknown = window.get_ssh_login_unknown();
    let reviewed = prompt.reviewed_key(fingerprint, unknown)?;
    if !window.get_ssh_login_open()
        || window.get_busy()
        || index < 0
        || shell.profiles.get(index as usize).map(|item| &item.profile) != Some(profile)
    {
        return Err(Error::Conflict);
    }
    let owner = shell.owner;
    let id = profile.id();
    #[cfg(target_os = "android")]
    let source = {
        use termera_protocols::ssh::{PasswordTerminal, PromptPin};
        let pin = if unknown {
            PromptPin::TrustNew(reviewed)
        } else {
            PromptPin::Saved(reviewed)
        };
        let login =
            PasswordTerminal::new(owner, profile, shell.store.clone(), account, secret, pin)?;
        if prompt.files {
            if shell.files.busy || window.get_files_preview_open() {
                return Err(Error::Conflict);
            }
            let label = format!(
                "{} · {}@{}",
                profile.name(),
                account.trim(),
                window.get_ssh_login_endpoint()
            );
            shell.ssh_prompt = None;
            drop(shell);
            window.set_ssh_login_open(false);
            window.set_ssh_login_password("".into());
            window.set_page(WINDOW_FILES);
            android_files::open_remote(window, state, login, label);
            return Ok(());
        }
        Arc::new(login)
    };
    #[cfg(not(target_os = "android"))]
    let source = {
        let ConnectionTarget::Ssh { host, port, .. } = profile.target() else {
            return Err(Error::Unsupported);
        };
        let keys: Arc<dyn HostKeyStore> = if unknown {
            shell.store.clone()
        } else {
            termera_protocols::ssh::reviewed_host_keys(
                shell.store.clone(),
                owner,
                crate::domain::SshEndpoint::new(host, *port)?,
                reviewed,
            )
        };
        crate::ssh_terminal(owner, profile, keys, account, secret, fingerprint)?
    };
    let connector = shell.terminals.connector(source);
    let started = shell.terminals.manager().start_with_connector(
        Arc::new(connector),
        Shell::request(owner),
        profile.clone(),
        Capability::Terminal,
    )?;
    let session = Session {
        id: started.id,
        owner,
        connection_id: id,
        capability: Capability::Terminal,
        state: started.state,
    };
    shell.ssh_prompt = None;
    window.set_ssh_login_open(false);
    window.set_ssh_login_password("".into());
    attach_started(&mut shell, session, retry)?;
    if !shell.recent.contains(&id) {
        shell.recent.insert(0, id);
    }
    let store = shell.store.clone();
    shell.terminals.runtime().spawn(async move {
        let opened_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs() as i64);
        let _ = store
            .record_connection_opened(
                Shell::request(owner),
                termera_storage::RecentConnection {
                    profile: id,
                    opened_at_unix_seconds: opened_at,
                },
            )
            .await;
    });
    window.set_page(WINDOW_WORKSPACE);
    shell.render(window);
    drop(shell);
    observe_terminal_session(window, state, session.id);
    Ok(())
}

fn attach_started(
    shell: &mut Shell,
    session: Session,
    retry: Option<(u32, SessionId)>,
) -> Result<(), Error> {
    let result = match retry {
        Some(target) => shell.workspace.replace_terminal(target, session),
        None => shell.workspace.open_session(session, shell.split),
    };
    #[cfg(feature = "terminal")]
    if result.is_err() {
        shell.terminals.close(shell.owner, session.id);
    }
    result?;
    shell.split = None;
    Ok(())
}

fn open_session(
    window: &ShellWindow,
    state: &Gui,
    id: ConnectionId,
    capability: Capability,
    retry: Option<(u32, SessionId)>,
) {
    let (app, store, owner) = {
        let state = state.borrow();
        (state.app.clone(), state.store.clone(), state.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    if slint::spawn_local(async move {
        let result = app
            .open_session(Shell::request(owner), id, capability)
            .await;
        if result.is_ok() {
            let opened_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs() as i64);
            let _ = store
                .record_connection_opened(
                    Shell::request(owner),
                    termera_storage::RecentConnection {
                        profile: id,
                        opened_at_unix_seconds: opened_at,
                    },
                )
                .await;
        }
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        #[cfg(feature = "terminal")]
        let opened = result.as_ref().ok().map(|session| session.id);
        with_action(&window, &gui, |state| {
            let session = result?;
            attach_started(state, session, retry)?;
            if !state.recent.contains(&id) {
                state.recent.insert(0, id);
            }
            window.set_page(WINDOW_WORKSPACE);
            Ok(())
        });
        #[cfg(feature = "terminal")]
        if let Some(id) = opened {
            observe_terminal_session(&window, &gui, id);
        }
    })
    .is_err()
    {
        window.set_busy(false);
        state.borrow().report(window, Error::Unavailable);
    }
}

#[cfg(feature = "terminal")]
fn observe_terminal_session(window: &ShellWindow, state: &Gui, id: SessionId) {
    let subscription = {
        let shell = state.borrow();
        shell.terminals.manager().subscribe(shell.owner, id)
    };
    let Ok(subscription) = subscription else {
        return;
    };
    let weak_window = window.as_weak();
    let weak_state = Rc::downgrade(state);
    let mut states = subscription.state;
    let _ = slint::spawn_local(async move {
        // State subscriptions are independent of the visible pane and terminal frames.
        loop {
            let terminal_state = states.current().state;
            let (Some(window), Some(state)) = (weak_window.upgrade(), weak_state.upgrade()) else {
                return;
            };
            #[cfg(not(target_os = "android"))]
            if matches!(
                terminal_state,
                SessionState::Failed(_) | SessionState::Closed
            ) {
                state.borrow_mut().ai.disconnected(id);
            }
            state.borrow().render_workspace(&window);
            drop(state);
            drop(window);
            if matches!(
                terminal_state,
                SessionState::Failed(_) | SessionState::Closed
            ) || states.recv().await.is_none()
            {
                return;
            }
        }
    });
}

/// Split `host`, `host:port` or `[ipv6]:port` and fall back to the protocol default.
fn host_and_port(address: &str, default_port: NonZeroU16) -> Result<(String, NonZeroU16), Error> {
    let parse_port = |port: &str| port.parse::<NonZeroU16>().map_err(|_| Error::InvalidInput);
    if address.is_empty() {
        return Err(Error::InvalidInput);
    }
    if let Some(bracketed) = address.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']').ok_or(Error::InvalidInput)?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| Error::InvalidInput)?;
        let port = if suffix.is_empty() {
            default_port
        } else {
            parse_port(suffix.strip_prefix(':').ok_or(Error::InvalidInput)?)?
        };
        return Ok((host.into(), port));
    }
    if let Some((host, port)) = address.split_once(':')
        && !port.contains(':')
    {
        return Ok((host.into(), parse_port(port)?));
    }
    Ok((address.into(), default_port))
}

/// Map a form index back to the offered shell.
fn shell_choice(index: i32) -> LocalShellKind {
    local_shell_kinds()
        .get(usize::try_from(index).ok().unwrap_or(usize::MAX))
        .copied()
        .unwrap_or_default()
}

/// The offered shells in form order. Labels are resolved separately so the
/// index mapping stays independent of translation.
fn local_shell_kinds() -> Vec<LocalShellKind> {
    let mut kinds = Vec::new();
    for kind in [
        LocalShellKind::Default,
        LocalShellKind::Bash,
        LocalShellKind::PowerShell,
        LocalShellKind::Cmd,
    ] {
        if !kind.available() {
            continue;
        }
        // Two entries that resolve to the same program are one choice; only
        // a host that can actually start different shells offers a picker.
        if kinds
            .iter()
            .any(|existing: &LocalShellKind| existing.resolved() == kind.resolved())
        {
            continue;
        }
        kinds.push(kind);
    }
    kinds
}

/// The form index for a saved shell.
fn shell_index(shell: LocalShellKind) -> i32 {
    local_shell_kinds()
        .iter()
        .position(|kind| *kind == shell)
        .map_or(0, |position| position as i32)
}

fn connection_target(draft: &ConnectionDraft) -> Result<ConnectionTarget, Error> {
    let address = draft.address.trim();
    let username = draft.username.trim();
    match draft.protocol {
        // A local shell is its own protocol; SSH always needs an address.
        4 => Ok(ConnectionTarget::LocalShell {
            shell: shell_choice(draft.local_shell),
        }),
        0 => {
            let (host, port) = host_and_port(address, NonZeroU16::new(22).expect("SSH port"))?;
            Ok(ConnectionTarget::Ssh {
                host,
                port,
                username: if username.is_empty() {
                    None
                } else {
                    Some(username.into())
                },
            })
        }
        1 => {
            let (host, parsed) = host_and_port(address, NonZeroU16::new(21).expect("FTP port"))?;
            let port = match draft.port.trim() {
                "" => parsed,
                port => port
                    .parse::<NonZeroU16>()
                    .map_err(|_| Error::InvalidInput)?,
            };
            Ok(ConnectionTarget::Ftp {
                host,
                port,
                username: username.into(),
                explicit_tls: draft.explicit_tls,
            })
        }
        2 => Ok(ConnectionTarget::WebDav {
            url: address.into(),
            username: username.into(),
        }),
        3 => Ok(ConnectionTarget::S3 {
            endpoint: address.into(),
            region: draft.region.trim().into(),
            bucket: draft.bucket.trim().into(),
            prefix: draft.prefix.trim().into(),
            access_key: username.into(),
        }),
        _ => Err(Error::InvalidInput),
    }
}

fn create(window: &ShellWindow, state: &Gui, draft: ConnectionDraft) {
    if window.get_busy() {
        return;
    }
    let mut bytes = [0; 16];
    if getrandom::fill(&mut bytes).is_err() {
        state.borrow().report(window, Error::Internal);
        return;
    }
    let editing_id = window.get_editing_id();
    let profile = connection_target(&draft).and_then(|target| {
        if cfg!(target_os = "android") && !matches!(target, ConnectionTarget::Ssh { .. }) {
            return Err(Error::Unsupported);
        }
        let id = if editing_id >= 0 {
            state
                .borrow()
                .profiles
                .get(usize_index(editing_id))
                .map(|item| item.profile.id())
                .ok_or(Error::NotFound)?
        } else {
            ConnectionId::new(u128::from_le_bytes(bytes))?
        };
        let favorite = editing_id >= 0
            && state
                .borrow()
                .profiles
                .get(usize_index(editing_id))
                .is_some_and(|item| item.profile.organization().favorite());
        let organization = ConnectionOrganization::with_favorite(
            if draft.group.trim().is_empty() {
                None
            } else {
                Some(draft.group.trim().to_owned())
            },
            draft
                .tags
                .split(',')
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(str::to_owned)
                .collect(),
            favorite,
        )?;
        let credential = state
            .borrow()
            .profiles
            .get(usize_index(editing_id))
            .filter(|item| editing_id >= 0 && item.profile.target() == &target)
            .and_then(|item| item.profile.credential());
        ConnectionProfile::new_with_organization(
            id,
            draft.name.trim().into(),
            target,
            credential,
            organization,
        )
    });
    let Ok(profile) = profile else {
        window.set_status(state.borrow().message("shell-invalid-connection"));
        return;
    };

    let (app, owner) = {
        let state = state.borrow();
        (state.app.clone(), state.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    if slint::spawn_local(async move {
        let result = async {
            app.save_connection(Shell::request(owner), profile).await?;
            app.list_connections(Shell::request(owner)).await
        }
        .await;
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        let mut state = gui.borrow_mut();
        match result {
            Ok(profiles) => {
                state.profiles = profiles;
                window.set_name_input(SharedString::default());
                window.set_group_input(SharedString::default());
                window.set_tags_input(SharedString::default());
                window.set_address_input(SharedString::default());
                window.set_port_input(SharedString::default());
                window.set_username_input(SharedString::default());
                window.set_region_input(SharedString::default());
                window.set_bucket_input(SharedString::default());
                window.set_prefix_input(SharedString::default());
                window.set_form_protocol(0);
                window.set_form_tls(true);
                window.set_form_shell(0);
                window.set_creating(false);
                window.set_editing(false);
                window.set_editing_id(-1);
                window.set_status(state.message("shell-connection-saved"));
                state.render(&window);
            }
            Err(error) => state.report(&window, error),
        }
    })
    .is_err()
    {
        window.set_busy(false);
        state.borrow().report(window, Error::Unavailable);
    }
}

fn save_language(window: &ShellWindow, state: &Gui, index: i32) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let choice = match index {
        0 => LocalePreference::default(),
        _ => {
            let offset = usize::try_from(index - 1).ok()?;
            let tag = supported_languages().nth(offset)?;
            LocalePreference::explicit(tag).ok()?
        }
    };
    let (app, owner) = {
        let state = state.borrow();
        (state.app.clone(), state.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    let task = slint::spawn_local(async move {
        let result = app
            .save_locale_preference(Shell::request(owner), choice.clone())
            .await;
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        let mut state = gui.borrow_mut();
        if result.is_ok() {
            let environment = (state.preferred_languages)();
            state
                .text
                .set_preference(&choice, environment.iter().map(String::as_str));
            state.preference = choice;
            window.set_status(SharedString::default());
        } else {
            window.set_status(state.message("locale-save-error"));
        }
        state.render(&window);
    });
    if task.is_err() {
        window.set_busy(false);
        let state = state.borrow();
        state.render(window);
        window.set_status(state.message("locale-save-error"));
    }
    task.ok()
}

// English chrome still renders user-authored CJK host groups and AI replies.
// The Windows software backend can silently omit these glyphs without an
// explicit CJK-capable UI font. Keep the other locales' font choices intact.
#[cfg(target_os = "windows")]
fn windows_interface_font(language: &str) -> &'static str {
    static HAS_YAHEI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if matches!(language, "en" | "zh-Hans")
        && *HAS_YAHEI.get_or_init(|| {
            std::env::var_os("WINDIR").is_some_and(|directory| {
                Path::new(&directory)
                    .join("Fonts")
                    .join("msyh.ttc")
                    .is_file()
            })
        })
    {
        "Microsoft YaHei"
    } else {
        ""
    }
}

// Produce diagnostics from an allowlist. No profile, terminal, file, model or
// environment values are part of the report.
fn diagnostic_report(locale: &str, scale: f32) -> SharedString {
    let language = supported_languages()
        .find(|tag| *tag == locale)
        .unwrap_or("en");
    #[cfg(feature = "terminal")]
    let engine = termera_terminal::ghostty::VERSION;
    #[cfg(not(feature = "terminal"))]
    let engine = "off";
    format!(
        "Termera {}\n{} · {}\nSlint · {:.0}%\nlibghostty-vt · {engine}\nLocale · {language}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        scale.clamp(0.5, 8.0) * 100.0,
    )
    .into()
}

fn theme_index(theme: UiTheme) -> i32 {
    match theme {
        UiTheme::System => 0,
        UiTheme::Light => 1,
        UiTheme::Dark => 2,
        UiTheme::HighContrast => 3,
    }
}

fn native_settings_default(windows: bool) -> Result<SettingsDocument, Error> {
    let defaults = SettingsDocument::default();
    if !windows {
        return Ok(defaults);
    }
    let appearance = AppearanceSettings::new(
        UiTheme::Dark,
        defaults.appearance().terminal_theme().clone(),
        defaults.appearance().background().clone(),
    )?;
    SettingsDocument::new(
        appearance,
        defaults.keybindings().clone(),
        defaults.locale_fallback().to_owned(),
    )
}

fn save_theme(window: &ShellWindow, state: &Gui, index: i32) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let theme = *UiTheme::ALL.get(usize::try_from(index).ok()?)?;
    let settings = state.borrow().settings.clone();
    let appearance = AppearanceSettings::new(
        theme,
        settings.appearance().terminal_theme().clone(),
        settings.appearance().background().clone(),
    )
    .ok()?;
    let updated = SettingsDocument::new(
        appearance,
        settings.keybindings().clone(),
        settings.locale_fallback().to_owned(),
    )
    .ok()?;
    save_preferences(window, state, updated, "shell-theme-save-error")
}

fn save_palette(window: &ShellWindow, state: &Gui, index: i32) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let theme = *BuiltinTerminalTheme::ALL.get(usize_index(index))?;
    let settings = state.borrow().settings.clone();
    let appearance = AppearanceSettings::new(
        settings.appearance().theme(),
        TerminalTheme::Builtin(theme),
        settings.appearance().background().clone(),
    )
    .ok()?;
    let updated = SettingsDocument::new(
        appearance,
        settings.keybindings().clone(),
        settings.locale_fallback().to_owned(),
    )
    .ok()?;
    save_preferences(window, state, updated, "shell-theme-save-error")
}

fn save_display(
    window: &ShellWindow,
    state: &Gui,
    display: TerminalPreferences,
) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let (store, owner) = {
        let shell = state.borrow();
        (shell.store.clone(), shell.owner)
    };
    let weak = window.as_weak();
    let gui = state.clone();
    window.set_busy(true);
    let task = slint::spawn_local(async move {
        let result = store
            .save_terminal_preferences(Shell::request(owner), display)
            .await;
        let Some(window) = weak.upgrade() else { return };
        let mut shell = gui.borrow_mut();
        if result.is_ok() {
            shell.display = display;
            #[cfg(feature = "terminal")]
            shell.terminals.set_scrollback(display.history_lines);
            window.set_status(SharedString::default());
        } else {
            window.set_status(shell.message("native-display-error"));
        }
        shell.render_display(&window);
        window.set_busy(false);
    });
    if task.is_err() {
        window.set_busy(false);
        state.borrow().render_display(window);
        window.set_status(state.borrow().message("native-display-error"));
    }
    task.ok()
}

fn fallback_index(text: &Translations) -> i32 {
    supported_languages()
        .position(|tag| tag == text.fallback_language())
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or_default()
}

fn save_fallback(window: &ShellWindow, state: &Gui, index: i32) -> Option<slint::JoinHandle<()>> {
    if window.get_busy() {
        return None;
    }
    let tag = supported_languages().nth(usize::try_from(index).ok()?)?;
    let settings = state.borrow().settings.clone();
    let updated = SettingsDocument::new(
        settings.appearance().clone(),
        settings.keybindings().clone(),
        tag.to_owned(),
    )
    .ok()?;
    save_preferences(window, state, updated, "locale-save-error")
}

// Both editors replace the same owner-scoped document. Disable both until the
// transaction completes, then render the committed values (including rollback).
fn save_preferences(
    window: &ShellWindow,
    state: &Gui,
    updated: SettingsDocument,
    error_key: &'static str,
) -> Option<slint::JoinHandle<()>> {
    let (store, owner) = {
        let state = state.borrow();
        (state.store.clone(), state.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    let task = slint::spawn_local(async move {
        let result = store.save_settings(Shell::request(owner), &updated).await;
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        let mut state = gui.borrow_mut();
        if result.is_ok() {
            state.text.set_fallback(Some(updated.locale_fallback()));
            state.settings = updated;
            window.set_status(SharedString::default());
        } else {
            window.set_status(state.message(error_key));
        }
        window.invoke_apply_theme(theme_index(state.settings.appearance().theme()));
        state.render(&window);
    });
    if task.is_err() {
        window.set_busy(false);
        let state = state.borrow();
        window.invoke_apply_theme(theme_index(state.settings.appearance().theme()));
        state.render(window);
        window.set_status(state.message(error_key));
    }
    task.ok()
}

fn ssh_address(host: &str, port: NonZeroU16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn edit_fields(
    profile: &ConnectionProfile,
) -> (i32, String, String, String, String, String, String, bool) {
    match profile.target() {
        ConnectionTarget::Ssh {
            host,
            port,
            username,
        } => (
            0,
            ssh_address(host, *port),
            String::new(),
            username.clone().unwrap_or_default(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
        ConnectionTarget::Ftp {
            host,
            port,
            username,
            explicit_tls,
        } => (
            1,
            host.clone(),
            port.to_string(),
            username.clone(),
            String::new(),
            String::new(),
            String::new(),
            *explicit_tls,
        ),
        ConnectionTarget::WebDav { url, username } => (
            2,
            url.clone(),
            String::new(),
            username.clone(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
        ConnectionTarget::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
        } => (
            3,
            endpoint.clone(),
            String::new(),
            access_key.clone(),
            region.clone(),
            bucket.clone(),
            prefix.clone(),
            true,
        ),
        // A local shell is the LOCAL protocol, not SSH with a blank host.
        ConnectionTarget::LocalShell { .. } => (
            4,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
        _ => (
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
    }
}

fn save_profile(window: &ShellWindow, state: &Gui, profile: ConnectionProfile, success: &str) {
    let (app, owner) = {
        let shell = state.borrow();
        (shell.app.clone(), shell.owner)
    };
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    let success = success.to_owned();
    if slint::spawn_local(async move {
        let result = async {
            app.save_connection(Shell::request(owner), profile).await?;
            app.list_connections(Shell::request(owner)).await
        }
        .await;
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        let mut state = gui.borrow_mut();
        match result {
            Ok(profiles) => {
                state.profiles = profiles;
                window.set_status(state.message(&success));
                state.render(&window);
            }
            Err(error) => state.report(&window, error),
        }
    })
    .is_err()
    {
        window.set_busy(false);
        state.borrow().report(window, Error::Unavailable);
    }
}

fn remove_profile(window: &ShellWindow, state: &Gui, id: ConnectionId) {
    let store = state.borrow().store.clone();
    let owner = state.borrow().owner;
    let app = state.borrow().app.clone();
    window.set_busy(true);
    let weak = window.as_weak();
    let gui = state.clone();
    if slint::spawn_local(async move {
        let result = async {
            store.delete_connection(Shell::request(owner), id).await?;
            app.list_connections(Shell::request(owner)).await
        }
        .await;
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(false);
        let mut state = gui.borrow_mut();
        match result {
            Ok(profiles) => {
                state.profiles = profiles;
                state.recent.retain(|entry| *entry != id);
                window.set_status(state.message("shell-connection-deleted"));
                state.render(&window);
            }
            Err(error) => state.report(&window, error),
        }
    })
    .is_err()
    {
        window.set_busy(false);
        state.borrow().report(window, Error::Unavailable);
    }
}

fn usize_index(index: i32) -> usize {
    usize::try_from(index).unwrap_or(usize::MAX)
}

#[cfg(feature = "terminal")]
fn send_terminal_input(window: &ShellWindow, state: &Gui, pane_id: i32, event: TerminalInput) {
    let (engine, owner, targets) = {
        let Ok(shell) = state.try_borrow() else {
            return;
        };
        let Some(pane) = shell
            .workspace
            .pane_layout(window.get_compact())
            .into_iter()
            .find(|pane| {
                pane.pane.id == pane_id as u32
                    && (pane.active
                        || matches!(
                            &event,
                            TerminalInput::Focus(false)
                                | TerminalInput::Resize { .. }
                                | TerminalInput::ResizeGrid { .. }
                        ))
            })
        else {
            return;
        };
        let mut targets = vec![pane.pane.session];
        if event.can_broadcast() && window.get_page() == WINDOW_WORKSPACE {
            targets.extend(
                shell
                    .workspace
                    .broadcast_targets(pane.pane.id, window.get_compact()),
            );
        }
        (shell.terminals.engine(), shell.owner, targets)
    };
    let events = std::iter::repeat_n(event, targets.len());
    for (id, event) in targets.into_iter().zip(events) {
        let weak = window.as_weak();
        let gui = state.clone();
        let engine = engine.clone();
        let _ = slint::spawn_local(async move {
            if let Err(error) = engine.input(owner, id, event).await
                && let Some(window) = weak.upgrade()
            {
                gui.borrow().report(&window, error);
            }
        });
    }
}

#[cfg(feature = "terminal")]
fn search_terminal(
    window: &ShellWindow,
    state: &Gui,
    pane_id: i32,
    query: SharedString,
) -> Option<slint::JoinHandle<()>> {
    if window.get_page() != WINDOW_WORKSPACE || window.get_active_pane_id() != pane_id {
        return None;
    }
    let revision = window.get_terminal_search_revision().wrapping_add(1);
    window.set_terminal_search_revision(revision);
    window.set_terminal_search_result("".into());
    if query.is_empty() {
        return None;
    }
    let (engine, owner, session) = {
        let shell = state.borrow();
        let pane = shell
            .workspace
            .pane_layout(window.get_compact())
            .into_iter()
            .find(|pane| pane.active && pane.pane.id == pane_id as u32)?;
        (shell.terminals.engine(), shell.owner, pane.pane.session)
    };
    let weak = window.as_weak();
    let gui = state.clone();
    slint::spawn_local(async move {
        let result = engine.search(owner, session, query.to_string()).await;
        if let Some(window) = weak.upgrade()
            && window.get_terminal_search_revision() == revision
            && window.get_active_pane_id() == pane_id
            && window.get_page() == WINDOW_WORKSPACE
        {
            let shell = gui.borrow();
            match result {
                Ok(Some(found)) => {
                    let mut args = FluentArgs::new();
                    args.set("index", (found.index + 1) as f64);
                    args.set("count", found.count as f64);
                    let message = shell
                        .text
                        .message("shell-terminal-match-position", Some(&args))
                        .expect("embedded translations");
                    window.set_terminal_search_result(message.into());
                }
                Ok(None) => {
                    window.set_terminal_search_result(shell.message("shell-terminal-no-matches"))
                }
                Err(error) => shell.report(&window, error),
            }
        }
    })
    .ok()
}

#[cfg(feature = "terminal")]
fn http_hyperlink(text: &str) -> Option<url::Url> {
    if text.contains('\\')
        || text
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let (scheme, authority) = text.split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "https" | "http")
        || authority.split(['/', '?', '#']).next()?.is_empty()
    {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    (url.host().is_some() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

#[cfg(feature = "terminal")]
fn check_hyperlink(window: &ShellWindow, state: &Gui, pane_id: i32, column: i32, row: i32) {
    if !window.get_desktop_terminal_enabled()
        || window.get_page() != WINDOW_WORKSPACE
        || window.get_active_pane_id() != pane_id
    {
        return;
    }
    let revision = window.get_terminal_link_revision().wrapping_add(1);
    window.set_terminal_link_revision(revision);
    window.set_terminal_link("".into());
    let (Ok(column), Ok(row)) = (u16::try_from(column), u16::try_from(row)) else {
        return;
    };
    let (engine, owner, session) = {
        let shell = state.borrow();
        let Some(pane) = shell
            .workspace
            .pane_layout(window.get_compact())
            .into_iter()
            .find(|item| item.active && item.pane.id == pane_id as u32)
        else {
            return;
        };
        (shell.terminals.engine(), shell.owner, pane.pane.session)
    };
    let weak = window.as_weak();
    let _ = slint::spawn_local(async move {
        let Ok(Some(raw)) = engine.hyperlink(owner, session, column, row).await else {
            return;
        };
        if let Some(url) = http_hyperlink(&raw)
            && let Some(window) = weak.upgrade()
            && window.get_terminal_link_revision() == revision
            && window.get_active_pane_id() == pane_id
            && window.get_page() == WINDOW_WORKSPACE
        {
            window.set_terminal_link(url.as_str().into());
        }
    });
}

fn bind(window: &ShellWindow, state: &Gui) {
    macro_rules! bind {
        ($callback:ident, |$window:ident, $state:ident $(, $arg:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let gui = state.clone();
            window.$callback(move |$($arg),*| {
                let Some($window) = weak.upgrade() else { return };
                let $state = &gui;
                $body
            });
        }};
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    files_view::bind(window, state);
    #[cfg(not(target_os = "android"))]
    ai_dock::bind(window, state);
    #[cfg(feature = "terminal")]
    trust::bind(window, state);
    #[cfg(all(windows, feature = "terminal"))]
    monitor::bind(window, state);
    #[cfg(target_os = "android")]
    android_files::bind(window, state);

    bind!(on_ssh_login_connect, |window,
                                 _state,
                                 index,
                                 account,
                                 password,
                                 pin| {
        #[cfg(feature = "terminal")]
        if let Err(error) = connect_ssh(
            &window,
            _state,
            index,
            account.as_str(),
            password.as_str(),
            pin.as_str(),
        ) {
            window.invoke_ssh_login_cancel();
            _state.borrow().report(&window, error);
        }
        #[cfg(not(feature = "terminal"))]
        {
            let _ = (index, account, password, pin);
            window.set_ssh_login_open(false);
        }
    });
    bind!(on_ssh_login_cancel, |window, _state| {
        #[cfg(feature = "terminal")]
        if let Some(prompt) = _state.borrow_mut().ssh_prompt.take() {
            prompt.stop.cancel();
        }
        window.set_ssh_login_open(false);
        window.set_ssh_login_password("".into());
        window.set_status(SharedString::default());
    });
    bind!(on_connection_requested, |window, state, index, code| {
        let id = state
            .borrow()
            .profiles
            .get(usize_index(index))
            .map(|item| item.profile.id());
        let capability = [
            Capability::Terminal,
            Capability::FileTransfer,
            Capability::RemoteDesktop,
        ]
        .get(usize_index(code));
        if let (Some(id), Some(&capability)) = (id, capability) {
            start(&window, state, id, capability);
        }
    });
    bind!(on_workspace_resized, |window, state| {
        if let Ok(state) = state.try_borrow() {
            state.render_workspace(&window);
        }
    });
    bind!(on_split_requested, |window, state, direction| {
        state.borrow_mut().split = Some(if direction == 0 {
            SplitDirection::Right
        } else {
            SplitDirection::Below
        });
        window.set_split_pending(true);
        window.set_page(0);
    });
    bind!(on_split_cancelled, |window, state| {
        state.borrow_mut().split = None;
        window.set_split_pending(false);
        window.set_page(WINDOW_WORKSPACE);
    });
    bind!(on_tab_selected, |window, state, tab| {
        with_action(&window, state, |shell| {
            shell.workspace.select_tab(usize_index(tab))
        });
    });
    bind!(on_pane_selected, |window, state, id| {
        with_action(&window, state, |shell| {
            shell.workspace.select_pane(id as u32)
        });
    });
    bind!(on_close_pane, |window, state| {
        with_action(&window, state, |shell| {
            let pane = shell
                .workspace
                .pane_layout(true)
                .first()
                .copied()
                .ok_or(Error::NotFound)?;
            shell.workspace.close_pane(pane.pane.id)
        });
    });
    bind!(on_close_tab, |window, state| {
        with_action(&window, state, |shell| shell.workspace.close_tab());
    });
    bind!(on_reattach, |window, state, index| {
        with_action(&window, state, |shell| {
            let id = shell
                .workspace
                .sessions()
                .nth(usize_index(index))
                .map(|(session, _)| session.id)
                .ok_or(Error::NotFound)?;
            shell.workspace.reattach(id)?;
            window.set_page(WINDOW_WORKSPACE);
            Ok(())
        });
    });
    bind!(on_end_requested, |window, state, index| {
        let mut state = state.borrow_mut();
        let session = state
            .workspace
            .sessions()
            .nth(usize_index(index))
            .map(|(session, _)| *session);
        if let Some(session) = session {
            let mut arguments = FluentArgs::new();
            arguments.set(
                "profile",
                state
                    .profile_name(session.connection_id)
                    .as_str()
                    .to_owned(),
            );
            let prompt = state
                .text
                .message("shell-end-confirmation", Some(&arguments))
                .expect("catalog");
            state.confirmation = Some(session.id);
            window.set_confirmation(prompt.into());
            window.set_confirming(index);
        }
    });
    bind!(on_end_session, |window, state, _index| {
        window.set_confirming(-1);
        with_action(&window, state, |shell| {
            let id = shell.confirmation.take().ok_or(Error::NotFound)?;
            shell.workspace.end_session(id)?;
            #[cfg(feature = "terminal")]
            shell.terminals.close(shell.owner, id);
            Ok(())
        });
    });
    bind!(on_create_connection, |window, state, draft| {
        create(&window, state, draft);
    });
    bind!(on_filter_connections, |window, state, query| {
        window.set_connections(state.borrow().connection_model(&window, query.as_str()));
    });
    bind!(on_favorite_requested, |window, state, index, favorite| {
        let profile = state
            .borrow()
            .profiles
            .get(usize_index(index))
            .map(|item| item.profile.clone());
        let Some(profile) = profile else { return };
        let organization = ConnectionOrganization::with_favorite(
            profile.organization().group().map(str::to_owned),
            profile.organization().tags().to_vec(),
            favorite,
        );
        let Ok(organization) = organization else {
            return;
        };
        save_profile(
            &window,
            state,
            profile.with_organization(organization),
            "shell-favorite-saved",
        );
    });
    bind!(on_copy_address, |window, state, index| {
        let endpoint = state
            .borrow()
            .profiles
            .get(usize_index(index))
            .and_then(|item| match item.profile.target() {
                ConnectionTarget::Ssh { host, port, .. } => Some(ssh_address(host, *port)),
                ConnectionTarget::Ftp { host, port, .. } => Some(format!("ftp://{host}:{port}")),
                ConnectionTarget::WebDav { url, .. } => Some(url.clone()),
                ConnectionTarget::S3 { bucket, region, .. } => {
                    Some(format!("s3://{bucket} ({region})"))
                }
                ConnectionTarget::Rdp { host, port, .. } | ConnectionTarget::Vnc { host, port } => {
                    Some(format!("{host}:{port}"))
                }
                ConnectionTarget::Spice { host, port } => Some(format!("{host}:{port}")),
                ConnectionTarget::X11 { host, port, .. } => Some(format!("{host}:{port}")),
                ConnectionTarget::LocalShell { .. } => None,
            });
        if let Some(endpoint) = endpoint {
            window.invoke_copy_text(endpoint.into());
            window.set_status(state.borrow().message("shell-address-copied"));
        }
    });
    bind!(on_edit_connection, |window, state, index| {
        let profile = state
            .borrow()
            .profiles
            .get(usize_index(index))
            .map(|item| item.profile.clone());
        let Some(profile) = profile else { return };
        let (protocol, address, port, username, region, bucket, prefix, tls) =
            edit_fields(&profile);
        window.set_form_protocol(protocol);
        window.set_name_input(profile.name().into());
        window.set_address_input(address.into());
        window.set_port_input(port.into());
        window.set_username_input(username.into());
        window.set_region_input(region.into());
        window.set_bucket_input(bucket.into());
        window.set_prefix_input(prefix.into());
        window.set_group_input(profile.organization().group().unwrap_or("").into());
        window.set_tags_input(profile.organization().tags().join(", ").into());
        window.set_form_tls(tls);
        window.set_form_shell(match profile.target() {
            ConnectionTarget::LocalShell { shell } => shell_index(*shell),
            _ => 0,
        });
        window.set_editing(true);
        window.set_editing_id(index);
        window.set_creating(true);
    });
    bind!(on_delete_connection, |window, state, index| {
        let profile = state
            .borrow()
            .profiles
            .get(usize_index(index))
            .map(|item| item.profile.clone());
        let Some(profile) = profile else { return };
        if state
            .borrow()
            .workspace
            .sessions()
            .any(|(session, _)| session.connection_id == profile.id())
        {
            window.set_status(state.borrow().message("shell-delete-connection-active"));
            return;
        }
        remove_profile(&window, state, profile.id());
    });
    bind!(on_group_filter_selected, |window, state, group| {
        window.set_connections(
            state
                .borrow()
                .connection_model(&window, window.get_connection_query().as_str()),
        );
        window.set_selected_connection(0);
        let _ = group;
    });
    bind!(on_connection_filter_selected, |window, state, filter| {
        window.set_connections(
            state
                .borrow()
                .connection_model(&window, window.get_connection_query().as_str()),
        );
        if filter == 5 && !state.borrow().recent.is_empty() {
            window.set_selected_connection(0);
        }
    });
    bind!(on_new_tab_requested, |window, _state| {
        window.set_page(0);
    });
    bind!(on_active_files_requested, |window, state| {
        window.set_ai_dock_open(false);
        if window.get_desktop_tools() {
            window.set_transfer_dock_open(false);
            if window.get_files_dock_open() {
                window.set_files_dock_open(false);
                return;
            }
            window.set_files_dock_open(true);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            // A mounted peer, pending login, edit or transfer belongs to its original
            // endpoint. Switching the selected terminal must not silently retarget it.
            let connection = state.borrow().active_connection();
            if window.get_page() == WINDOW_WORKSPACE
                && window.get_files_remote_peer().is_empty()
                && !window.get_files_busy()
                && !window.get_files_remote_open()
                && !window.get_files_edit_root()
                && !window.get_files_preview_open()
                && window.get_files_entry_action() == 0
                && let Some(id) = connection
                && state.borrow().profiles.iter().any(|item| {
                    item.profile.id() == id
                        && matches!(
                            item.profile.target(),
                            ConnectionTarget::Ssh { .. }
                                | ConnectionTarget::Ftp { .. }
                                | ConnectionTarget::WebDav { .. }
                                | ConnectionTarget::S3 { .. }
                        )
                })
            {
                files_view::select_remote(&window, state, id);
                return;
            }
            if window.get_desktop_tools() {
                files_view::render(&window, &state.borrow());
                return;
            }
        }
        #[cfg(all(target_os = "android", feature = "terminal"))]
        if window.get_page() == WINDOW_WORKSPACE
            && window.get_files_remote_peer().is_empty()
            && !window.get_files_busy()
            && !window.get_files_preview_open()
        {
            let id = state.borrow().active_connection();
            if let Some(id) = id {
                start(&window, state, id, Capability::FileTransfer);
                return;
            }
        }
        window.set_page(WINDOW_FILES);
    });
    bind!(on_files_dock_open_full, |window, _state| {
        window.set_page(WINDOW_FILES);
    });
    bind!(on_language_selected, |window, state, index| {
        let _ = save_language(&window, state, index);
    });
    bind!(on_fallback_selected, |window, state, index| {
        let _ = save_fallback(&window, state, index);
    });
    bind!(on_read_diagnostics, |window, state| {
        window.set_diagnostic_report(diagnostic_report(
            state.borrow().text.language(),
            window.window().scale_factor(),
        ));
    });
    bind!(on_theme_selected, |window, state, index| {
        let _ = save_theme(&window, state, index);
    });
    bind!(on_palette_selected, |window, state, index| {
        let _ = save_palette(&window, state, index);
    });
    bind!(on_terminal_preferences, |window, state, font, history| {
        let mut fonts = TerminalPreferences::FONTS;
        if let (Some(font_px), Some(&history_lines)) = (
            fonts.nth(usize_index(font)),
            TerminalPreferences::HISTORY.get(usize_index(history)),
        ) {
            let prefs = TerminalPreferences {
                font_px,
                history_lines,
                cursor_shape: u8::try_from(window.get_cursor_index()).unwrap_or(u8::MAX),
                cursor_blink: window.get_cursor_blink(),
            };
            let _ = save_display(&window, state, prefs);
        }
    });
    bind!(on_terminal_reset, |window, state| {
        let _ = save_display(&window, state, TerminalPreferences::default());
    });
    bind!(on_filter_commands, |window, state, query| {
        state.borrow_mut().filter_commands(&window, query.as_str());
    });
    bind!(on_activate_command, |window, state, index| {
        let selected = state
            .borrow_mut()
            .commands
            .drain(..)
            .nth(usize_index(index));
        window.invoke_close_commands();
        match selected {
            Some(Command::Page(3)) => window.invoke_open_settings(),
            Some(Command::Page(WINDOW_FILES)) if window.get_desktop_tools() => {
                if !window.get_files_dock_open() {
                    window.invoke_open_files_tool();
                }
            }
            Some(Command::Page(page)) => window.set_page(page),
            Some(Command::Open(id, capability)) => start(&window, state, id, capability),
            Some(Command::Session(id)) => with_action(&window, state, |shell| {
                shell.workspace.reattach(id)?;
                window.set_page(WINDOW_WORKSPACE);
                Ok(())
            }),
            #[cfg(all(
                feature = "terminal",
                any(target_os = "linux", target_os = "macos", target_os = "windows")
            ))]
            Some(Command::Zmodem(id)) => zmodem_arm(&window, state, id),
            #[cfg(all(
                feature = "terminal",
                any(target_os = "linux", target_os = "macos", target_os = "windows")
            ))]
            Some(Command::ZmodemSend(id, files)) => {
                zmodem_send(&window, state, id, files);
            }
            #[cfg(all(
                feature = "terminal",
                any(target_os = "linux", target_os = "macos", target_os = "windows")
            ))]
            Some(Command::ZmodemCancel) => zmodem_cancel(&window, state),
            None => {}
        }
    });
    #[cfg(feature = "terminal")]
    {
        bind!(on_terminal_session_action, |window, state, pane, retry| {
            let session = {
                let shell = state.borrow();
                let session = shell
                    .workspace
                    .pane_layout(window.get_compact())
                    .into_iter()
                    .find(|item| item.pane.id == pane as u32)
                    .map(|item| item.pane.session);
                shell
                    .workspace
                    .sessions()
                    .find(|(entry, _)| Some(entry.id) == session)
                    .map(|(entry, _)| *entry)
            };
            let Some(session) = session else { return };
            if retry {
                if matches!(
                    state.borrow().session_state(&session),
                    SessionState::Closed | SessionState::Failed(_)
                ) {
                    start_in(
                        &window,
                        state,
                        session.connection_id,
                        session.capability,
                        Some((pane as u32, session.id)),
                    );
                }
            } else {
                with_action(&window, state, |shell| {
                    shell.workspace.end_session(session.id)?;
                    shell.terminals.close(shell.owner, session.id);
                    Ok(())
                });
            }
        });
        window.on_terminal_text(|frame| visible_text(&frame).into());
        bind!(on_terminal_search, |window, state, pane, query| {
            let _ = search_terminal(&window, state, pane, query);
        });
        bind!(
            on_terminal_link_requested,
            |window, state, pane, column, row| {
                check_hyperlink(&window, state, pane, column, row);
            }
        );
        bind!(on_terminal_link_open_failed, |window, state| {
            window.set_status(state.borrow().message("shell-terminal-link-open-error"));
        });
        bind!(on_terminal_broadcast, |window, state, pane, enabled| {
            let mut shell = state.borrow_mut();
            match shell.workspace.set_broadcast(pane as u32, enabled) {
                Ok(()) => shell.render_workspace(&window),
                Err(error) => shell.report(&window, error),
            }
        });
        bind!(on_terminal_committed, |window, state, pane, text| {
            send_terminal_input(
                &window,
                state,
                pane,
                TerminalInput::Commit(text.to_string()),
            );
        });
        bind!(
            on_terminal_modified_committed,
            |window, state, pane, text, control, alt| {
                let prefix = match (control, alt) {
                    (true, true) => "ctrl-alt-",
                    (true, false) => "ctrl-",
                    (false, true) => "alt-",
                    (false, false) => "",
                };
                let event = TerminalInput::parse_key(&format!("{prefix}{text}"))
                    .unwrap_or_else(|| TerminalInput::Commit(text.to_string()));
                send_terminal_input(&window, state, pane, event);
            }
        );
        bind!(on_terminal_pasted, |window, state, pane, text| {
            if !text.is_empty() {
                send_terminal_input(&window, state, pane, TerminalInput::Paste(text.to_string()));
            }
        });
        bind!(on_terminal_special_key, |window, state, pane, name| {
            if let Some(event) = TerminalInput::parse_key(name.as_str()) {
                send_terminal_input(&window, state, pane, event);
            }
        });
        bind!(on_terminal_focus, |window, state, pane, active| {
            send_terminal_input(&window, state, pane, TerminalInput::Focus(active));
        });
        bind!(
            on_terminal_pointer,
            |window, state, pane, x, y, button, pressed, shift, control, alt| {
                let button = match button {
                    1 => MouseButton::Left,
                    2 => MouseButton::Right,
                    3 => MouseButton::Middle,
                    _ => return,
                };
                send_terminal_input(
                    &window,
                    state,
                    pane,
                    TerminalInput::MouseButton(MouseButtonEvent {
                        position: [x, y],
                        button,
                        pressed,
                        shift,
                        control,
                        alt,
                    }),
                );
            }
        );
        bind!(on_terminal_scroll, |window, state, pane, delta, prompts| {
            send_terminal_input(
                &window,
                state,
                pane,
                TerminalInput::Scroll { delta, prompts },
            );
        });
        bind!(on_terminal_resize, |window, state, pane, columns, rows| {
            if let (Ok(columns), Ok(rows)) = (u16::try_from(columns), u16::try_from(rows)) {
                send_terminal_input(
                    &window,
                    state,
                    pane,
                    TerminalInput::ResizeGrid {
                        columns,
                        rows,
                        cell: [
                            window.get_grid_width() as u16,
                            window.get_grid_height() as u16,
                        ],
                    },
                );
            }
        });
    }
}

fn launch(
    database: &Path,
    languages: impl Fn() -> Vec<String> + 'static,
    mode: RunMode,
    #[cfg(target_os = "android")] activity: slint::android::AndroidApp,
) -> Result<(), Box<dyn StdError>> {
    #[cfg(any(
        feature = "terminal",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    ))]
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    #[cfg(not(any(
        feature = "terminal",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )))]
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let store = Arc::new(SqliteStore::open(database, runtime.handle().clone())?);
    let owner = Owner {
        tenant_id: TenantId::new(1)?,
        user_id: UserId::new(1)?,
    };
    let use_fixture = mode == RunMode::Smoke
        || (mode == RunMode::Visual && std::env::var_os("TERMERA_VISUAL_LOOPBACK").is_none());
    // Saved host keys and credentials are the same owner-scoped services the
    // Files workspace already uses, so a terminal never bypasses trust checks.
    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    let (terminals, sessions) = if !use_fixture {
        // A real shell: the owner's saved host keys and OS credential vault.
        let connector = Arc::new(TerminalConnector::default());
        Terminals::new(runtime.handle().clone(), connector)?
    } else {
        // Smoke and screenshot runs use the deterministic fixture transport so
        // captured pixels never depend on the build agent's login shell.
        Terminals::new(
            runtime.handle().clone(),
            Arc::new(crate::terminal::FixtureConnector),
        )?
    };
    #[cfg(all(feature = "terminal", target_os = "android"))]
    let (terminals, sessions) = Terminals::new(
        runtime.handle().clone(),
        Arc::new(termera_protocols::ssh::PasswordTerminal::default()),
    )?;
    #[cfg(not(feature = "terminal"))]
    let sessions: Arc<dyn SessionProvider> = Arc::new(PreviewSessions {
        enabled: mode != RunMode::Normal && !cfg!(target_os = "android"),
        last_session: AtomicU64::new(0),
    });
    let app = Application::new(store.clone(), sessions);
    let initial = runtime.block_on(app.locale_preference(Shell::request(owner)))?;
    let initial_settings = runtime.block_on(store.settings_or(
        Shell::request(owner),
        native_settings_default(cfg!(target_os = "windows"))?,
    ))?;
    let display = runtime.block_on(store.terminal_preferences(Shell::request(owner)))?;
    #[cfg(feature = "terminal")]
    terminals.set_scrollback(display.history_lines);
    let environment = languages();
    let mut text = Translations::new_with_fallback(
        &initial,
        environment.iter().map(String::as_str),
        Some(initial_settings.locale_fallback()),
    )?;
    text.set_pseudo(std::env::var_os("TERMERA_PSEUDO_LOCALE").is_some());
    let profiles = runtime.block_on(app.list_connections(Shell::request(owner)))?;
    let recent = runtime
        .block_on(store.recent_connections(Shell::request(owner)))?
        .into_iter()
        .map(|entry| entry.profile)
        .collect();
    let window = ShellWindow::new()?;
    // Slint software rendering may fall back to the proportional UI face for
    // the generic monospace alias. Use the Windows face only when present.
    #[cfg(target_os = "windows")]
    if std::env::var_os("WINDIR")
        .is_some_and(|root| Path::new(&root).join("Fonts").join("consola.ttf").is_file())
    {
        window.set_terminal_font_family("Consolas".into());
    }
    window.set_files_supported(cfg!(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )));
    window.set_font_options(model(
        TerminalPreferences::FONTS.map(|px| format!("{px} px").into()),
    ));
    window.set_history_options(model(
        TerminalPreferences::HISTORY.map(|lines| lines.to_string().into()),
    ));
    window.set_files_system_picker(cfg!(target_os = "android"));
    window.set_touch_platform(cfg!(target_os = "android"));
    window.set_terminal_settings_enabled(cfg!(feature = "terminal"));
    window
        .set_desktop_terminal_enabled(cfg!(all(feature = "terminal", not(target_os = "android"))));
    window.set_license(include_str!("../../../LICENSE").into());
    window.invoke_apply_theme(theme_index(initial_settings.appearance().theme()));
    let mut shell = Shell {
        app,
        store: store.clone(),
        owner,
        settings: initial_settings,
        display,
        text,
        profiles,
        recent,
        preference: initial,
        preferred_languages: Box::new(languages),
        workspace: Workspace::new(owner),
        #[cfg(not(target_os = "android"))]
        ai: ai_dock::Workbench::new(runtime.handle().clone()),
        split: None,
        confirmation: None,
        commands: Vec::new(),
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        files: files_view::Browser::new(
            runtime.handle().clone(),
            store.clone(),
            runtime.block_on(store.transfer_preferences(Shell::request(owner)))?,
        ),
        #[cfg(target_os = "android")]
        files: android_files::Browser::new(&activity, runtime.handle().clone())?,
        #[cfg(feature = "terminal")]
        terminals,
        #[cfg(feature = "terminal")]
        ssh_prompt: None,
        #[cfg(all(
            feature = "terminal",
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        ))]
        zmodem: None,
    };
    if use_fixture {
        let session = runtime.block_on(async {
            let id = ConnectionId::new(1)?;
            let profile = ConnectionProfile::new(
                id,
                "Fixture".into(),
                ConnectionTarget::LocalShell {
                    shell: LocalShellKind::Default,
                },
                None,
            )?;
            shell
                .app
                .save_connection(Shell::request(owner), profile)
                .await?;
            shell.profiles = shell.app.list_connections(Shell::request(owner)).await?;
            shell
                .app
                .open_session(Shell::request(owner), id, Capability::Terminal)
                .await
        })?;
        shell.workspace.open_session(session, None)?;
        window.set_page(WINDOW_WORKSPACE);
    }

    let state = Rc::new(RefCell::new(shell));
    state.borrow().render(&window);
    bind(&window, &state);
    #[cfg(all(target_os = "android", feature = "android-files-smoke"))]
    android_files::start_smoke(&window, &state)?;
    let result = match mode {
        RunMode::Smoke => run_smoke(&window, &state),
        RunMode::Visual => {
            #[cfg(all(
                feature = "shell-tests",
                feature = "terminal",
                not(target_os = "android")
            ))]
            {
                run_visual_window(&window, &state)
            }
            #[cfg(not(all(
                feature = "shell-tests",
                feature = "terminal",
                not(target_os = "android")
            )))]
            return Err("visual smoke requires shell-tests and terminal on desktop".into());
        }
        RunMode::Normal => window.run().map_err(Into::into),
    };
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    state.borrow_mut().files.shutdown();
    #[cfg(all(windows, feature = "terminal"))]
    window.invoke_monitor_change(false);
    #[cfg(target_os = "android")]
    state.borrow().files.shutdown();
    #[cfg(feature = "terminal")]
    {
        if let Some(prompt) = state.borrow_mut().ssh_prompt.take() {
            prompt.stop.cancel();
        }
        let manager = state.borrow().terminals.manager().clone();
        let shutdown = runtime.block_on(manager.shutdown());
        result?;
        #[cfg(target_os = "android")]
        runtime.shutdown_timeout(Duration::from_millis(250));
        shutdown?;
        Ok(())
    }
    #[cfg(not(feature = "terminal"))]
    {
        #[cfg(target_os = "android")]
        runtime.shutdown_timeout(Duration::from_millis(250));
        result
    }
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop(smoke: bool) -> Result<(), Box<dyn StdError>> {
    let mode = if smoke {
        RunMode::Smoke
    } else {
        RunMode::Normal
    };
    let path = if mode == RunMode::Smoke {
        PathBuf::from(":memory:")
    } else {
        let directory = desktop_data_directory()?;
        std::fs::create_dir_all(&directory)?;
        directory.join("config.sqlite3")
    };
    launch(&path, crate::preferred_languages, mode)
}

#[cfg(all(
    feature = "shell-tests",
    feature = "terminal",
    not(target_os = "android")
))]
pub fn run_visual_smoke() -> Result<(), Box<dyn StdError>> {
    if std::env::var_os("TERMERA_VISUAL_LOOPBACK").is_some() {
        // Use the actual winit backend, not the deterministic testing backend.
        return launch(
            Path::new(":memory:"),
            crate::preferred_languages,
            RunMode::Visual,
        );
    }
    let backend = i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            threading: true,
            renderer_name: Some("software".into()),
            ..Default::default()
        },
    );
    i_slint_core::platform::set_platform(Box::new(backend))?;
    launch(
        Path::new(":memory:"),
        crate::preferred_languages,
        RunMode::Visual,
    )
}

#[cfg(not(target_os = "android"))]
fn desktop_data_directory() -> Result<PathBuf, std::io::Error> {
    if let Some(location) = std::env::var_os("TERMERA_DATA_DIR").filter(|value| !value.is_empty()) {
        return Ok(location.into());
    }
    #[cfg(not(target_os = "windows"))]
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = home().map(|path| path.join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|path| path.join(".local/share")));
    base.map(|path| path.join("Termera")).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Termera data directory unavailable",
        )
    })
}

fn run_smoke(window: &ShellWindow, state: &Gui) -> Result<(), Box<dyn StdError>> {
    window.show()?;
    let outcome = Rc::new(RefCell::new(None));
    let completed = outcome.clone();
    let weak = window.as_weak();
    let gui = state.clone();
    slint::spawn_local(async move {
        if let Some(window) = weak.upgrade() {
            let result = check_window(&window, &gui).await;
            let close = window.hide().map_err(Into::into);
            *completed.borrow_mut() = Some(result.and(close));
            // macOS keeps the loop alive after the window is hidden, so the
            // smoke run must end it explicitly.
            let _ = slint::quit_event_loop();
        }
    })?;
    slint::run_event_loop()?;
    outcome
        .borrow_mut()
        .take()
        .ok_or("window closed before the smoke finished")?
}

#[cfg(all(
    feature = "shell-tests",
    feature = "terminal",
    not(target_os = "android")
))]
fn run_visual_window(window: &ShellWindow, state: &Gui) -> Result<(), Box<dyn StdError>> {
    visual_smoke::run(window, state)
}

async fn check_window(window: &ShellWindow, state: &Gui) -> Result<(), Box<dyn StdError>> {
    #[cfg(feature = "terminal")]
    let terminal_id = {
        let id = state
            .borrow()
            .workspace
            .sessions()
            .next()
            .ok_or("missing preview session")?
            .0
            .id;
        check_terminal_pane(window, state, id).await?;
        id
    };
    #[cfg(all(feature = "shell-tests", not(target_os = "android")))]
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_text().commands.as_str()
        )
        .next()
        .is_some()
    );
    window.invoke_show_commands();
    assert!(window.get_commands_open());
    window.invoke_close_commands();
    window.invoke_close_tab();
    assert_eq!(state.borrow().workspace.tabs().count(), 0);
    assert_eq!(
        state
            .borrow()
            .workspace
            .sessions()
            .next()
            .map(|(_, views)| views),
        Some(0)
    );
    #[cfg(feature = "terminal")]
    assert!(state.borrow().terminals.view_ready(terminal_id).is_none());
    window.invoke_reattach(0);
    assert_eq!(window.get_page(), WINDOW_WORKSPACE);
    assert_eq!(state.borrow().workspace.tabs().count(), 1);
    #[cfg(feature = "terminal")]
    check_terminal_pane(window, state, terminal_id).await?;
    let system_label = window.get_text().workspace;
    save_language(window, state, 2)
        .ok_or("unable to change the language")?
        .await;
    assert_eq!(window.get_text().workspace, "工作区");
    let (app, store, owner) = {
        let shell = state.borrow();
        (shell.app.clone(), shell.store.clone(), shell.owner)
    };
    assert_eq!(
        app.locale_preference(Shell::request(owner)).await?.tag(),
        Some("zh-Hans")
    );
    save_language(window, state, 0)
        .ok_or("unable to restore the system language")?
        .await;
    assert_eq!(window.get_text().workspace, system_label);
    assert_eq!(
        app.locale_preference(Shell::request(owner)).await?.tag(),
        None
    );
    let large = TerminalPreferences {
        font_px: 18,
        history_lines: 1500,
        cursor_shape: 1,
        cursor_blink: true,
    };
    save_display(window, state, large)
        .ok_or("unable to save terminal preferences")?
        .await;
    assert_eq!(window.get_grid_width(), 11);
    assert_eq!(window.get_grid_height(), 22);
    assert_eq!(window.get_cursor_index(), 1);
    assert!(window.get_cursor_blink());
    assert_eq!(
        store.terminal_preferences(Shell::request(owner)).await?,
        large
    );
    save_display(window, state, TerminalPreferences::default())
        .ok_or("unable to restore terminal preferences")?
        .await;
    assert_eq!(window.get_grid_width(), 9);
    assert_eq!(window.get_grid_height(), 18);
    assert_eq!(window.get_cursor_index(), 0);
    assert!(!window.get_cursor_blink());
    let original_ui = state.borrow().settings.appearance().theme();
    save_palette(window, state, 1)
        .ok_or("unable to save terminal palette")?
        .await;
    assert_eq!(window.get_palette_index(), 1);
    let light = store.settings(Shell::request(owner)).await?;
    assert_eq!(
        light.appearance().terminal_theme(),
        &TerminalTheme::Builtin(BuiltinTerminalTheme::TermeraLight)
    );
    assert_eq!(light.appearance().theme(), original_ui);
    save_palette(window, state, 0)
        .ok_or("unable to restore terminal palette")?
        .await;
    assert_eq!(window.get_palette_index(), 0);
    let terminal_theme = state
        .borrow()
        .settings
        .appearance()
        .terminal_theme()
        .clone();
    window.invoke_apply_theme(1);
    save_theme(window, state, 1)
        .ok_or("unable to change the interface theme")?
        .await;
    let stored = store.settings(Shell::request(owner)).await?;
    assert_eq!(stored.appearance().theme(), UiTheme::Light);
    assert_eq!(stored.appearance().terminal_theme(), &terminal_theme);
    let previous_fallback = fallback_index(&state.borrow().text);
    let chinese = supported_languages()
        .position(|tag| tag == "zh-Hans")
        .unwrap();
    save_fallback(window, state, i32::try_from(chinese)?)
        .ok_or("unable to change fallback")?
        .await;
    assert_eq!(state.borrow().text.fallback_language(), "zh-Hans");
    assert_eq!(state.borrow().settings.appearance(), stored.appearance());
    assert_eq!(
        app.locale_preference(Shell::request(owner)).await?.tag(),
        None
    );
    window.invoke_apply_theme(3);
    save_theme(window, state, 3)
        .ok_or("unable to select high contrast")?
        .await;
    let committed = store.settings(Shell::request(owner)).await?;
    assert_eq!(committed.appearance().theme(), UiTheme::HighContrast);
    assert_eq!(committed.appearance().terminal_theme(), &terminal_theme);
    assert_eq!(committed.locale_fallback(), "zh-Hans");
    assert_eq!(committed.keybindings(), stored.keybindings());
    save_fallback(window, state, previous_fallback)
        .ok_or("unable to restore fallback")?
        .await;
    window.invoke_apply_theme(0);
    save_theme(window, state, 0)
        .ok_or("unable to restore the system interface theme")?
        .await;
    assert_eq!(
        store
            .settings(Shell::request(owner))
            .await?
            .appearance()
            .theme(),
        UiTheme::System
    );
    #[cfg(feature = "terminal")]
    check_broadcast(window, state, terminal_id).await?;
    #[cfg(feature = "terminal")]
    check_output_load(window, state, terminal_id).await?;
    #[cfg(all(
        feature = "shell-tests",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    files_view::smoke(window, state).await?;
    #[cfg(all(windows, feature = "terminal"))]
    monitor::smoke(window).await?;
    let frame = window.window().take_snapshot()?;
    assert!(frame.width() > 0 && frame.height() > 0);
    eprintln!(
        "Native shell smoke passed ({}×{})",
        frame.width(),
        frame.height()
    );
    Ok(())
}

#[cfg(feature = "terminal")]
async fn wait_for_terminal(state: &Gui, id: SessionId) -> Result<(), Box<dyn StdError>> {
    let mut ready = state
        .borrow()
        .terminals
        .view_ready(id)
        .ok_or("missing terminal view")?;
    let (elapsed, deadline) = tokio::sync::oneshot::channel();
    slint::Timer::single_shot(Duration::from_secs(5), move || {
        let _ = elapsed.send(());
    });
    tokio::select! {
        displayed = ready.wait_for(|shown| *shown) => { displayed?; }
        _ = deadline => return Err("terminal viewport timed out".into()),
    }
    Ok(())
}

#[cfg(feature = "terminal")]
fn visible_marker(frame: &termera_terminal::Viewport, marker: &str) -> bool {
    // A split or DPI change can reflow an echoed marker across several rows.
    frame
        .rows
        .iter()
        .flat_map(|row| &row.glyphs)
        .map(|glyph| glyph.text.as_str())
        .collect::<String>()
        .contains(marker)
}

#[cfg(feature = "terminal")]
async fn check_output_load(
    window: &ShellWindow,
    state: &Gui,
    id: SessionId,
) -> Result<(), Box<dyn StdError>> {
    use termera_session::CHUNK_BYTES;

    const TRANSFERS: usize = 512;
    const MARKER: &str = "terminal-output-complete";
    let (owner, manager, engine, runtime) = {
        let shell = state.borrow();
        (
            shell.owner,
            shell.terminals.manager().clone(),
            shell.terminals.engine(),
            shell.terminals.runtime().clone(),
        )
    };
    let mut frames = engine.attach(owner, id)?;
    let (started, running) = tokio::sync::oneshot::channel();
    let (interacted, resume) = tokio::sync::oneshot::channel();
    let worker = runtime.spawn(async move {
        let mut chunk = [b'.'; CHUNK_BYTES];
        chunk[..2].copy_from_slice(b"\r\n");
        let produce = async {
            let send = async |bytes: &[u8]| {
                loop {
                    match manager.send_input(owner, id, bytes) {
                        Err(Error::ResourceExhausted) => {
                            tokio::time::sleep(Duration::from_millis(1)).await
                        }
                        result => return result,
                    }
                }
            };
            for _ in 0..TRANSFERS / 2 {
                send(&chunk[..]).await?;
            }
            let _ = started.send(());
            resume.await.map_err(|_| Error::Cancelled)?;
            for _ in 0..TRANSFERS / 2 {
                send(&chunk[..]).await?;
            }
            send(b"\r\nterminal-output-complete").await
        };
        tokio::time::timeout(Duration::from_secs(10), produce)
            .await
            .map_err(|_| Error::DeadlineExceeded)?
    });

    let (elapsed, deadline) = tokio::sync::oneshot::channel();
    slint::Timer::single_shot(Duration::from_secs(12), move || {
        let _ = elapsed.send(());
    });
    let observed = async {
        running.await?;
        window.invoke_show_commands();
        assert!(window.get_search_focused());
        window.invoke_close_commands();
        let _ = interacted.send(());
        frames
            .wait_for(|frame| {
                frame
                    .as_ref()
                    .is_some_and(|frame| visible_marker(frame, MARKER))
            })
            .await?;
        Ok::<_, Box<dyn StdError>>(())
    };
    let result = tokio::select! {
        result = observed => result,
        _ = deadline => Err("the shell stopped responding during terminal output".into()),
    };
    result?;
    worker.await??;
    Ok(())
}

#[cfg(feature = "terminal")]
async fn check_broadcast(
    window: &ShellWindow,
    state: &Gui,
    first: SessionId,
) -> Result<(), Box<dyn StdError>> {
    const MARKER: &str = "broadcast-check";
    let (app, owner, profile) = {
        let shell = state.borrow();
        (
            shell.app.clone(),
            shell.owner,
            shell.profiles[0].profile.id(),
        )
    };
    let second = app
        .open_session(Shell::request(owner), profile, Capability::Terminal)
        .await?;
    let size = slint::LogicalSize::new(1000.0, 700.0);
    window.window().set_size(size);
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::Resized { size });
    assert!(!window.get_compact());
    {
        let mut shell = state.borrow_mut();
        shell
            .workspace
            .open_session(second, Some(SplitDirection::Right))?;
        shell.render_workspace(window);
    }
    wait_for_terminal(state, first).await?;
    wait_for_terminal(state, second.id).await?;
    let panes = state.borrow().workspace.pane_layout(false);
    for pane in panes {
        window.invoke_terminal_broadcast(pane.pane.id as i32, true);
    }
    // Subscribe before dispatch. Check both independent echo streams, even
    // when a layout notification reflows the active view between frames.
    let manager = state.borrow().terminals.manager().clone();
    let mut outputs = [
        manager.subscribe(owner, first)?.output,
        manager.subscribe(owner, second.id)?.output,
    ];
    window.invoke_terminal_committed(window.get_active_pane_id(), MARKER.into());
    let (elapsed, deadline) = tokio::sync::oneshot::channel();
    slint::Timer::single_shot(Duration::from_secs(5), move || {
        let _ = elapsed.send(());
    });
    let verify = async {
        let engine = state.borrow().terminals.engine();
        for (id, output) in [first, second.id].into_iter().zip(&mut outputs) {
            let mut received = Vec::new();
            loop {
                let chunk = output
                    .recv()
                    .await
                    .map_err(|_| "broadcast stream interrupted")?;
                received.extend_from_slice(chunk.bytes());
                if received
                    .windows(MARKER.len())
                    .any(|part| part == MARKER.as_bytes())
                {
                    break;
                }
                let discard = received.len().saturating_sub(MARKER.len() - 1);
                received.drain(..discard);
            }
            let mut frames = engine.attach(owner, id)?;
            frames
                .wait_for(|frame| {
                    frame
                        .as_ref()
                        .is_some_and(|frame| visible_marker(frame, MARKER))
                })
                .await?;
        }
        Ok(())
    };
    tokio::select! {
        result = verify => result,
        _ = deadline => Err("broadcast did not reach both selected panes".into()),
    }
}

#[cfg(feature = "terminal")]
async fn check_terminal_pane(
    window: &ShellWindow,
    state: &Gui,
    id: SessionId,
) -> Result<(), Box<dyn StdError>> {
    use slint::Model;

    wait_for_terminal(state, id).await?;
    let pane = window
        .get_panes()
        .row_data(0)
        .ok_or("missing workspace pane")?;
    let terminal = pane
        .terminal_frames
        .row_data(0)
        .ok_or("missing rendered terminal viewport")?;
    let row = terminal
        .rows
        .row_data(0)
        .ok_or("missing first terminal row")?;
    assert!(row.glyphs.iter().any(|glyph| glyph.content == "界"));
    assert_eq!(pane.id, window.get_active_pane_id());
    search_terminal(window, state, pane.id, "界".into())
        .ok_or("could not search the terminal")?
        .await;
    let mut args = FluentArgs::new();
    args.set("index", 1);
    args.set("count", 1);
    assert_eq!(
        window.get_terminal_search_result(),
        state
            .borrow()
            .text
            .message("shell-terminal-match-position", Some(&args))?
            .as_str(),
    );
    Ok(())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    let result = (|| -> Result<(), Box<dyn StdError>> {
        let directory = app.internal_data_path().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Termera data directory unavailable",
            )
        })?;
        slint::android::init(app.clone())?;
        launch(
            &directory.join("config.sqlite3"),
            android_languages,
            RunMode::Normal,
            app,
        )
    })();
    if let Err(error) = result {
        eprintln!("Termera startup failed ({error})");
    }
}

#[cfg(target_os = "android")]
fn android_languages() -> Vec<String> {
    use jni::{JavaVM, jni_sig, jni_str, objects::JString};
    let read = || -> jni::errors::Result<String> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let locales = env
                .call_static_method(
                    jni_str!("android/os/LocaleList"),
                    jni_str!("getAdjustedDefault"),
                    jni_sig!("()Landroid/os/LocaleList;"),
                    &[],
                )?
                .l()?;
            let tags = env
                .call_method(
                    locales,
                    jni_str!("toLanguageTags"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            JString::cast_local(env, tags)?.try_to_string(env)
        })
    };
    let tags = read().unwrap_or_default();
    crate::android_preferred_languages(&tags)
        .map(str::to_owned)
        .collect()
}

/// Which ZMODEM command the palette offers, if any. Receiving needs a focused
/// terminal pane and a local folder to publish into.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_actions(
    armed: Option<ZmodemDirection>,
    terminal: Option<SessionId>,
    has_folder: bool,
    files: Vec<(String, FilePath)>,
) -> Vec<ZmodemAction> {
    if armed.is_some() {
        return vec![ZmodemAction::Cancel];
    }
    let Some(id) = terminal else {
        return Vec::new();
    };
    if !has_folder {
        return Vec::new();
    }
    let mut actions = vec![ZmodemAction::Receive(id)];
    if !files.is_empty() {
        actions.push(ZmodemAction::Send(id, files));
    }
    actions
}

#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
enum ZmodemAction {
    Receive(SessionId),
    Send(SessionId, Vec<(String, FilePath)>),
    Cancel,
}

/// The pane the user is working in, when it runs a terminal session.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn active_terminal(workspace: &Workspace, window: &ShellWindow) -> Option<SessionId> {
    workspace
        .pane_layout(window.get_compact())
        .into_iter()
        .find(|item| item.active && workspace.is_terminal(item.pane.session))
        .map(|item| item.pane.session)
}

/// Arms one ZMODEM receive for the focused session. The file lands in the
/// folder the Files pane has open, so no second picker is involved.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_arm(window: &ShellWindow, state: &Gui, id: SessionId) {
    let (owner, runtime, engine, files) = {
        let shell = state.borrow();
        if shell.zmodem.is_some() {
            return;
        }
        let Some(files) = shell.files.local_root() else {
            window.set_status(shell.message("terminal-zmodem-no-folder"));
            return;
        };
        (
            shell.owner,
            shell.terminals.runtime().clone(),
            shell.terminals.engine(),
            files,
        )
    };
    let cancel = CancellationToken::new();
    let sink = Box::new(zmodem::LocalSink::new(files, owner, runtime));
    let stop = cancel.clone();
    let weak = window.as_weak();
    let gui = state.clone();
    // Arming only enqueues on the terminal thread and waits for its reply, so it
    // runs on the UI executor and keeps the engine on its creating thread.
    if slint::spawn_local(async move {
        let result = engine.arm_zmodem(owner, id, sink, stop).await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut shell = gui.borrow_mut();
        match result {
            Ok(status) => {
                window.set_status(shell.message("terminal-zmodem-waiting"));
                shell.zmodem = Some(ZmodemTransfer {
                    session: id,
                    direction: ZmodemDirection::Receive,
                    cancel,
                    status,
                    name: None,
                    files: 1,
                });
                drop(shell);
                watch_zmodem(&window, &gui);
            }
            Err(error) => shell.report(&window, error),
        }
    })
    .is_err()
    {
        window.set_status(state.borrow().message("shell-failed"));
    }
}

/// Arms one ZMODEM send for the file selected in the local pane.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_send(window: &ShellWindow, state: &Gui, id: SessionId, files: Vec<(String, FilePath)>) {
    let (owner, runtime, engine, root) = {
        let shell = state.borrow();
        if shell.zmodem.is_some() || files.is_empty() {
            return;
        }
        let Some(root) = shell.files.local_root() else {
            window.set_status(shell.message("terminal-zmodem-no-folder"));
            return;
        };
        (
            shell.owner,
            shell.terminals.runtime().clone(),
            shell.terminals.engine(),
            root,
        )
    };
    let count = files.len() as u32;
    let name = files[0].0.clone();
    let opened = runtime.spawn(async move {
        let mut batch = Vec::with_capacity(files.len());
        for (name, path) in files {
            let cancelled = || false;
            let request =
                RequestContext::new(owner, Instant::now() + Duration::from_secs(30), &cancelled);
            let source = root.open_read(request, &path).await?;
            batch.push(ZmodemFile::new(
                name,
                Box::new(source) as Box<dyn crate::domain::files::FileReader>,
            ));
        }
        Ok::<_, Error>(batch)
    });
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let weak = window.as_weak();
    let gui = state.clone();
    if slint::spawn_local(async move {
        let batch = match opened.await {
            Ok(Ok(batch)) => batch,
            Ok(Err(error)) => {
                let Some(window) = weak.upgrade() else { return };
                gui.borrow().report(&window, error);
                return;
            }
            Err(_) => {
                let Some(window) = weak.upgrade() else { return };
                let shell = gui.borrow();
                window.set_status(shell.message("terminal-zmodem-failed"));
                return;
            }
        };
        let result = engine.arm_zmodem_send(owner, id, batch, stop).await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut shell = gui.borrow_mut();
        match result {
            Ok(status) => {
                window.set_status(shell.message("terminal-zmodem-waiting"));
                shell.zmodem = Some(ZmodemTransfer {
                    session: id,
                    direction: ZmodemDirection::Send,
                    cancel,
                    status,
                    name: Some(name),
                    files: count,
                });
                drop(shell);
                watch_zmodem(&window, &gui);
            }
            Err(error) => shell.report(&window, error),
        }
    })
    .is_err()
    {
        window.set_status(state.borrow().message("shell-failed"));
    }
}

#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_cancel(window: &ShellWindow, state: &Gui) {
    let mut shell = state.borrow_mut();
    let Some(armed) = shell.zmodem.take() else {
        return;
    };
    armed.cancel.cancel();
    let engine = shell.terminals.engine();
    let _ = match armed.direction {
        ZmodemDirection::Receive => engine.disarm_zmodem(shell.owner, armed.session),
        ZmodemDirection::Send => engine.disarm_zmodem_send(shell.owner, armed.session),
    };
    window.set_status(shell.message("terminal-zmodem-cancelled"));
    shell.render_workspace(window);
}

/// Mirrors the receive state into the status line until the transfer ends.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn watch_zmodem(window: &ShellWindow, gui: &Gui) {
    let Some(mut status) = gui
        .borrow()
        .zmodem
        .as_ref()
        .map(|armed| armed.status.clone())
    else {
        return;
    };
    let weak = window.as_weak();
    let state = gui.clone();
    if slint::spawn_local(async move {
        loop {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let current = status.borrow_and_update().clone();
            let finished = {
                let mut shell = state.borrow_mut();
                let finished = zmodem_status(&mut shell, &current);
                window.set_status(zmodem_message(&shell, &current));
                finished
            };
            if finished {
                break;
            }
            if status.changed().await.is_err() {
                break;
            }
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut shell = state.borrow_mut();
        shell.zmodem = None;
        shell.render_workspace(&window);
    })
    .is_err()
    {
        window.set_status(gui.borrow().message("shell-failed"));
    }
}

/// Records the received name and reports whether the transfer has ended.
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_status(shell: &mut Shell, status: &ZmodemStatus) -> bool {
    if let (Some(armed), ZmodemStatus::Receiving { name, .. }) = (&mut shell.zmodem, status) {
        armed.name = Some(name.clone());
    }
    matches!(
        status,
        ZmodemStatus::Completed | ZmodemStatus::Failed(_) | ZmodemStatus::Cancelled
    )
}

#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn zmodem_message(shell: &Shell, status: &ZmodemStatus) -> SharedString {
    let name = shell
        .zmodem
        .as_ref()
        .and_then(|armed| armed.name.clone())
        .unwrap_or_default();
    match status {
        ZmodemStatus::Idle | ZmodemStatus::Waiting => shell.message("terminal-zmodem-waiting"),
        ZmodemStatus::Receiving { bytes, .. } => {
            let mut arguments = FluentArgs::new();
            arguments.set("name", name);
            arguments.set("bytes", bytes.to_string());
            shell
                .text
                .message("terminal-zmodem-receiving", Some(&arguments))
                .expect("embedded translations")
                .into()
        }
        ZmodemStatus::Sending { bytes, .. } => {
            let mut arguments = FluentArgs::new();
            arguments.set("name", name);
            arguments.set("bytes", bytes.to_string());
            shell
                .text
                .message("terminal-zmodem-sending", Some(&arguments))
                .expect("embedded translations")
                .into()
        }
        ZmodemStatus::Completed => {
            let mut arguments = FluentArgs::new();
            arguments.set("name", name);
            let batch = shell.zmodem.as_ref().is_some_and(|armed| armed.files > 1);
            let key = match shell.zmodem.as_ref().map(|armed| armed.direction) {
                Some(ZmodemDirection::Send) if batch => "terminal-zmodem-sent-many",
                Some(ZmodemDirection::Send) => "terminal-zmodem-sent",
                _ => "terminal-zmodem-completed",
            };
            if batch {
                let files = shell.zmodem.as_ref().map_or(0, |armed| armed.files) as i32;
                arguments.set("count", files);
            }
            shell
                .text
                .message(key, Some(&arguments))
                .expect("embedded translations")
                .into()
        }
        ZmodemStatus::Failed(Error::Conflict) => shell.message("terminal-zmodem-conflict"),
        ZmodemStatus::Failed(_) => shell.message("terminal-zmodem-failed"),
        ZmodemStatus::Cancelled => shell.message("terminal-zmodem-cancelled"),
    }
}

#[cfg(all(test, feature = "shell-tests", not(target_os = "android")))]
mod tests {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    use super::*;

    fn draft(protocol: i32, address: &str) -> ConnectionDraft {
        ConnectionDraft {
            protocol,
            address: address.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_shell_picker_appears_only_when_the_host_offers_a_choice() {
        let kinds = local_shell_kinds();
        if cfg!(windows) {
            // Default resolves to PowerShell, so only cmd adds a real choice.
            assert_eq!(kinds, [LocalShellKind::Default, LocalShellKind::Cmd]);
        } else {
            // Default already is bash, so there is nothing to pick.
            assert_eq!(kinds, [LocalShellKind::Default]);
        }
        assert_eq!(shell_choice(0), LocalShellKind::Default);
        assert_eq!(shell_choice(99), LocalShellKind::Default);
    }

    #[cfg(feature = "terminal")]
    #[test]
    fn smoke_output_can_wrap_across_narrow_terminal_rows() {
        use termera_terminal::{Screen, ghostty::Limits};
        let mut screen = Screen::new(8, 6, Limits::default()).unwrap();
        let now = Instant::now();
        screen.ingest(b"terminal-output-complete", now).unwrap();
        let frame = screen.viewport(now).unwrap().unwrap();
        assert!(visible_marker(&frame, "terminal-output-complete"));
        assert!(!visible_marker(&frame, "terminal-output-missing"));
    }

    #[test]
    fn editing_ipv6_preserves_the_original_endpoint() {
        let saved = ConnectionProfile::new(
            ConnectionId::new(1).unwrap(),
            "Test".into(),
            connection_target(&draft(0, "[2001:db8::3]:2223")).unwrap(),
            None,
        )
        .unwrap();
        let (protocol, address, ..) = edit_fields(&saved);
        assert_eq!(
            &connection_target(&draft(protocol, &address)).unwrap(),
            saved.target()
        );
    }

    #[test]
    fn saved_ssh_endpoints_preserve_ipv6_and_explicit_ports() {
        // A local shell is its own protocol; SSH requires a host.
        assert_eq!(
            connection_target(&draft(4, "")),
            Ok(ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default
            })
        );
        assert_eq!(connection_target(&draft(0, "")), Err(Error::InvalidInput));
        for (address, host, port) in [
            ("server.example", "server.example", 22),
            ("server.example:2222", "server.example", 2222),
            ("2001:db8::3", "2001:db8::3", 22),
            ("[2001:db8::3]:2223", "2001:db8::3", 2223),
        ] {
            assert_eq!(
                connection_target(&draft(0, address)),
                Ok(ConnectionTarget::Ssh {
                    host: host.into(),
                    port: NonZeroU16::new(port).unwrap(),
                    username: None,
                })
            );
        }
        assert_eq!(
            connection_target(&ConnectionDraft {
                username: "operator".into(),
                ..draft(0, "server.example:2222")
            }),
            Ok(ConnectionTarget::Ssh {
                host: "server.example".into(),
                port: NonZeroU16::new(2222).unwrap(),
                username: Some("operator".into()),
            })
        );
        for address in [
            "server.example:0",
            "server.example:",
            "[::1]:x",
            "[server.example]:22",
        ] {
            assert_eq!(
                connection_target(&draft(0, address)),
                Err(Error::InvalidInput)
            );
        }
    }

    #[cfg(all(
        feature = "terminal",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    #[test]
    fn zmodem_actions_need_a_terminal_and_a_local_folder() {
        let id = SessionId::new(1).unwrap();
        let selected = || vec![("report.txt".to_owned(), FilePath::default())];
        assert!(matches!(
            zmodem_actions(None, Some(id), true, Vec::new()).as_slice(),
            [ZmodemAction::Receive(_)]
        ));
        let both = zmodem_actions(None, Some(id), true, selected());
        assert_eq!(both.len(), 2);
        assert!(matches!(&both[1], ZmodemAction::Send(_, files) if files.len() == 1));
        assert!(zmodem_actions(None, None, true, selected()).is_empty());
        assert!(zmodem_actions(None, Some(id), false, selected()).is_empty());
        assert!(matches!(
            zmodem_actions(Some(ZmodemDirection::Receive), None, false, Vec::new()).as_slice(),
            [ZmodemAction::Cancel]
        ));
    }

    #[test]
    fn saved_file_endpoints_keep_their_protocol_details() {
        let ftp = ConnectionDraft {
            protocol: 1,
            address: "ftp.example".into(),
            username: "operator".into(),
            explicit_tls: true,
            ..Default::default()
        };
        assert_eq!(
            connection_target(&ftp),
            Ok(ConnectionTarget::Ftp {
                host: "ftp.example".into(),
                port: NonZeroU16::new(21).unwrap(),
                username: "operator".into(),
                explicit_tls: true,
            })
        );
        assert_eq!(
            connection_target(&ConnectionDraft {
                port: "2121".into(),
                ..ftp.clone()
            }),
            Ok(ConnectionTarget::Ftp {
                host: "ftp.example".into(),
                port: NonZeroU16::new(2121).unwrap(),
                username: "operator".into(),
                explicit_tls: true,
            })
        );
        assert_eq!(
            connection_target(&ConnectionDraft {
                port: "0".into(),
                ..ftp
            }),
            Err(Error::InvalidInput)
        );

        assert_eq!(
            connection_target(&ConnectionDraft {
                protocol: 2,
                address: "https://dav.example/files/".into(),
                username: "operator".into(),
                ..Default::default()
            }),
            Ok(ConnectionTarget::WebDav {
                url: "https://dav.example/files/".into(),
                username: "operator".into(),
            })
        );
        assert_eq!(
            connection_target(&ConnectionDraft {
                protocol: 3,
                address: "https://s3.example".into(),
                username: "access-key".into(),
                region: "eu-west-2".into(),
                bucket: "backups".into(),
                prefix: "logs/2026".into(),
                ..Default::default()
            }),
            Ok(ConnectionTarget::S3 {
                endpoint: "https://s3.example".into(),
                region: "eu-west-2".into(),
                bucket: "backups".into(),
                prefix: "logs/2026".into(),
                access_key: "access-key".into(),
            })
        );
        assert_eq!(
            connection_target(&draft(9, "server.example")),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn files_switch_between_dual_pane_and_compact_navigation() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_files_title("Files".into());
        window.set_file_strings(FileStrings {
            left_pane: "Left pane".into(),
            right_pane: "Right pane".into(),
            entries: "Folder entries".into(),
            ..Default::default()
        });
        window.set_files_left_rows(model([FileRow {
            name: "left.txt".into(),
            ..Default::default()
        }]));
        window.set_files_right_rows(model([FileRow {
            name: "right.txt".into(),
            ..Default::default()
        }]));
        window.set_files_local_mounted(true);
        window.set_files_mounted(true);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        // The expanded Files page remains available for dual-pane transfers.
        window.set_page(WINDOW_FILES);
        assert_eq!(window.get_page(), WINDOW_FILES);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&window, "Folder entries").count(),
            2
        );

        window
            .window()
            .set_size(slint::LogicalSize::new(360.0, 660.0));
        assert!(window.get_compact());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&window, "Folder entries").count(),
            1
        );
        ElementHandle::find_by_accessible_label(&window, "Right pane")
            .next()
            .expect("compact right pane button")
            .invoke_accessible_default_action();
        assert!(
            ElementHandle::find_by_accessible_label(&window, "right.txt")
                .next()
                .is_some()
        );
        assert!(
            ElementHandle::find_by_accessible_label(&window, "left.txt")
                .next()
                .is_none()
        );

        let selection = Rc::new(std::cell::Cell::new(None));
        let selected = selection.clone();
        window.on_files_select(move |side, row| selected.set(Some((side, row))));
        window
            .window()
            .dispatch_event_with_result(WindowEvent::KeyPressed {
                text: Key::DownArrow.into(),
            })
            .unwrap();
        assert_eq!(selection.get(), Some((1, 0)));
        assert_eq!(window.get_files_right_selected(), -1);

        window.set_files_copying(true);
        window.set_files_copy_label("Copying right.txt".into());
        window.set_files_queue_label("2 waiting".into());
        window.set_files_clear_queue_label("Clear queue".into());
        let cleared = Rc::new(std::cell::Cell::new(false));
        let notified = cleared.clone();
        window.on_files_clear_queue(move || notified.set(true));
        ElementHandle::find_by_accessible_label(&window, "Clear queue")
            .next()
            .expect("compact queue action")
            .invoke_accessible_default_action();
        assert!(cleared.get());

        window.set_files_notice("Previous copy timed out".into());
        window.set_files_notice_error(true);
        window.set_files_retry_label("Retry copy".into());
        window.set_files_retry_available(true);
        let retried = Rc::new(std::cell::Cell::new(false));
        let notified = retried.clone();
        window.on_files_retry(move || notified.set(true));
        ElementHandle::find_by_accessible_label(&window, "Retry copy")
            .next()
            .expect("compact retry action")
            .invoke_accessible_default_action();
        assert!(retried.get());
        assert!(!window.get_files_discard_partial_available());
        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        window.set_files_retry_label("Resume transfer".into());
        window.set_files_discard_partial_label("Discard partial".into());
        window.set_files_discard_partial_available(true);
        let discarded = Rc::new(std::cell::Cell::new(false));
        let notified = discarded.clone();
        window.on_files_discard_partial(move || notified.set(true));
        retried.set(false);
        for (label, called) in [
            ("Resume transfer", &retried),
            ("Discard partial", &discarded),
        ] {
            let action = ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .expect("compact transfer action");
            let origin = action.absolute_position();
            let size = action.size();
            assert!(origin.x >= 0.0 && origin.x + size.width <= 320.0, "{label}");
            window.set_files_busy(true);
            assert_eq!(action.accessible_enabled(), Some(false));
            window.set_files_busy(false);
            pointer_click(&window, &action);
            assert!(called.get(), "{label}");
        }

        window.set_files_remote_peer("Example SSH".into());
        window.set_files_local_mounted(false);
        assert!(
            ElementHandle::find_by_accessible_label(&window, "right.txt")
                .next()
                .is_some()
        );
        assert!(
            ElementHandle::find_by_accessible_label(&window, "left.txt")
                .next()
                .is_none()
        );
    }

    #[test]
    fn compact_file_actions_target_the_visible_pane_and_accept_keyboard_input() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_text(ShellStrings {
            cancel: "Cancel".into(),
            ..Default::default()
        });
        window.set_file_strings(FileStrings {
            right_pane: "Right pane".into(),
            ..Default::default()
        });
        window.set_files_entry_text(FilesEntryStrings {
            create: "New folder".into(),
            rename: "Rename".into(),
            delete: "Delete".into(),
            name: "Name".into(),
        });
        window.set_files_right_rows(model([FileRow {
            name: "remote.txt".into(),
            ..Default::default()
        }]));
        window.set_files_mounted(true);
        window.set_files_local_mounted(true);
        window.set_files_right_can_rename(true);
        window.set_page(WINDOW_FILES);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(360.0, 660.0));

        let control = |label| {
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .expect("file control")
        };
        control("Right pane").invoke_accessible_default_action();
        assert_eq!(control("remote.txt").size().height, 48.);
        let requested = Rc::new(std::cell::Cell::new(None));
        let recorded = requested.clone();
        window.on_files_entry_request(move |side, action| recorded.set(Some((side, action))));
        let rename = control("Rename");
        assert_eq!(rename.accessible_enabled(), Some(false));
        rename.invoke_accessible_default_action();
        assert_eq!(requested.get(), None);
        control("New folder").invoke_accessible_default_action();
        assert_eq!(requested.get(), Some((1, 1)));

        window.set_files_right_selected(0);
        window.set_files_right_selection(model([true]));
        window.set_files_right_selection_count(1);
        let press = |key: Key| {
            window
                .window()
                .dispatch_event_with_result(WindowEvent::KeyPressed { text: key.into() })
                .unwrap();
        };
        press(Key::F2);
        assert_eq!(requested.get(), Some((1, 2)));

        let confirmed = Rc::new(RefCell::new(None));
        let recorded = confirmed.clone();
        window.on_files_entry_confirm(move |name| *recorded.borrow_mut() = Some(name));
        window.set_files_entry_name("renamed.txt".into());
        window.set_files_entry_action(2);
        control("Name");
        press(Key::Return);
        assert_eq!(confirmed.borrow().as_deref(), Some("renamed.txt"));

        let cancelled = Rc::new(std::cell::Cell::new(false));
        let recorded = cancelled.clone();
        window.on_files_entry_cancel(move || recorded.set(true));
        window.set_files_entry_action(3);
        window.set_files_entry_label("Delete remote.txt?".into());
        press(Key::Escape);
        assert!(cancelled.get());
    }

    fn pointer_click(window: &ShellWindow, element: &ElementHandle) {
        let origin = element.absolute_position();
        let size = element.size();
        let position =
            slint::LogicalPosition::new(origin.x + size.width * 0.5, origin.y + size.height * 0.5);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
    }

    fn with_modifier(window: &ShellWindow, modifier: Key, action: impl FnOnce()) {
        window.window().dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        action();
        window.window().dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
    }

    #[test]
    fn files_wide_panes_dispatch_mouse_and_keyboard_multi_selection_independently() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_text(ShellStrings {
            cancel: "Cancel".into(),
            ..Default::default()
        });
        window.set_file_strings(FileStrings {
            left_pane: "Left pane".into(),
            right_pane: "Right pane".into(),
            entries: "Folder entries".into(),
            directory: "Folder".into(),
            file: "File".into(),
            open: "Open folder".into(),
            copy_to_other: "Copy to other pane".into(),
            cancel: "Cancel copy".into(),
            ..Default::default()
        });
        window.set_files_remote_text(FilesRemoteStrings {
            upload: "Upload".into(),
            download: "Download".into(),
            ..Default::default()
        });
        window.set_files_entry_text(FilesEntryStrings {
            create: "New folder".into(),
            rename: "Rename".into(),
            delete: "Delete".into(),
            name: "Name".into(),
        });
        window.set_files_selection_text(FilesSelectionStrings {
            multi_select: "Multi-select".into(),
            select_all: "Select all".into(),
            clear: "Clear selection".into(),
        });
        window.set_files_remote_peer("Remote host".into());
        window.set_files_left_rows(model([
            FileRow {
                name: "subdir".into(),
                directory: true,
                ..Default::default()
            },
            FileRow {
                name: "alpha.txt".into(),
                ..Default::default()
            },
            FileRow {
                name: "beta.txt".into(),
                ..Default::default()
            },
            FileRow {
                name: "gamma.txt".into(),
                ..Default::default()
            },
        ]));
        window.set_files_right_rows(model([
            FileRow {
                name: "remote-a.txt".into(),
                ..Default::default()
            },
            FileRow {
                name: "remote-b.txt".into(),
                ..Default::default()
            },
        ]));
        window.set_files_local_mounted(true);
        window.set_files_mounted(true);
        window.set_files_left_can_rename(true);
        window.set_files_right_can_rename(true);
        window.set_page(WINDOW_FILES);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        assert!(!window.get_compact());
        assert!(
            ElementHandle::find_by_accessible_label(&window, "Multi-select")
                .next()
                .is_none()
        );

        let single = Rc::new(std::cell::Cell::new(None));
        let single_recorded = single.clone();
        window.on_files_select(move |side, row| single_recorded.set(Some((side, row))));

        let changed = Rc::new(std::cell::Cell::new(None));
        let changed_recorded = changed.clone();
        window.on_files_change_selection(move |side, row, action| {
            changed_recorded.set(Some((side, row, action)));
        });

        let item = |label| {
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .unwrap_or_else(|| panic!("missing accessible element {label}"))
        };

        pointer_click(&window, &item("alpha.txt"));
        assert_eq!(single.take(), Some((0, 1)));
        assert_eq!(changed.take(), None);
        assert_eq!(window.get_files_left_selected(), -1);

        // Short selection mask treats out-of-bounds rows as unselected.
        window.set_files_left_selected(1);
        window.set_files_left_selection(model([false, true]));
        window.set_files_left_selection_count(1);
        window.set_files_left_selection_label("1 selected".into());
        assert_eq!(item("alpha.txt").accessible_item_selected(), Some(true));
        assert_eq!(item("gamma.txt").accessible_item_selected(), Some(false));

        with_modifier(&window, Key::Control, || {
            pointer_click(&window, &item("gamma.txt"));
        });
        assert_eq!(single.take(), None);
        assert_eq!(changed.take(), Some((0, 3, FileSelectionAction::Toggle)));

        with_modifier(&window, Key::Shift, || {
            pointer_click(&window, &item("beta.txt"));
        });
        assert_eq!(single.take(), None);
        assert_eq!(changed.take(), Some((0, 2, FileSelectionAction::Range)));

        // Multi-selection disables F2/Rename and never opens a non-cursor directory on Enter.
        window.set_files_left_selected(1);
        window.set_files_left_selection(model([true, true, false, false]));
        window.set_files_left_selection_count(2);
        window.set_files_left_selection_label("2 selected".into());
        window.set_files_left_copy_available(false);
        assert!(
            ElementHandle::find_by_accessible_label(&window, "2 selected")
                .next()
                .is_some()
        );
        let left_rename = ElementHandle::find_by_accessible_label(&window, "Rename")
            .next()
            .expect("left rename button");
        assert_eq!(left_rename.accessible_enabled(), Some(false));
        let left_open = ElementHandle::find_by_accessible_label(&window, "Open folder")
            .next()
            .expect("left open button");
        assert_eq!(left_open.accessible_enabled(), Some(false));

        let entry_requested = Rc::new(std::cell::Cell::new(None));
        let entry_recorded = entry_requested.clone();
        window.on_files_entry_request(move |side, action| entry_recorded.set(Some((side, action))));
        let navigated = Rc::new(std::cell::Cell::new(None));
        let nav_recorded = navigated.clone();
        window.on_files_navigate(move |side, row| nav_recorded.set(Some((side, row))));

        let press_text = |text: SharedString| {
            window
                .window()
                .dispatch_event_with_result(WindowEvent::KeyPressed { text })
                .unwrap();
        };
        press_text(Key::F2.into());
        assert_eq!(entry_requested.take(), None);
        press_text(Key::Return.into());
        assert_eq!(navigated.take(), None);

        // Ctrl+Up moves focus cursor to subdir without altering selection; Enter opens cursor only.
        with_modifier(&window, Key::Control, || {
            press_text(Key::UpArrow.into());
        });
        assert_eq!(changed.take(), Some((0, 0, FileSelectionAction::Focus)));
        window.set_files_left_selected(0);
        assert_eq!(left_open.accessible_enabled(), Some(true));
        press_text(Key::Return.into());
        assert_eq!(navigated.take(), Some((0, 0)));

        // Shift+Down extends range, Space toggles cursor, Ctrl+A selects all loaded rows.
        with_modifier(&window, Key::Shift, || {
            press_text(Key::DownArrow.into());
        });
        assert_eq!(changed.take(), Some((0, 1, FileSelectionAction::Range)));
        window.set_files_left_selected(2);
        press_text(" ".into());
        assert_eq!(changed.take(), Some((0, 2, FileSelectionAction::Toggle)));
        with_modifier(&window, Key::Control, || {
            press_text("a".into());
        });
        assert_eq!(changed.take(), Some((0, -1, FileSelectionAction::All)));

        window.set_files_left_selection(model([true, true, true, true]));
        window.set_files_left_selection_count(4);
        window.set_files_left_selection_label("4 selected".into());
        let left_select_all = ElementHandle::find_by_accessible_label(&window, "Select all")
            .next()
            .expect("left select all");
        let left_clear = ElementHandle::find_by_accessible_label(&window, "Clear selection")
            .next()
            .expect("left clear selection");
        assert_eq!(left_select_all.accessible_enabled(), Some(false));
        assert_eq!(left_clear.accessible_enabled(), Some(true));

        // F6 switches active pane while keeping Left pane selection and per-pane copy availability.
        press_text(Key::F6.into());
        press_text(Key::DownArrow.into());
        assert_eq!(single.take(), Some((1, 0)));
        assert_eq!(item("alpha.txt").accessible_item_selected(), Some(true));
        assert!(
            ElementHandle::find_by_accessible_label(&window, "4 selected")
                .next()
                .is_some()
        );

        window.set_files_right_selected(0);
        window.set_files_right_selection(model([true, false]));
        window.set_files_right_selection_count(1);
        window.set_files_right_selection_label("1 selected".into());
        window.set_files_left_copy_available(false);
        window.set_files_right_copy_available(true);
        assert_eq!(item("Upload").accessible_enabled(), Some(false));
        assert_eq!(item("Download").accessible_enabled(), Some(true));
        let copied = Rc::new(std::cell::Cell::new(None));
        let copied_recorded = copied.clone();
        window.on_files_copy(move |side| copied_recorded.set(Some(side)));
        pointer_click(&window, &item("Download"));
        assert_eq!(copied.take(), Some(1));

        // Clicking Delete on Left pane reads Left side and focuses Cancel by default in confirmation.
        let left_delete = ElementHandle::find_by_accessible_label(&window, "Delete")
            .next()
            .expect("left delete button");
        pointer_click(&window, &left_delete);
        assert_eq!(entry_requested.take(), Some((0, 3)));
        let delete_cancelled = Rc::new(std::cell::Cell::new(false));
        let cancel_recorded = delete_cancelled.clone();
        window.on_files_entry_cancel(move || cancel_recorded.set(true));
        let delete_confirmed = Rc::new(std::cell::Cell::new(false));
        let confirm_recorded = delete_confirmed.clone();
        window.on_files_entry_confirm(move |_| confirm_recorded.set(true));
        window.set_files_entry_label("Delete 4 items?".into());
        window.set_files_entry_action(3);
        press_text(Key::Return.into());
        assert!(delete_cancelled.take());
        assert!(!delete_confirmed.get());
        assert_eq!(navigated.take(), None);
        window.set_files_entry_action(0);

        // Escape cancels active copy first; once idle, Escape clears the active pane selection.
        window.set_files_copying(true);
        let copy_cancelled = Rc::new(std::cell::Cell::new(false));
        let copy_cancel_recorded = copy_cancelled.clone();
        window.on_files_cancel(move || copy_cancel_recorded.set(true));
        press_text(Key::Escape.into());
        assert!(copy_cancelled.take());
        assert_eq!(changed.take(), None);

        window.set_files_copying(false);
        press_text(Key::Escape.into());
        assert_eq!(changed.take(), Some((0, -1, FileSelectionAction::Clear)));
    }

    #[test]
    fn compact_touch_multi_select_toggles_entries_and_clears_cleanly() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_file_strings(FileStrings {
            left_pane: "Left pane".into(),
            right_pane: "Right pane".into(),
            entries: "Folder entries".into(),
            open: "Open folder".into(),
            copy_to_other: "Copy to other pane".into(),
            ..Default::default()
        });
        window.set_files_entry_text(FilesEntryStrings {
            create: "New folder".into(),
            rename: "Rename".into(),
            delete: "Delete".into(),
            name: "Name".into(),
        });
        window.set_files_selection_text(FilesSelectionStrings {
            multi_select: "Multi-select".into(),
            select_all: "Select all".into(),
            clear: "Clear selection".into(),
        });
        window.set_files_left_rows(model([
            FileRow {
                name: "docs".into(),
                directory: true,
                ..Default::default()
            },
            FileRow {
                name: "alpha.txt".into(),
                ..Default::default()
            },
            FileRow {
                name: "beta.txt".into(),
                ..Default::default()
            },
        ]));
        window.set_files_local_mounted(true);
        window.set_files_mounted(true);
        window.set_files_left_can_rename(true);
        window.set_page(WINDOW_FILES);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        assert!(window.get_compact());

        let item = |label| {
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .unwrap_or_else(|| panic!("missing compact element {label}"))
        };

        let single = Rc::new(std::cell::Cell::new(None));
        let single_recorded = single.clone();
        window.on_files_select(move |side, row| single_recorded.set(Some((side, row))));

        let changed = Rc::new(std::cell::Cell::new(None));
        let changed_recorded = changed.clone();
        window.on_files_change_selection(move |side, row, action| {
            changed_recorded.set(Some((side, row, action)));
        });

        let navigated = Rc::new(std::cell::Cell::new(None));
        let nav_recorded = navigated.clone();
        window.on_files_navigate(move |side, row| nav_recorded.set(Some((side, row))));

        let toggle_button = item("Multi-select");
        assert_eq!(toggle_button.accessible_checked(), Some(false));
        assert_eq!(item("Clear selection").accessible_enabled(), Some(false));
        assert_eq!(item("Select all").accessible_enabled(), Some(true));

        pointer_click(&window, &toggle_button);
        assert_eq!(toggle_button.accessible_checked(), Some(true));

        pointer_click(&window, &item("alpha.txt"));
        assert_eq!(single.take(), None);
        assert_eq!(changed.take(), Some((0, 1, FileSelectionAction::Toggle)));

        // Rapid second tap on a folder in multi-select mode toggles instead of opening it.
        pointer_click(&window, &item("docs"));
        pointer_click(&window, &item("docs"));
        assert_eq!(single.take(), None);
        assert_eq!(navigated.take(), None);
        assert_eq!(changed.take(), Some((0, 0, FileSelectionAction::Toggle)));

        window.set_files_left_selected(1);
        window.set_files_left_selection(model([false, true, true]));
        window.set_files_left_selection_count(2);
        window.set_files_left_selection_label("2 selected".into());
        assert!(
            ElementHandle::find_by_accessible_label(&window, "2 selected")
                .next()
                .is_some()
        );
        assert_eq!(item("Rename").accessible_enabled(), Some(false));
        assert_eq!(item("Delete").accessible_enabled(), Some(true));
        assert_eq!(item("Clear selection").accessible_enabled(), Some(true));

        // Exiting Multi-select restores single-tap selection.
        pointer_click(&window, &toggle_button);
        assert_eq!(toggle_button.accessible_checked(), Some(false));
        pointer_click(&window, &item("alpha.txt"));
        assert_eq!(single.take(), Some((0, 1)));
        assert_eq!(changed.take(), None);

        // Select all and Clear selection work via touch controls and exit multi-select cleanly.
        pointer_click(&window, &toggle_button);
        assert_eq!(toggle_button.accessible_checked(), Some(true));
        pointer_click(&window, &item("Select all"));
        assert_eq!(changed.take(), Some((0, -1, FileSelectionAction::All)));
        pointer_click(&window, &item("Clear selection"));
        assert_eq!(changed.take(), Some((0, -1, FileSelectionAction::Clear)));
        assert_eq!(toggle_button.accessible_checked(), Some(false));
    }

    #[test]
    fn compact_file_preview_switches_edit_mode_and_restores_pane_focus() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        assert!(!window.get_files_preview_can_save_original());
        window.set_files_supported(true);
        window.set_file_strings(FileStrings {
            left_pane: "Left pane".into(),
            right_pane: "Right pane".into(),
            entries: "Folder entries".into(),
            go_up: "Parent folder".into(),
            open: "Open folder".into(),
            refresh: "Refresh".into(),
            copy_to_other: "Copy to other pane".into(),
            working: "Loading files…".into(),
            ..Default::default()
        });
        window.set_files_entry_text(FilesEntryStrings {
            create: "New folder".into(),
            rename: "Rename".into(),
            delete: "Delete".into(),
            name: "Name".into(),
        });
        window.set_files_preview_strings(FilesPreviewStrings {
            preview: "Preview".into(),
            close: "Close preview".into(),
            edit: "Edit a copy".into(),
            edit_original: "Edit".into(),
            save: "Save copy".into(),
            save_original: "Save original".into(),
            discard: "Discard draft".into(),
            name: "New file name".into(),
            content: "File content".into(),
        });
        window.set_files_left_rows(model([FileRow {
            name: "left.txt".into(),
            ..Default::default()
        }]));
        window.set_files_right_rows(model([FileRow {
            name: "notes.txt".into(),
            ..Default::default()
        }]));
        window.set_files_local_mounted(true);
        window.set_files_mounted(true);
        window.set_files_right_can_rename(true);
        window.set_page(WINDOW_FILES);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        assert!(window.get_compact());

        let item = |label| {
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .unwrap_or_else(|| panic!("missing element {label}"))
        };
        let assert_fits_compact = |label| {
            let element = item(label);
            let origin = element.absolute_position();
            let size = element.size();
            let right = origin.x + size.width;
            let bottom = origin.y + size.height;
            assert!(size.width > 0.0 && size.height > 0.0, "{label}");
            assert!(origin.x >= 0.0 && right <= 320.0, "{label}");
            assert!(
                origin.y >= 0.0 && bottom <= 660.0,
                "{label}: top={} bottom={} height={}",
                origin.y,
                bottom,
                size.height
            );
        };
        let press = |key: Key| {
            window
                .window()
                .dispatch_event_with_result(WindowEvent::KeyPressed { text: key.into() })
                .unwrap();
        };

        pointer_click(&window, &item("Right pane"));
        window.set_files_right_selected(0);
        window.set_files_right_selection(model([true]));
        window.set_files_right_selection_count(1);

        // At 320px width, Preview, Rename, and Delete all fit within the viewport unclipped.
        for label in ["Preview", "Rename", "Delete"] {
            assert_fits_compact(label);
        }

        let requested = Rc::new(std::cell::Cell::new(None));
        let req_recorded = requested.clone();
        window.on_files_preview_request(move |side| req_recorded.set(Some(side)));
        let closed = Rc::new(std::cell::Cell::new(0));
        let close_recorded = closed.clone();
        window.on_files_preview_close(move || close_recorded.set(close_recorded.get() + 1));
        let saved = Rc::new(RefCell::new(None));
        let save_recorded = saved.clone();
        window.on_files_preview_save(move |name, content| {
            *save_recorded.borrow_mut() = Some((name, content));
        });
        let saved_original = Rc::new(RefCell::new(None));
        let original_recorded = saved_original.clone();
        window.on_files_preview_save_original(move |content| {
            *original_recorded.borrow_mut() = Some(content);
        });

        assert_eq!(item("Preview").accessible_enabled(), Some(false));
        window.set_files_right_can_preview(true);
        assert_eq!(item("Preview").accessible_enabled(), Some(true));
        window.set_files_copying(true);
        assert_eq!(item("Preview").accessible_enabled(), Some(false));
        window.set_files_copying(false);
        window.set_files_busy(true);
        assert_eq!(item("Preview").accessible_enabled(), Some(false));
        window.set_files_busy(false);

        pointer_click(&window, &item("Preview"));
        assert_eq!(requested.take(), Some(1));

        // Loading state allows Escape / Close preview to cancel, while Edit a copy stays disabled.
        window.set_files_preview_title("notes.txt".into());
        window.set_files_preview_ready(false);
        window.set_files_preview_open(true);
        window.set_files_busy(true);
        assert_eq!(item("Edit a copy").accessible_enabled(), Some(false));
        assert_eq!(item("Close preview").accessible_enabled(), Some(true));
        press(Key::Escape);
        assert_eq!(closed.take(), 1);

        // Ready read-only state exposes read-only TextEdit and hides original-save without capability.
        window.set_files_busy(false);
        window.set_files_preview_content("line one\n".into());
        window.set_files_preview_ready(true);
        item("notes.txt");
        assert!(
            ElementHandle::find_by_accessible_label(&window, "Edit")
                .next()
                .is_none()
        );
        assert!(
            ElementHandle::find_by_accessible_label(&window, "Save original")
                .next()
                .is_none()
        );
        let editor = item("File content");
        assert_eq!(editor.accessible_read_only(), Some(true));
        assert_eq!(editor.accessible_value().as_deref(), Some("line one\n"));

        // Edit a copy starts a draft. Escape and page changes preserve it.
        pointer_click(&window, &item("Edit a copy"));
        assert!(window.get_files_preview_editing());
        assert!(
            ElementHandle::find_by_accessible_label(&window, "Save original")
                .next()
                .is_none()
        );
        assert_eq!(item("File content").accessible_read_only(), Some(false));
        assert_eq!(item("Save copy").accessible_enabled(), Some(false));
        item("File content").set_accessible_value("draft text\n");
        item("New file name").set_accessible_value("notes-copy.txt");
        assert_eq!(item("Save copy").accessible_enabled(), Some(true));

        press(Key::Escape);
        assert_eq!(closed.take(), 0);
        assert!(window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_name(), "notes-copy.txt");
        assert_eq!(window.get_files_preview_content(), "draft text\n");

        window.set_page(3);
        assert!(
            ElementHandle::find_by_accessible_label(&window, "File content")
                .next()
                .is_none()
        );
        window.set_page(WINDOW_FILES);
        assert!(window.get_files_preview_editing());
        assert_eq!(
            item("New file name").accessible_value().as_deref(),
            Some("notes-copy.txt")
        );
        assert_eq!(
            item("File content").accessible_value().as_deref(),
            Some("draft text\n")
        );

        // Language switch updates labels while preserving the in-memory draft, and Discard restores original text.
        window.set_files_preview_strings(FilesPreviewStrings {
            preview: "预览".into(),
            close: "关闭预览".into(),
            edit: "编辑副本".into(),
            edit_original: "编辑".into(),
            save: "保存副本".into(),
            save_original: "保存原文件".into(),
            discard: "放弃草稿".into(),
            name: "新文件名".into(),
            content: "文件内容".into(),
        });
        assert!(window.get_files_preview_editing());
        pointer_click(&window, &item("放弃草稿"));
        assert!(!window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_name(), "");
        assert_eq!(window.get_files_preview_content(), "line one\n");
        assert_eq!(item("文件内容").accessible_read_only(), Some(true));

        // Original-save capability exposes 320px controls and submits draft independently of copy name.
        window.set_files_preview_can_save_original(true);
        for label in ["编辑", "关闭预览"] {
            assert_fits_compact(label);
        }
        pointer_click(&window, &item("编辑"));
        assert!(window.get_files_preview_editing());
        for label in ["放弃草稿", "保存原文件", "保存副本"] {
            assert_fits_compact(label);
        }
        for label in ["新文件名", "文件内容"] {
            assert_fits_compact(label);
        }
        let original_save = item("保存原文件");
        assert_eq!(original_save.accessible_enabled(), Some(true));
        assert_eq!(item("保存副本").accessible_enabled(), Some(false));
        item("文件内容").set_accessible_value("saved original\n");
        pointer_click(&window, &original_save);
        let first_original = saved_original.borrow_mut().take();
        assert_eq!(first_original.as_deref(), Some("saved original\n"));
        assert!(saved.borrow().is_none());

        item("新文件名").set_accessible_value("unused-copy.txt");
        item("文件内容").set_accessible_value("saved original again\n");
        pointer_click(&window, &item("保存原文件"));
        let second_original = saved_original.borrow_mut().take();
        assert_eq!(second_original.as_deref(), Some("saved original again\n"));
        assert!(saved.borrow().is_none());

        pointer_click(&window, &item("放弃草稿"));
        assert!(!window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_name(), "");
        assert_eq!(window.get_files_preview_content(), "line one\n");

        // Enter in filename saves a copy only when named; Save/Discard/Escape respect busy and capability.
        pointer_click(&window, &item("编辑"));
        pointer_click(&window, &item("新文件名"));
        press(Key::Return);
        assert!(saved.borrow().is_none());
        assert!(saved_original.borrow().is_none());

        window.set_files_preview_content("saved copy\n".into());
        item("新文件名").set_accessible_value("copy-zh.txt");
        press(Key::Return);
        assert_eq!(
            saved
                .borrow_mut()
                .take()
                .as_ref()
                .map(|(n, c)| (n.as_str(), c.as_str())),
            Some(("copy-zh.txt", "saved copy\n"))
        );
        assert!(saved_original.borrow().is_none());

        item("文件内容").set_accessible_value("saved copy button\n");
        pointer_click(&window, &item("保存副本"));
        assert_eq!(
            saved
                .borrow_mut()
                .take()
                .as_ref()
                .map(|(n, c)| (n.as_str(), c.as_str())),
            Some(("copy-zh.txt", "saved copy button\n"))
        );
        assert!(saved_original.borrow().is_none());

        window.set_files_copying(true);
        assert_eq!(item("保存原文件").accessible_enabled(), Some(false));
        assert_eq!(item("保存副本").accessible_enabled(), Some(false));
        window.set_files_copying(false);

        window.set_files_busy(true);
        assert_eq!(item("保存原文件").accessible_enabled(), Some(false));
        assert_eq!(item("保存副本").accessible_enabled(), Some(false));
        assert_eq!(item("放弃草稿").accessible_enabled(), Some(false));
        press(Key::Escape);
        assert_eq!(closed.take(), 0);

        window.set_files_busy(false);
        window.set_files_preview_can_save_original(false);
        assert!(
            ElementHandle::find_by_accessible_label(&window, "保存原文件")
                .next()
                .is_none()
        );
        assert_eq!(item("保存副本").accessible_enabled(), Some(true));

        // Closing preview restores active Right pane and list keyboard focus in both compact and wide F6 modes.
        let selected = Rc::new(std::cell::Cell::new(None));
        let sel_recorded = selected.clone();
        window.on_files_select(move |side, row| sel_recorded.set(Some((side, row))));
        window.set_files_preview_editing(false);
        window.set_files_preview_open(false);
        item("notes.txt");
        assert!(
            ElementHandle::find_by_accessible_label(&window, "left.txt")
                .next()
                .is_none()
        );
        press(Key::DownArrow);
        assert_eq!(selected.take(), Some((1, 0)));

        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        assert!(!window.get_compact());
        press(Key::F6);
        press(Key::F6);
        window.set_files_preview_can_save_original(true);
        window.set_files_preview_open(true);
        item("编辑");
        press(Key::Escape);
        assert_eq!(closed.take(), 1);
        window.set_files_preview_open(false);
        press(Key::DownArrow);
        assert_eq!(selected.take(), Some((1, 0)));
    }

    #[cfg(feature = "terminal")]
    #[test]
    fn osc8_browser_targets_require_absolute_http_and_no_embedded_credentials() {
        assert_eq!(
            http_hyperlink("HTTPS://EXAMPLE.invalid/docs")
                .unwrap()
                .as_str(),
            "https://example.invalid/docs"
        );
        for target in [
            "//example.invalid",
            "file:///tmp/test",
            "https:///example.invalid",
            "https://user@example.invalid",
            "https://example.invalid\n/path",
            "https://example.invalid\\other",
        ] {
            assert!(http_hyperlink(target).is_none());
        }
    }

    #[test]
    fn fresh_windows_uses_graphite_without_changing_terminal_or_other_defaults() {
        let system = SettingsDocument::default();
        let windows = native_settings_default(true).unwrap();
        assert_eq!(windows.appearance().theme(), UiTheme::Dark);
        assert_eq!(
            windows.appearance().terminal_theme(),
            system.appearance().terminal_theme()
        );
        assert_eq!(
            windows.appearance().background(),
            system.appearance().background()
        );
        assert_eq!(windows.keybindings(), system.keybindings());
        assert_eq!(windows.locale_fallback(), system.locale_fallback());
        assert_eq!(native_settings_default(false).unwrap(), system);
    }

    #[test]
    fn diagnostics_allow_only_embedded_languages_and_fixed_build_fields() {
        let report = diagnostic_report("en\nuser@private.example", 1.5);
        assert_eq!(report.lines().count(), 5);
        assert!(report.ends_with("Locale · en"));
        assert!(!report.contains("private"));
        assert!(report.contains("150%"));
        assert!(diagnostic_report("zh-Hans", 1.).ends_with("Locale · zh-Hans"));
    }

    #[test]
    fn native_theme_choices_preserve_the_system_light_dark_contract() {
        assert_eq!(theme_index(UiTheme::System), 0);
        assert_eq!(theme_index(UiTheme::Light), 1);
        assert_eq!(theme_index(UiTheme::Dark), 2);
        assert_eq!(theme_index(UiTheme::HighContrast), 3);
        for (index, theme) in UiTheme::ALL.into_iter().enumerate() {
            assert_eq!(theme_index(theme), i32::try_from(index).unwrap());
        }
    }

    #[test]
    fn desktop_masthead_keeps_grouped_hosts_and_settings_in_the_left_panel() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            hosts: "Hosts".into(),
            find_hosts: "Find hosts".into(),
            settings: "Settings".into(),
            workspace: "Workspace".into(),
            ..Default::default()
        });
        window.set_connections(model([ConnectionRow {
            title: "Grouped SSH profile".into(),
            endpoint: "server.example".into(),
            group: "Production".into(),
            protocol: "SSH".into(),
            terminal: true,
            ..Default::default()
        }]));
        window.set_tab_labels(model(["Production".into(), "Staging".into()]));
        window.set_active_tab(0);
        window.set_page(WINDOW_WORKSPACE);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1440.0, 900.0));
        assert_eq!(window.get_sidebar_width(), 218.);
        let hosts = ElementHandle::find_by_accessible_label(&window, "Hosts")
            .next()
            .expect("desktop hosts heading");
        let title_position = hosts.absolute_position();
        assert!(title_position.x < 50. && (48.0..95.0).contains(&title_position.y));
        let row = ElementHandle::find_by_accessible_label(
            &window,
            "Grouped SSH profile · server.example",
        )
        .next()
        .expect("grouped host in the desktop sidebar");
        assert_eq!(row.size().height, 79.);
        let position = row.absolute_position();
        assert!(position.x >= 16. && position.x + row.size().width <= 227.);
        assert!((120.0..210.0).contains(&position.y));
        let search = ElementHandle::find_by_accessible_label(&window, "Find hosts")
            .next()
            .expect("desktop host search");
        search.set_accessible_value("server");
        assert_eq!(window.get_connection_query(), "server");
        assert_eq!(window.get_page(), WINDOW_WORKSPACE);
        let settings = ElementHandle::find_by_accessible_label(&window, "Settings")
            .filter(|item| item.accessible_enabled() == Some(true))
            .collect::<Vec<_>>();
        assert_eq!(settings.len(), 1);
        let footer = settings[0].absolute_position();
        assert!(footer.x < 50. && footer.y > 790.);
        settings[0].invoke_accessible_default_action();
        assert!(window.get_desktop_settings());
    }

    #[test]
    fn desktop_hosts_offer_one_create_action_and_reset_stale_drafts() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            create_connection: "Create connection".into(),
            local_shell: "Local shell".into(),
            search_connections: "Find saved hosts".into(),
            ..Default::default()
        });
        window.set_shell_labels(model(["PowerShell".into()]));
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));

        let create = ElementHandle::find_by_accessible_label(&window, "Create connection")
            .filter(|item| item.accessible_enabled() == Some(true))
            .collect::<Vec<_>>();
        assert_eq!(create.len(), 1);
        window.set_address_input("old.example".into());
        window.set_form_protocol(4);
        create[0].invoke_accessible_default_action();
        assert!(window.get_creating());
        assert_eq!(window.get_form_protocol(), 0);
        assert_eq!(window.get_address_input(), "");

        window.set_creating(false);
        ElementHandle::find_by_accessible_label(&window, "Local shell")
            .next()
            .expect("local profile action")
            .invoke_accessible_default_action();
        assert!(window.get_creating());
        assert_eq!(window.get_form_protocol(), 4);
    }

    #[test]
    fn workspace_host_highlight_follows_the_pane_without_changing_the_filtered_editor() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_connections(model([ConnectionRow {
            source_index: 7,
            title: "Filtered SSH".into(),
            endpoint: "server.example".into(),
            protocol: "SSH".into(),
            terminal: true,
            ..Default::default()
        }]));
        window.set_tab_labels(model(["Production".into(), "Staging".into()]));
        window.set_page(WINDOW_WORKSPACE);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1440.0, 900.0));
        let checked = || {
            ElementHandle::find_by_accessible_label(&window, "Filtered SSH · server.example")
                .next()
                .expect("filtered host")
                .accessible_checked()
        };
        window.set_workspace_host_source(2);
        assert_eq!(checked(), Some(false));
        window.set_workspace_host_source(7);
        assert_eq!(checked(), Some(true));
        window.set_workspace_host_source(-1);
        assert_eq!(checked(), Some(false));
        window.set_page(0);
        assert_eq!(checked(), Some(true));
    }

    #[test]
    fn filtered_connection_actions_keep_the_original_profile_index() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            open_terminal: "Open terminal".into(),
            ..Default::default()
        });
        window.set_connections(model([ConnectionRow {
            source_index: 7,
            title: "Second profile".into(),
            endpoint: "second.example".into(),
            protocol: "SSH".into(),
            terminal: true,
            ..Default::default()
        }]));
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        ElementHandle::find_by_accessible_label(&window, "Second profile · second.example")
            .next()
            .expect("connection card")
            .invoke_accessible_default_action();
        let requested = Rc::new(std::cell::Cell::new(None));
        let recorded = requested.clone();
        window.on_connection_requested(move |index, capability| {
            recorded.set(Some((index, capability)));
        });
        ElementHandle::find_by_accessible_label(&window, "Open terminal")
            .next()
            .expect("open terminal action")
            .invoke_accessible_default_action();
        assert_eq!(requested.get(), Some((7, 0)));

        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        assert!(window.get_compact());
        ElementHandle::find_by_accessible_label(&window, "Open terminal")
            .next()
            .expect("compact terminal action")
            .invoke_accessible_default_action();
        assert_eq!(requested.get(), Some((7, 0)));
    }

    #[test]
    fn desktop_tools_preserve_the_workspace_and_share_real_transfer_actions() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_files_title("Files".into());
        window.set_text(ShellStrings {
            open_files: "Open files".into(),
            transfer_title: "Transfers".into(),
            files_open_full: "Expand files".into(),
            ..Default::default()
        });
        window.set_file_strings(FileStrings {
            entries: "Folder entries".into(),
            filter: "Filter loaded names".into(),
            ascending: "Name ascending".into(),
            clear_filter: "Clear search".into(),
            cancel: "Cancel copy".into(),
            ..Default::default()
        });
        window.set_files_local_mounted(true);
        window.set_files_mounted(true);
        window.set_files_selection_text(FilesSelectionStrings {
            multi_select: "Multi-select".into(),
            select_all: "Select all".into(),
            clear: "Clear selection".into(),
        });
        window.set_files_left_rows(model(
            ["dock-fixture.txt", "README.txt", "测试文件.txt"].map(|name| FileRow {
                name: name.into(),
                ..Default::default()
            }),
        ));
        window.set_tab_labels(model(["Production".into()]));
        window.set_active_tab(0);
        window.set_page(WINDOW_WORKSPACE);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1440.0, 900.0));
        let weak = window.as_weak();
        window.on_active_files_requested(move || {
            let window = weak.unwrap();
            window.set_files_dock_open(!window.get_files_dock_open());
        });
        let cancelled = Rc::new(std::cell::Cell::new(false));
        let flag = cancelled.clone();
        window.on_files_cancel(move || flag.set(true));
        let click = |name: &str| {
            ElementHandle::find_by_accessible_label(&window, name)
                .next()
                .unwrap_or_else(|| panic!("missing {name}"))
                .invoke_accessible_default_action();
        };
        click("Open files");
        assert!(window.get_desktop_tools());
        assert_eq!(window.get_page(), WINDOW_WORKSPACE);
        assert_eq!(window.get_tool_width(), 356.);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&window, "Folder entries").count(),
            1
        );
        let visible_file = ElementHandle::find_by_accessible_label(&window, "dock-fixture.txt")
            .next()
            .expect("visible mounted file in the desktop dock");
        let position = visible_file.absolute_position();
        let size = visible_file.size();
        assert!(
            position.x > 950. && position.y < 450. && position.y + size.height < 900.,
            "file row outside the dock viewport: {position:?} {size:?}",
        );
        assert_eq!(size.height, 34.);
        let third = ElementHandle::find_by_accessible_label(&window, "测试文件.txt")
            .next()
            .expect("third row in the desktop dock");
        assert_eq!(third.absolute_position().y, position.y + 2. * size.height);
        assert!(third.absolute_position().y + third.size().height < 900.);
        let selected = Rc::new(std::cell::Cell::new(None));
        let selected_by_pointer = selected.clone();
        window.on_files_select(move |side, row| selected_by_pointer.set(Some((side, row))));
        visible_file.mock_single_click(slint::platform::PointerEventButton::Left);
        assert_eq!(selected.get(), Some((0, 0)));
        let multi = ElementHandle::find_by_accessible_label(&window, "Multi-select")
            .next()
            .expect("desktop multi-select");
        assert!(multi.size().width >= 80. && multi.size().height >= 32.);
        multi.mock_single_click(slint::platform::PointerEventButton::Left);
        assert_eq!(multi.accessible_checked(), Some(true));
        let filtered = Rc::new(RefCell::new(None));
        let recorded = filtered.clone();
        window.on_files_filter(move |side, query, order| {
            recorded.replace(Some((side, query.to_string(), order)));
        });
        window.set_files_left_query("fixture".into());
        click("Name ascending");
        assert_eq!(filtered.take(), Some((0, "fixture".to_owned(), 1)));
        click("Clear search");
        assert_eq!(filtered.take(), Some((0, String::new(), 0)));
        window.set_files_copying(true);
        click("Transfers");
        assert!(!window.get_files_dock_open() && window.get_transfer_dock_open());
        assert_eq!(window.get_page(), WINDOW_WORKSPACE);
        assert!(!cancelled.get());
        click("Cancel copy");
        assert!(cancelled.get());
        click("Open files");
        assert!(!window.get_transfer_dock_open() && window.get_files_dock_open());
        window
            .window()
            .set_size(slint::LogicalSize::new(999.0, 740.0));
        assert!(!window.get_desktop_tools());
        assert_eq!(window.get_tool_width(), 0.);
        assert_eq!(window.get_page(), WINDOW_WORKSPACE);
    }

    #[test]
    fn desktop_tabs_distinguish_instances_and_keep_input_on_one_row() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            new_tab: "New session".into(),
            capture_terminal: "Capture input".into(),
            terminal_select: "Select text".into(),
            terminal_find: "Find text".into(),
            ..Default::default()
        });
        window.set_tab_labels(model(["atlas-prod".into(), "atlas-prod".into()]));
        window.set_tab_info(model([" #1", " #2"].map(|suffix| SessionTabInfo {
            suffix: suffix.into(),
            live: true,
            state_label: "Active".into(),
        })));
        window.set_active_tab(0);
        window.set_pane_labels(model(["atlas-prod".into()]));
        window.set_pane_ids(model([1]));
        window.set_active_pane(0);
        window.set_active_pane_id(1);
        window.set_panes(model([PaneRow {
            title: "atlas-prod".into(),
            id: 1,
            active: true,
            width_ratio: 1.,
            height_ratio: 1.,
            terminal_frames: model([TerminalFrame::default()]),
            ..Default::default()
        }]));
        window.set_page(WINDOW_WORKSPACE);
        window.set_files_dock_open(true);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1440., 900.));
        let button = |name: &str| {
            ElementHandle::find_by_accessible_label(&window, name)
                .next()
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        let first = button("atlas-prod #1");
        let second = button("atlas-prod #2");
        assert!(first.absolute_position().x < second.absolute_position().x);
        let gap = button("New session").absolute_position().x
            - second.absolute_position().x
            - second.size().width;
        assert!(
            (0.0..=12.0).contains(&gap),
            "New tab too far from the sessions: {gap}"
        );
        let capture = button("Capture input").absolute_position();
        assert!(
            capture.y > 845.0,
            "Unexpected stacked desktop toolbar: {capture:?}"
        );
        for name in ["Select text", "Find text"] {
            assert_eq!(button(name).absolute_position().y, capture.y);
        }
        let switched = Rc::new(std::cell::Cell::new(None));
        let target = switched.clone();
        window.on_tab_selected(move |tab| target.set(Some(tab)));
        second.mock_single_click(PointerEventButton::Left);
        assert_eq!(switched.get(), Some(1));
    }

    #[test]
    fn workspace_file_action_targets_the_active_connection() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_files_supported(true);
        window.set_text(ShellStrings {
            open_files: "Open files".into(),
            ..Default::default()
        });
        window.set_tab_labels(model(["Production".into()]));
        window.set_active_tab(0);
        window.set_page(WINDOW_WORKSPACE);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        let requested = Rc::new(std::cell::Cell::new(false));
        let recorded = requested.clone();
        window.on_active_files_requested(move || recorded.set(true));
        ElementHandle::find_by_accessible_label(&window, "Open files")
            .next()
            .expect("workspace file action")
            .invoke_accessible_default_action();
        assert!(requested.get());
    }

    #[test]
    fn desktop_settings_groups_keep_the_previous_workspace_and_compact_selectors() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            workspace: "Workspace".into(),
            settings: "Settings".into(),
            general: "General".into(),
            appearance: "Appearance".into(),
            language: "Language".into(),
            fallback_language: "Fallback language for missing translations".into(),
            theme: "Interface theme".into(),
            terminal_settings: "Terminal settings".into(),
            terminal_palette: "Terminal palette".into(),
            diagnostics: "Diagnostics".into(),
            copy_diagnostics: "Copy diagnostics".into(),
            terminal_font: "Font size".into(),
            terminal_history: "New session history".into(),
            cursor_shape: "Cursor shape".into(),
            cursor_blink: "Blink cursor".into(),
            trusted_hosts: "SSH host keys".into(),
            trust_remove: "Forget key".into(),
            cancel: "Cancel review".into(),
            legal: "About and legal".into(),
            license_text: "License".into(),
            ..Default::default()
        });
        window.set_theme_labels(model([
            "System".into(),
            "Light".into(),
            "Dark".into(),
            "High contrast".into(),
        ]));
        window.set_language_labels(model(["System".into(), "English".into()]));
        window.set_fallback_labels(model(["English".into()]));
        window.set_tab_labels(model(["Fixture".into()]));
        window.set_page(WINDOW_WORKSPACE);
        window.show().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1120.0, 740.0));
        let control = |label: &str| {
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let settings = control("Settings");
        assert!(settings.absolute_position().x < 176.0);
        assert!(settings.absolute_position().y > 640.0);
        settings.invoke_accessible_default_action();
        assert!(window.get_desktop_settings());
        assert_eq!(window.get_settings_section(), 0);
        control("Fallback language for missing translations");
        control("Appearance").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 1);
        control("Interface theme");
        window.invoke_apply_theme(3);
        assert_eq!(window.get_selected_theme(), 3);
        window.set_desktop_terminal_enabled(true);
        control("Terminal settings").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 3);
        control("Terminal palette");
        control("Font size");
        control("New session history");
        control("Cursor shape");
        let settings_changed = Rc::new(std::cell::Cell::new(false));
        let recorded = settings_changed.clone();
        window.on_terminal_preferences(move |_, _| recorded.set(true));
        control("Blink cursor").invoke_accessible_default_action();
        assert!(settings_changed.get() && window.get_cursor_blink());
        let requested = Rc::new(RefCell::new(None));
        let recorded = requested.clone();
        window.on_trust_request(move |index, host, pin| {
            recorded.replace(Some((index, host, pin)));
        });
        window.set_files_supported(true);
        window.set_transfer_settings_title("Files and transfers".into());
        window.set_conflict_label("Name conflicts".into());
        window.set_retry_policy_label("Retry behaviour".into());
        let weak = window.as_weak();
        window.on_read_diagnostics(move || {
            weak.unwrap()
                .set_diagnostic_report(diagnostic_report("en", 1.0))
        });
        control("Diagnostics").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 7);
        assert!(window.get_diagnostic_report().contains("Termera"));
        control("Copy diagnostics");
        control("Files and transfers").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 6);
        control("Name conflicts");
        control("Retry behaviour");
        control("SSH host keys").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 5);
        assert_eq!(requested.take(), Some((-1, "".into(), "".into())));
        window.set_trust_rows(model([super::TrustedRow {
            endpoint: "[::1]:2222".into(),
            fingerprint: "SHA256:fixture".into(),
        }]));
        slint::platform::update_timers_and_animations();
        control("SSH host keys · [::1]:2222").invoke_accessible_default_action();
        control("Cancel review").invoke_accessible_default_action();
        assert!(requested.borrow().is_none());
        control("SSH host keys · [::1]:2222").invoke_accessible_default_action();
        control("Forget key").invoke_accessible_default_action();
        assert_eq!(
            requested.take(),
            Some((0, "[::1]:2222".into(), "SHA256:fixture".into()))
        );
        window.set_ai_supported(true);
        window.set_ai_labels(AiStrings {
            gateway: "Gateway and models".into(),
            apply: "Apply until exit".into(),
            address: "Local URL".into(),
            load: "Load saved gateway".into(),
            forget: "Forget saved gateway".into(),
            remove: "Confirm removal".into(),
            cancel: "Cancel removal".into(),
            local: "Local HTTP".into(),
            names: "Model IDs".into(),
            ..Default::default()
        });
        window.set_ai_endpoint("http://127.0.0.1:11434/v1".into());
        window.set_ai_model_names("local".into());
        control("Gateway and models").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 4);
        let configured = Rc::new(RefCell::new(None));
        let recorded = configured.clone();
        window.on_ai_configure(move |endpoint, models| {
            recorded.replace(Some((endpoint, models)));
        });
        control("Apply until exit").invoke_accessible_default_action();
        assert_eq!(
            configured.take(),
            Some((window.get_ai_endpoint(), window.get_ai_model_names()))
        );
        let requests = Rc::new(RefCell::new(Vec::new()));
        let recorded = requests.clone();
        window.on_gateway_request(move |action, mode, address, models, key| {
            assert_eq!(mode, 0);
            assert!(address.is_empty() && models.is_empty() && key.is_empty());
            recorded.borrow_mut().push(action);
        });
        control("Load saved gateway").invoke_accessible_default_action();
        control("Forget saved gateway").invoke_accessible_default_action();
        control("Cancel removal").invoke_accessible_default_action();
        assert_eq!(*requests.borrow(), [2]);
        control("Forget saved gateway").invoke_accessible_default_action();
        control("Confirm removal").invoke_accessible_default_action();
        assert_eq!(*requests.borrow(), [2, 3]);
        window.set_ai_config_locked(true);
        control("Load saved gateway").invoke_accessible_default_action();
        assert_eq!(*requests.borrow(), [2, 3]);
        control("Apply until exit").invoke_accessible_default_action();
        assert!(configured.borrow().is_none());
        control("About and legal").invoke_accessible_default_action();
        assert_eq!(window.get_settings_section(), 2);
        control("License");
        control("Workspace").invoke_accessible_default_action();
        assert_eq!(window.get_page(), WINDOW_WORKSPACE);
        window.invoke_open_settings();
        assert_eq!(window.get_settings_section(), 0);
        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        assert!(!window.get_desktop_settings());
        assert!(
            control("Fallback language for missing translations")
                .size()
                .height
                >= 48.0
        );
        control("Interface theme");
    }

    #[test]
    fn accessible_navigation_and_command_palette_focus() {
        i_slint_backend_testing::init_no_event_loop();
        let window = ShellWindow::new().unwrap();
        window.set_text(ShellStrings {
            commands: "Commands".into(),
            search_commands: "Search commands".into(),
            cancel: "Cancel".into(),
            settings: "Settings".into(),
            theme: "Interface theme".into(),
            legal: "About and legal".into(),
            ..Default::default()
        });
        window.show().unwrap();

        let button = ElementHandle::find_by_accessible_label(&window, "Commands")
            .next()
            .expect("accessible commands button");
        button.invoke_accessible_default_action();
        assert!(window.get_commands_open());
        assert!(window.get_search_focused());

        window
            .window()
            .dispatch_event_with_result(WindowEvent::KeyPressed {
                text: Key::Escape.into(),
            })
            .unwrap();
        assert!(!window.get_commands_open());
        assert!(window.get_commands_focused());

        window.set_tab_labels(model(["Fixture".into()]));
        window.set_active_tab(0);
        window.set_page(WINDOW_WORKSPACE);
        ElementHandle::find_by_accessible_label(&window, "Commands")
            .next()
            .expect("workspace commands button")
            .invoke_accessible_default_action();
        assert!(window.get_commands_open());
        window
            .window()
            .dispatch_event_with_result(WindowEvent::KeyPressed {
                text: Key::Escape.into(),
            })
            .unwrap();
        assert!(window.get_commands_focused());

        ElementHandle::find_by_accessible_label(&window, "Settings")
            .next()
            .expect("accessible settings navigation")
            .invoke_accessible_default_action();
        assert_eq!(window.get_page(), 3);
        window.set_theme_labels(model(["System".into(), "Light".into(), "Dark".into()]));
        window
            .window()
            .set_size(slint::LogicalSize::new(320.0, 660.0));
        ElementHandle::find_by_accessible_label(&window, "Interface theme")
            .next()
            .expect("compact interface theme selector");
        window.invoke_apply_theme(1);
        assert_eq!(window.get_selected_theme(), 1);
        ElementHandle::find_by_accessible_label(&window, "About and legal")
            .next()
            .expect("accessible legal notice button")
            .invoke_accessible_default_action();
        assert!(window.get_legal_open());
    }
}
