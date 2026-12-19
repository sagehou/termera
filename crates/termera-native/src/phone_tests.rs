// SPDX-License-Identifier: GPL-3.0-only

//! Exercise the compact shell on Slint's host test backend. These use a
//! synthetic frame, not an Android transport or a physical soft keyboard.
use super::{PaneRow, ShellStrings, ShellWindow, TerminalFrame, WINDOW_WORKSPACE, model};
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalSize, platform::WindowEvent};
use std::{cell::Cell, rc::Rc};

fn phone() -> ShellWindow {
    i_slint_backend_testing::init_no_event_loop();
    let window = ShellWindow::new().unwrap();
    window.set_text(ShellStrings {
        workspace: "Sessions".into(),
        active: "Connected".into(),
        back_to_connections: "Back".into(),
        session_actions: "Actions".into(),
        open_files: "Browse files".into(),
        settings: "Settings".into(),
        close_tab: "Close".into(),
        capture_terminal: "Capture".into(),
        release_terminal: "Release".into(),
        terminal_more_keys: "More".into(),
        ..Default::default()
    });
    window.set_touch_platform(true);
    window.set_tab_labels(model(["Staging".into(), "Production".into()]));
    window.set_active_tab(0);
    window.set_pane_labels(model(["Staging".into(), "Other pane".into()]));
    window.set_pane_ids(model([1, 2]));
    window.set_active_pane(0);
    window.set_active_pane_id(1);
    window.set_panes(model([PaneRow {
        id: 1,
        active: true,
        width_ratio: 1.,
        height_ratio: 1.,
        terminal_frames: model([TerminalFrame::default()]),
        ..Default::default()
    }]));
    window.set_page(WINDOW_WORKSPACE);
    window.show().unwrap();
    window
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    window.window().set_size(LogicalSize::new(390., 640.));
    window
}

fn control(window: &ShellWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(window, label)
        .next()
        .unwrap_or_else(|| panic!("missing {label}"))
}

#[test]
fn phone_routes_actions_and_switches_tabs_without_a_permanent_tab_row() {
    let window = phone();
    assert!(window.get_phone_workspace());
    assert_eq!(window.get_sidebar_width(), 0.);
    let title = control(&window, "Sessions: Staging");
    assert_eq!(title.accessible_description().as_deref(), Some("Connected"));
    assert_eq!(title.size().height, 48.);
    for label in ["Production", "Connected", "Ctrl+Shift+P"] {
        assert!(
            ElementHandle::find_by_accessible_label(&window, label)
                .next()
                .is_none()
        );
    }

    let selected = Rc::new(Cell::new(-1));
    let target = selected.clone();
    window.on_tab_selected(move |index| target.set(index));
    title.invoke_accessible_default_action();
    let tab = control(&window, "Production");
    assert_eq!(tab.size().height, 48.);
    tab.invoke_accessible_default_action();
    assert_eq!(selected.get(), 1);
    control(&window, "Actions").invoke_accessible_default_action();
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Browse files")
            .next()
            .is_none()
    );
    window.set_files_supported(true);
    let requested = Rc::new(Cell::new(false));
    let flag = requested.clone();
    window.on_active_files_requested(move || flag.set(true));
    control(&window, "Browse files").invoke_accessible_default_action();
    assert!(requested.get());
    control(&window, "Actions").invoke_accessible_default_action();
    control(&window, "Settings").invoke_accessible_default_action();
    assert_eq!(window.get_page(), 3);
    window.set_page(WINDOW_WORKSPACE);
    control(&window, "Back").invoke_accessible_default_action();
    assert_eq!(window.get_page(), 0);
    assert_eq!(window.get_active_pane_id(), 1);
}

#[test]
fn phone_reserves_only_one_key_row_in_a_keyboard_sized_viewport() {
    let window = phone();
    window.window().set_size(LogicalSize::new(320., 240.));
    control(&window, "Capture").invoke_accessible_default_action();
    for label in ["Ctrl", "Alt"] {
        let key = control(&window, label);
        let release = control(&window, "Release");
        assert_eq!(key.size().height, 48.);
        assert_eq!(key.absolute_position().y, release.absolute_position().y);
        assert!(key.absolute_position().y >= 190.);
        assert!(release.absolute_position().x + release.size().width <= 320.);
        assert!(
            key.absolute_position().x + key.size().width
                <= control(&window, "More").absolute_position().x
        );
        control(&window, "More").invoke_accessible_default_action();
    }
    control(&window, "Release").invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    assert_eq!(window.get_captured_pane(), -1);
    control(&window, "Capture");
}

