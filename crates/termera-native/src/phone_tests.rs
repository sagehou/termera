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