#[test]
fn phone_ssh_review_survives_keyboard_resize_and_requires_a_password() {
    let window = phone();
    let mut text = window.get_text();
    text.ssh_login_account = "Account".into();
    text.ssh_login_password = "Password".into();
    text.ssh_trust_connect = "Trust and connect".into();
    text.cancel = "Cancel".into();
    window.set_text(text);
    let pin = "SHA256:ABCDEFGHIJKLMNOPQRSTUVWXYZabcde1234567890123";
    window.set_captured_pane(1);
    window.invoke_open_ssh_login(
        7,
        "Lab".into(),
        "[::1]:2222".into(),
        "test".into(),
        pin.into(),
        true,
        false,
    );
    assert_eq!(window.get_captured_pane(), -1);
    let count = Rc::new(Cell::new(0));
    let recorded = count.clone();
    window.on_ssh_login_connect(move |index, account, _, key| {
        assert_eq!(index, 7);
        assert_eq!(account, "test");
        assert_eq!(key, pin);
        recorded.set(recorded.get() + 1);
    });
    control(&window, "Trust and connect").invoke_accessible_default_action();
    assert_eq!(count.get(), 0);
    window.set_ssh_login_password("test-only".into());
    for (width, height) in [(320., 240.), (700., 320.), (390., 780.)] {
        window.window().set_size(LogicalSize::new(width, height));
        for (id, label) in [("login-password", "Password"), ("login-account", "Account")] {
            let input = ElementHandle::find_by_element_id(&window, &format!("ShellWindow::{id}"))
                .next()
                .expect("SSH input field");
            assert_eq!(input.accessible_label().as_deref(), Some(label));
            assert_eq!(input.size().height, 48.);
        }
        for (id, label) in [
            ("login-cancel", "Cancel"),
            ("login-confirm", "Trust and connect"),
        ] {
            let button = ElementHandle::find_by_element_id(&window, &format!("ShellWindow::{id}"))
                .next()
                .expect("SSH action");
            assert_eq!(button.accessible_label().as_deref(), Some(label));
            assert_eq!(button.size().height, 48.);
            let pos = button.absolute_position();
            assert!(pos.y >= 0. && pos.y + button.size().height <= height);
            assert!(pos.x >= 0. && pos.x + button.size().width <= width);
        }
        assert_eq!(window.get_ssh_login_fingerprint(), pin);
        assert!(!window.get_ssh_login_saved());
    }
    control(&window, "Trust and connect").invoke_accessible_default_action();
    assert_eq!(count.get(), 1);
    window.invoke_open_ssh_login(
        8,
        "Other".into(),
        "other".into(),
        "".into(),
        "".into(),
        false,
        false,
    );
    assert!(window.get_ssh_login_password().is_empty());
}

#[cfg(feature = "terminal")]
#[test]
fn login_is_bound_to_the_completed_probe_and_trust_decision() {
    use super::{ConnectionId, ConnectionProfile, ConnectionTarget, Error, SshPrompt};
    use tokio_util::sync::CancellationToken;

    let mut prompt = SshPrompt {
        retry: None,
        profile: ConnectionProfile::new(
            ConnectionId::new(1).unwrap(),
            "SSH".into(),
            ConnectionTarget::Ssh {
                host: "localhost".into(),
                port: std::num::NonZeroU16::new(22).unwrap(),
                username: None,
            },
            None,
        )
        .unwrap(),
        stop: CancellationToken::new(),
        offered: None,
    };
    let pin = termera_protocols::ssh::format_fingerprint([7; 32]);
    assert_eq!(prompt.reviewed_key(&pin, true), Err(Error::Conflict));
    prompt.offered = Some(([7; 32], true));
    assert_eq!(prompt.reviewed_key(&pin, false), Err(Error::Conflict));
    assert_eq!(prompt.reviewed_key("different", true), Err(Error::Conflict));
    assert_eq!(prompt.reviewed_key(&pin, true), Ok([7; 32]));
    prompt.stop.cancel();
    assert_eq!(prompt.reviewed_key(&pin, true), Err(Error::Conflict));
}

#[test]
fn system_picker_keeps_the_local_list_visible_before_and_after_sftp() {
    use super::{FileRow, FileStrings, FilesRemoteStrings, WINDOW_FILES};

    let window = phone();
    window.set_files_supported(true);
    window.set_files_system_picker(true);
    window.set_file_strings(FileStrings {
        left_pane: "Device".into(),
        right_pane: "Server".into(),
        entries: "Documents".into(),
        ..Default::default()
    });
    window.set_files_remote_text(FilesRemoteStrings {
        upload: "Upload".into(),
        download: "Download".into(),
        ..Default::default()
    });
    window.set_files_local_mounted(true);
    window.set_files_mounted(true);
    window.set_files_left_rows(model([FileRow {
        name: "local.txt".into(),
        ..Default::default()
    }]));
    window.set_page(WINDOW_FILES);
    control(&window, "local.txt");
    assert_eq!(
        ElementHandle::find_by_accessible_label(&window, "Documents").count(),
        1
    );
    window.set_files_remote_peer("SFTP".into());
    window.set_files_right_rows(model([FileRow {
        name: "remote.txt".into(),
        ..Default::default()
    }]));
    window.set_files_right_copy_available(true);
    window.set_files_left_copy_available(true);
    let side = Rc::new(Cell::new(-1));
    let recorded = side.clone();
    window.on_files_copy(move |index| recorded.set(index));
    control(&window, "Server").invoke_accessible_default_action();
    control(&window, "remote.txt");
    control(&window, "Download").invoke_accessible_default_action();
    assert_eq!(side.get(), 1);
    control(&window, "Device").invoke_accessible_default_action();
    control(&window, "Upload").invoke_accessible_default_action();
    assert_eq!(side.get(), 0);
    window.set_files_remote_peer("".into());
    control(&window, "local.txt");
}
