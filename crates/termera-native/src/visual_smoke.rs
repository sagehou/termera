// SPDX-License-Identifier: GPL-3.0-only

//! Hosted visual acceptance using the real native shell.
//! The default fixture uses a deterministic transport with no network.
//! The opt-in loopback pass uses an ephemeral, pinned SSH echo server.
//! Neither pass reads the user's database.

use std::{
    cell::RefCell,
    error::Error as StdError,
    fs::File,
    io::BufWriter,
    num::NonZeroU16,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use slint::{ComponentHandle, Model};

use super::{
    Capability, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Gui, LocalShellKind,
    SessionId, Shell, ShellWindow, SplitDirection, observe_terminal_session, save_language,
    save_theme, wait_for_terminal,
};

pub(super) fn run(window: &ShellWindow, state: &Gui) -> Result<(), Box<dyn StdError>> {
    let output = std::env::var_os("TERMERA_SCREENSHOT_DIR")
        .map(PathBuf::from)
        .ok_or("TERMERA_SCREENSHOT_DIR is required for visual smoke")?;
    std::fs::create_dir_all(&output)?;
    let scale = std::env::var("SLINT_SCALE_FACTOR")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err("SLINT_SCALE_FACTOR must be positive".into());
    }
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
    window.show()?;
    let outcome = Rc::new(RefCell::new(None));
    let completed = outcome.clone();
    let weak = window.as_weak();
    let gui = state.clone();
    slint::spawn_local(async move {
        if let Some(window) = weak.upgrade() {
            let result = capture(&window, &gui, &output).await;
            let close = window.hide().map_err(Into::into);
            *completed.borrow_mut() = Some(result.and(close));
            let _ = slint::quit_event_loop();
        }
    })?;
    slint::run_event_loop()?;
    outcome
        .borrow_mut()
        .take()
        .ok_or("window closed before visual acceptance finished")?
}

async fn settle() -> Result<(), Box<dyn StdError>> {
    let (elapsed, deadline) = tokio::sync::oneshot::channel();
    slint::Timer::single_shot(Duration::from_millis(100), move || {
        let _ = elapsed.send(());
    });
    deadline.await?;
    Ok(())
}

fn resize(window: &ShellWindow, state: &Gui, width: f32, height: f32) {
    let scale = window.window().scale_factor();
    window.window().set_size(slint::PhysicalSize::new(
        (width * scale) as u32,
        (height * scale) as u32,
    ));
    let size = slint::LogicalSize::new(width, height);
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::Resized { size });
    state.borrow().render_workspace(window);
}

fn snapshot(
    window: &ShellWindow,
    output: &Path,
    name: &str,
    require_terminal: bool,
) -> Result<(), Box<dyn StdError>> {
    let pixels = window.window().take_snapshot()?;
    if pixels.width() == 0 || pixels.height() == 0 {
        return Err(format!("{name}: empty native framebuffer").into());
    }
    if cfg!(target_os = "windows") && name.starts_with("01-clean-") {
        let dark = pixels
            .as_slice()
            .iter()
            .filter(|p| p.r.max(p.g).max(p.b) < 80)
            .count();
        if dark < pixels.as_slice().len() / 2 {
            return Err(format!("{name}: expected a dark Windows first launch").into());
        }
    }
    if name.starts_with("05-settings-") {
        // Read the button interior at the actual scale. A disabled primary
        // button once painted dark accent text onto a dark panel.
        let apply = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_ai_labels().apply.as_str(),
        )
        .next()
        .ok_or("missing gateway action")?;
        let pos = apply.absolute_position();
        let size = apply.size();
        let scale = window.window().scale_factor();
        let bright = pixels
            .as_slice()
            .chunks_exact(pixels.width() as usize)
            .skip(((pos.y + 5.0) * scale) as usize)
            .take(((size.height - 10.0) * scale) as usize)
            .flat_map(|row| {
                row.iter()
                    .skip(((pos.x + 6.0) * scale) as usize)
                    .take(((size.width - 12.0) * scale) as usize)
            })
            .filter(|p| p.r >= 140 && p.g >= 140 && p.b >= 125)
            .count();
        if apply.accessible_enabled() != Some(false) || bright < 12 {
            return Err(
                format!("{name}: locked gateway action has {bright} readable pixels").into(),
            );
        }
    }
    if require_terminal {
        let width = pixels.width() as usize;
        let height = pixels.height() as usize;
        let desktop = window.get_desktop_tools();
        let rgb = [29, 30, 28];
        let terminal_pixels = if desktop {
            // Sample the center of the active terminal, not an adjacent panel
            // that happens to share the workspace theme's graphite palette.
            pixels
                .as_slice()
                .chunks_exact(width)
                .skip(height * 35 / 100)
                .take(height * 25 / 100)
                .flat_map(|row| &row[width * 37 / 100..width * 51 / 100])
                .filter(|pixel| [pixel.r, pixel.g, pixel.b] == rgb)
                .count()
        } else {
            pixels
                .as_slice()
                .iter()
                .filter(|pixel| [pixel.r, pixel.g, pixel.b] == rgb)
                .count()
        };
        if terminal_pixels < 200 {
            return Err(format!("{name}: terminal surface did not reach the framebuffer").into());
        }
    }
    let file = File::create(output.join(format!("{name}.png")))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, pixels.width(), pixels.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels.as_bytes())?;
    writer.finish()?;
    eprintln!(
        "visual {name}: {}x{} scale={}",
        pixels.width(),
        pixels.height(),
        window.window().scale_factor()
    );
    Ok(())
}

async fn capture(
    window: &ShellWindow,
    state: &Gui,
    output: &Path,
) -> Result<(), Box<dyn StdError>> {
    if let Some(fixture) = std::env::var_os("TERMERA_VISUAL_LOOPBACK") {
        return capture_loopback(window, state, output, &fixture.to_string_lossy()).await;
    }
    save_language(window, state, 1)
        .ok_or("unable to select English for visual acceptance")?
        .await;
    window.invoke_apply_theme(2);
    save_theme(window, state, 2)
        .ok_or("unable to select the dark theme for visual acceptance")?
        .await;
    prepare_profiles(window, state).await?;
    resize(window, state, 1280.0, 800.0);
    window.set_page(0);
    state.borrow().render(window);
    settle().await?;
    snapshot(window, output, "01-connections-en-dark", false)?;
    window.invoke_open_connection_menu(101, "prod-web-01".into(), false, true, true, false);
    settle().await?;
    snapshot(window, output, "01a-connections-menu-en-dark", false)?;
    window.set_connection_menu_open(false);
    settle().await?;

    // Use a synthetic endpoint and fingerprint for the first-contact sheet.
    window.invoke_open_ssh_login(
        101,
        "prod-web-01".into(),
        "10.12.21.22:22".into(),
        "deploy".into(),
        "SHA256:8Kq2Xv0y3cJ7pQd1sTn5rLb6hVw9uMzEfGa4iYk0oPc".into(),
        true,
        false,
    );
    settle().await?;
    snapshot(window, output, "01b-connections-ssh-login-en-dark", false)?;
    window.set_ssh_login_open(false);
    settle().await?;

    // A local shell shows the shell choice instead of a host field.
    window.set_name_input("Local workspace".into());
    window.set_address_input("".into());
    window.set_username_input("".into());
    window.set_form_protocol(4);
    window.set_form_shell(0);
    window.set_creating(true);
    settle().await?;
    snapshot(window, output, "02-connection-form-local-en-dark", false)?;

    window.set_name_input("prod-web-02".into());
    window.set_form_protocol(0);
    window.set_address_input("10.12.21.23:22".into());
    window.set_username_input("deploy".into());
    settle().await?;
    snapshot(window, output, "02a-connection-form-ssh-en-dark", false)?;
    window.set_creating(false);

    window.set_page(1);
    state.borrow().render_workspace(window);
    let local = state
        .borrow()
        .workspace
        .tabs()
        .next()
        .ok_or("missing initial visual session")?;
    wait_for_terminal(state, local).await?;
    send(
        state,
        local,
        b"deploy@local-shell:/srv/app$ git status --short\r\n M src/server.rs\r\n?? deploy/release-notes.md\r\n\r\ndeploy@local-shell:/srv/app$ ./deploy/check.sh production\r\n[14:32:08] INFO Health check https://127.0.0.1:8080/health\r\n[14:32:09] OK api ready 18ms\r\n[14:32:10] OK Database migrations: 0 pending\r\n\r\nAll deployment checks passed\r\n",
    )?;
    settle().await?;
    assert_output(window, "All deployment checks passed")?;
    snapshot(window, output, "03-workspace-single-en-dark", true)?;
    assert_styled_terminal(window, "03-workspace-single-en-dark")?;

    let primary = open(window, state, 101, None).await?;
    wait_for_terminal(state, primary).await?;
    send(
        state,
        primary,
        b"\x1b[2J\x1b[Hdeploy@prod-web-01:/srv/app$ systemctl status termera-api\r\n  termera-api.service - Termera API\r\n   Active: active (running)\r\n\r\n[14:32:12] OK All deployment checks passed\r\n",
    )?;
    settle().await?;
    assert_output(window, "All deployment checks passed")?;
    let pane = window
        .get_panes()
        .row_data(0)
        .ok_or("missing single-session terminal pane")?;
    if !pane.state_label.is_empty() || pane.cancellable {
        return Err("an active session must clear the connection notice".into());
    }
    let frame = pane
        .terminal_frames
        .row_data(0)
        .ok_or("missing single-session terminal frame")?;
    if frame.columns < 80 || frame.rows.row_count() < 24 {
        return Err("the standard desktop size must show at least 80×24 terminal cells".into());
    }
    snapshot(window, output, "11-compare-workspace-dark", true)?;

    window.invoke_apply_theme(1);
    settle().await?;
    snapshot(window, output, "12-compare-workspace-light", true)?;

    window.set_touch_platform(true);
    resize(window, state, 390.0, 844.0);
    settle().await?;
    if !window.get_phone_workspace() || window.get_sidebar_width() != 0.0 {
        return Err("the phone terminal must occupy the full width".into());
    }
    snapshot(window, output, "13-compare-mobile-light", true)?;
    window.set_touch_platform(false);
    for width in [320.0, 719.0, 720.0, 721.0] {
        resize(window, state, width, 480.0);
        if window.get_compact() != (width < 720.0) {
            return Err(format!("wrong layout at {width} logical px").into());
        }
    }
    resize(window, state, 1280.0, 800.0);
    window.invoke_apply_theme(2);

    let _secondary = open(window, state, 102, None).await?;
    let _staging = open(window, state, 103, None).await?;
    let _runner = open(window, state, 105, None).await?;
    state.borrow_mut().workspace.select_tab(1)?;
    let database = open(window, state, 104, Some(SplitDirection::Right)).await?;
    state.borrow().render_workspace(window);
    for session in visible_sessions(window, state) {
        wait_for_terminal(state, session).await?;
    }
    send(
        state,
        database,
        b"postgres@db-primary:~$ psql -c 'select pid, state from pg_stat_activity;'\r\n  pid  | state\r\n-------+--------\r\n 18421 | active\r\n 18422 | idle\r\n",
    )?;
    settle().await?;
    assert_output(window, "Active: active")?;
    snapshot(window, output, "04-workspace-tabs-split-en-dark", true)?;
    assert_styled_terminal(window, "04-workspace-tabs-split-en-dark")?;
    let fixture = tempfile::tempdir()?;
    std::fs::write(fixture.path().join("deploy.sh"), b"#!/bin/sh\n")?;
    std::fs::write(fixture.path().join("VERSION"), b"1.18.2\n")?;
    std::fs::create_dir(fixture.path().join("scripts"))?;
    super::files_view::mount(window, state, fixture.path().to_path_buf());
    settle().await?;
    window.set_files_dock_open(true);
    state.borrow().render(window);
    settle().await?;
    snapshot(window, output, "04a-workspace-files-dock-en-dark", false)?;
    window.set_files_dock_open(false);

    window.set_page(0);
    window.set_connection_filter(5);
    window.invoke_connection_filter_selected(5);
    state.borrow().render(window);
    settle().await?;
    if window.get_connections().row_count() < 5 {
        return Err("recent connections did not retain the opened targets".into());
    }
    snapshot(window, output, "04b-connections-recent-en-dark", false)?;
    window.set_connection_filter(0);
    window.invoke_connection_filter_selected(0);
    window.set_page(1);
    state.borrow().render_workspace(window);

    window.invoke_apply_theme(1);
    save_theme(window, state, 1)
        .ok_or("unable to select the light theme for visual acceptance")?
        .await;
    settle().await?;
    snapshot(window, output, "05-workspace-en-light", true)?;

    save_language(window, state, 2)
        .ok_or("unable to select Simplified Chinese for visual acceptance")?
        .await;
    window.set_touch_platform(true);
    resize(window, state, 390.0, 844.0);
    window.set_page(1);
    state.borrow().render(window);
    if !window.get_phone_workspace() || window.get_sidebar_width() != 0.0 {
        return Err("phone workspace did not make room for the terminal".into());
    }
    let active_pane = window.get_active_pane_id();
    window.set_page(0);
    window.set_page(1);
    if window.get_active_pane_id() != active_pane {
        return Err("mobile navigation changed the active terminal pane".into());
    }
    for session in visible_sessions(window, state) {
        wait_for_terminal(state, session).await?;
    }
    settle().await?;
    snapshot(window, output, "06-workspace-zh-light-compact", true)?;
    window.set_touch_platform(false);

    window.set_page(3);
    settle().await?;
    snapshot(window, output, "07-settings-zh-light-compact", false)?;
    window.set_legal_open(true);
    settle().await?;
    snapshot(window, output, "08-settings-legal-zh-light-compact", false)?;
    window.set_legal_open(false);

    window.set_page(0);
    state.borrow().render(window);
    settle().await?;
    snapshot(window, output, "09-connections-zh-light-compact", false)?;

    window.invoke_apply_theme(2);
    save_theme(window, state, 2)
        .ok_or("unable to restore the dark theme for visual acceptance")?
        .await;
    resize(window, state, 1280.0, 800.0);
    window.set_page(1);
    state.borrow().render(window);
    for session in visible_sessions(window, state) {
        wait_for_terminal(state, session).await?;
    }
    settle().await?;
    snapshot(window, output, "10-workspace-zh-dark", true)?;

    let revision = std::env::var("GITHUB_SHA").unwrap_or_else(|_| "local".into());
    std::fs::write(
        output.join("manifest.txt"),
        format!(
            "Termera native ShellWindow visual acceptance\nrevision={revision}\nscale={}\nrenderer=Slint testing backend with software framebuffer\ntransport=in-memory preview fixture; no network connections\n",
            window.window().scale_factor()
        ),
    )?;
    Ok(())
}

async fn prepare_profiles(window: &ShellWindow, state: &Gui) -> Result<(), Box<dyn StdError>> {
    let (app, owner) = {
        let shell = state.borrow();
        (shell.app.clone(), shell.owner)
    };
    let profiles = [
        ConnectionProfile::new(
            ConnectionId::new(1)?,
            "Local shell".into(),
            ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default,
            },
            None,
        )?,
        ssh(101, "prod-web-01", "10.12.21.22", 22, "deploy")?,
        ssh(102, "prod-web-02", "10.12.21.23", 22, "deploy")?,
        ssh(103, "staging-web", "10.12.22.10", 2222, "ops")?,
        ssh(104, "db-primary", "10.12.20.11", 22, "postgres")?,
        ssh(
            105,
            "build-runner-with-a-long-profile-name",
            "10.12.30.41",
            22,
            "ci",
        )?,
    ];
    for profile in profiles {
        app.save_connection(Shell::request(owner), profile).await?;
    }
    let profiles = app.list_connections(Shell::request(owner)).await?;
    state.borrow_mut().profiles = profiles;
    state.borrow().render(window);
    Ok(())
}

fn ssh(
    id: u128,
    name: &str,
    host: &str,
    port: u16,
    username: &str,
) -> Result<ConnectionProfile, Error> {
    let group = match id {
        101..=103 => "Production",
        104 => "Data",
        201..=202 => "生产",
        203 => "预发",
        _ => "Build",
    };
    let organization =
        crate::domain::ConnectionOrganization::new(Some(group.to_owned()), vec!["ssh".to_owned()])?;
    ConnectionProfile::new_with_organization(
        ConnectionId::new(id)?,
        name.into(),
        ConnectionTarget::Ssh {
            host: host.into(),
            port: NonZeroU16::new(port).ok_or(Error::InvalidInput)?,
            username: Some(username.into()),
        },
        None,
        organization,
    )
}

async fn open(
    window: &ShellWindow,
    state: &Gui,
    profile: u128,
    split: Option<SplitDirection>,
) -> Result<SessionId, Box<dyn StdError>> {
    let (app, owner) = {
        let shell = state.borrow();
        (shell.app.clone(), shell.owner)
    };
    let connection = ConnectionId::new(profile)?;
    let session = app
        .open_session(Shell::request(owner), connection, Capability::Terminal)
        .await?;
    let id = session.id;
    let store = state.borrow().store.clone();
    let opened_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    store
        .record_connection_opened(
            Shell::request(owner),
            termera_storage::RecentConnection {
                profile: connection,
                opened_at_unix_seconds: opened_at,
            },
        )
        .await?;
    let mut shell = state.borrow_mut();
    if !shell.recent.contains(&connection) {
        shell.recent.insert(0, connection);
    }
    shell.workspace.open_session(session, split)?;
    shell.render_workspace(window);
    drop(shell);
    observe_terminal_session(window, state, id);
    Ok(id)
}

fn assert_styled_terminal(window: &ShellWindow, name: &str) -> Result<(), Box<dyn StdError>> {
    let pixels = window.window().take_snapshot()?;
    let styled_pixels = pixels
        .as_slice()
        .iter()
        .filter(|pixel| [pixel.r, pixel.g, pixel.b] == [24, 64, 92])
        .count();
    if styled_pixels < 10 {
        return Err(format!("{name}: styled terminal cells are missing").into());
    }
    Ok(())
}

fn assert_output(window: &ShellWindow, needle: &str) -> Result<(), Box<dyn StdError>> {
    let found = window.get_panes().iter().any(|pane| {
        pane.terminal_frames.iter().any(|frame| {
            frame.rows.iter().any(|row| {
                row.glyphs
                    .iter()
                    .map(|glyph| glyph.content.to_string())
                    .collect::<String>()
                    .contains(needle)
            })
        })
    });
    if found {
        Ok(())
    } else {
        Err(format!("visible terminal model does not contain {needle}").into())
    }
}

fn visible_sessions(window: &ShellWindow, state: &Gui) -> Vec<SessionId> {
    state
        .borrow()
        .workspace
        .pane_layout(window.get_compact())
        .into_iter()
        .map(|pane| pane.pane.session)
        .collect()
}

fn send(state: &Gui, session: SessionId, text: &[u8]) -> Result<(), Error> {
    let shell = state.borrow();
    shell
        .terminals
        .manager()
        .send_input(shell.owner, session, text)
}

async fn connect_visual_host(
    window: &ShellWindow,
    state: &Gui,
    profile: u128,
    pin: &str,
) -> Result<SessionId, Box<dyn StdError>> {
    let id = ConnectionId::new(profile)?;
    let index = state
        .borrow()
        .profiles
        .iter()
        .position(|item| item.profile.id() == id)
        .ok_or("missing disposable SSH profile")? as i32;
    super::start(window, state, id, Capability::Terminal);
    for _ in 0..50 {
        if !window.get_ssh_login_fingerprint().is_empty() || !window.get_ssh_login_open() {
            break;
        }
        settle().await?;
    }
    if !window.get_ssh_login_open() || window.get_ssh_login_fingerprint().as_str() != pin {
        return Err("disposable SSH host did not offer its expected pinned key".into());
    }
    super::connect_ssh(
        window,
        state,
        index,
        "fixture",
        "disposable-fixture-password",
        pin,
    )?;
    let session = state.borrow().workspace.tabs().last().ok_or("no SSH tab")?;
    wait_for_terminal(state, session).await?;
    Ok(session)
}

async fn wait_for_output(window: &ShellWindow, text: &str) -> Result<(), Box<dyn StdError>> {
    for _ in 0..50 {
        if assert_output(window, text).is_ok() {
            break;
        }
        settle().await?;
    }
    assert_output(window, text)
}

async fn wait_for_ai_reply(window: &ShellWindow, token: &str) -> Result<(), Box<dyn StdError>> {
    for _ in 0..80 {
        if !window.get_ai_waiting() && window.get_ai_reply().contains(token) {
            return Ok(());
        }
        settle().await?;
    }
    Err(format!("the native AI dock did not return {token}").into())
}

fn verify_workspace_host(window: &ShellWindow, expected: &str) -> Result<(), Box<dyn StdError>> {
    if !window
        .get_connections()
        .iter()
        .any(|row| row.source_index == window.get_workspace_host_source() && row.title == expected)
    {
        return Err(
            format!("host highlight did not follow the focused SSH tab: {expected}").into(),
        );
    }
    Ok(())
}

async fn open_gateway(window: &ShellWindow) -> Result<(), Box<dyn StdError>> {
    window.invoke_open_settings();
    settle().await?;
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(
        window,
        window.get_ai_labels().gateway.as_str(),
    )
    .next()
    .ok_or("missing Gateway settings action")?
    .invoke_accessible_default_action();
    settle().await?;
    if window.get_settings_section() != 4 {
        return Err("failed to open Gateway settings".into());
    }
    Ok(())
}

async fn verify_visual_ai(window: &ShellWindow) -> Result<(), Box<dyn StdError>> {
    if let Ok(port) = std::env::var("TERMERA_VISUAL_AI_PORT") {
        let port = port.parse::<NonZeroU16>()?;
        open_gateway(window).await?;
        for mode in [1, 2] {
            window.invoke_gateway_request(
                0,
                mode,
                "https://fixture.invalid/v1".into(),
                "one, two".into(),
                "fixture-value".into(),
            );
            settle().await?;
            if window.get_gateway_mode() != mode
                || window.get_ai_model_names() != "one, two"
                || window.get_ai_config_status() != 1
            {
                return Err("temporary HTTPS gateway failed".into());
            }
            window.invoke_gateway_request(
                0,
                mode,
                "http://127.0.0.1/v1".into(),
                "three".into(),
                "fixture-value".into(),
            );
            if window.get_ai_config_status() != -1
                || window.get_ai_endpoint() != "https://fixture.invalid/v1"
            {
                return Err("credentialed HTTP changed the active gateway".into());
            }
        }
        window.invoke_ai_configure(
            format!("http://127.0.0.1:{port}/v1").into(),
            "fixture-local".into(),
        );
        if window.get_ai_config_status() != 1 || window.get_ai_model_names() != "fixture-local" {
            return Err("local model was not applied".into());
        }
        window.set_page(super::WINDOW_WORKSPACE);
        settle().await?;
    }
    window.invoke_ai_toggle();
    if window.get_ai_tabs().row_count() != 1 || !window.get_ai_target().contains("atlas-prod") {
        return Err("first native AI chat was not bound to the production SSH tab".into());
    }
    let first = window.get_ai_active();
    window.invoke_ai_edit("请核对生产连接状态 VERIFY-CHAT-A".into());
    window.invoke_ai_capture();
    if !window.get_ai_reviewing()
        || !window
            .get_ai_excerpt()
            .contains("atlas-prod / SSH session A")
    {
        return Err("missing active SSH excerpt".into());
    }
    window.invoke_ai_trim("SSH session A".into());
    window.invoke_ai_send();
    if window.get_ai_waiting() || !window.get_ai_reviewing() {
        return Err("ordinary Send accepted an attachment".into());
    }
    window.invoke_tab_selected(1);
    window.invoke_ai_share("SSH session A".into());
    if window.get_ai_waiting() || !window.get_ai_reviewing() {
        return Err("terminal selection moved to another session".into());
    }
    window.invoke_tab_selected(0);
    window.invoke_ai_share("SSH session A".into());
    if window.get_ai_reviewing() || !window.get_ai_excerpt().is_empty() {
        return Err("one-shot excerpt retained after sending".into());
    }
    wait_for_ai_reply(window, "CHAT-A-ONLY").await?;
    let reply = window.get_ai_reply();
    let original_pane = window.get_active_pane_id();
    let stage = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
        window,
        window.get_ai_labels().stage.as_str(),
    )
    .next()
    .ok_or("missing terminal draft action")?;
    stage.invoke_accessible_default_action();
    if window.get_command_draft() != "printf DRAFT-ONLY" {
        return Err("the suggestion did not enter the bound terminal draft".into());
    }
    window.set_command_draft("printf EDITED-ONLY".into());
    window.invoke_command_edit(original_pane, window.get_command_draft());
    window.invoke_ai_stage(1, reply.clone());
    if window.get_command_draft() != "printf EDITED-ONLY" {
        return Err("an existing terminal draft was overwritten".into());
    }
    window.invoke_ai_edit("先保留这条草稿".into());
    window.invoke_tab_selected(1);
    verify_workspace_host(window, "atlas-staging")?;
    window.invoke_ai_stage(1, reply);
    window.invoke_command_discard(original_pane);
    if !window.get_command_draft().is_empty() {
        return Err("the production draft reached the staging session".into());
    }
    if !window.get_ai_target().contains("atlas-prod") {
        return Err("switching the terminal silently rebound the existing AI chat".into());
    }
    window.invoke_ai_new();
    if window.get_ai_tabs().row_count() != 2 || !window.get_ai_target().contains("atlas-staging") {
        return Err("second native AI chat was not bound to the staging SSH tab".into());
    }
    if window.get_ai_reply().contains("CHAT-A-ONLY") || !window.get_ai_draft().is_empty() {
        return Err("the second native AI chat inherited the first chat's state".into());
    }
    window.invoke_ai_edit("请核对预发连接状态 VERIFY-CHAT-B".into());
    window.invoke_ai_send();
    wait_for_ai_reply(window, "CHAT-B-ONLY").await?;
    window.invoke_tab_selected(0);
    verify_workspace_host(window, "atlas-prod")?;
    if !window.get_ai_target().contains("atlas-staging") {
        return Err("the second chat did not retain its original SSH binding".into());
    }
    window.invoke_ai_select(first);
    if !window.get_ai_target().contains("atlas-prod")
        || window.get_ai_draft() != "先保留这条草稿"
        || !window.get_ai_reply().contains("CHAT-A-ONLY")
        || window.get_ai_reply().contains("CHAT-B-ONLY")
    {
        return Err("returning to the first AI chat lost its target, draft, or reply".into());
    }
    if window.get_command_draft() != "printf EDITED-ONLY"
        || assert_output(window, "DRAFT-ONLY").is_ok()
        || assert_output(window, "EDITED-ONLY").is_ok()
    {
        return Err("draft was lost or sent to the SSH echo fixture".into());
    }
    window.invoke_command_discard(original_pane);
    if !window.get_command_draft().is_empty() {
        return Err("draft not discarded".into());
    }
    window.invoke_ai_edit("".into());
    window.invoke_ai_new();
    let temporary = window.get_ai_active();
    window.invoke_ai_capture();
    window.invoke_ai_edit("temporary draft".into());
    window.invoke_tab_selected(1);
    let token = window.get_ai_rebind_token();
    if token.is_empty() || !window.get_ai_destination().contains("atlas-staging") {
        return Err("no explicit SSH destination to review".into());
    }
    window.invoke_tab_selected(0);
    window.invoke_ai_rebind(token.clone());
    if window.get_ai_draft() != "temporary draft" || !window.get_ai_reviewing() {
        return Err("stale rebind changed the selected conversation".into());
    }
    window.invoke_tab_selected(1);
    window.invoke_ai_rebind(token);
    if !window.get_ai_target().contains("atlas-staging")
        || !window.get_ai_draft().is_empty()
        || window.get_ai_reviewing()
    {
        return Err("rebinding retained the former target's context".into());
    }
    window.invoke_ai_close(temporary);
    window.invoke_tab_selected(0);
    window.invoke_ai_select(first);
    window.invoke_ai_toggle();
    Ok(())
}

// This path is opt-in, uses a fresh in-memory store and never targets a user
// profile. The fixture publishes an ephemeral IPv4 loopback port and a pin
// over a local pipe. A mismatch is fatal before the test login is submitted.
async fn capture_loopback(
    window: &ShellWindow,
    state: &Gui,
    output: &Path,
    fixture: &str,
) -> Result<(), Box<dyn StdError>> {
    let (address, pin) = fixture.split_once(' ').ok_or("missing SSH fixture pin")?;
    let address: std::net::SocketAddrV4 = address.parse()?;
    if *address.ip() != std::net::Ipv4Addr::LOCALHOST || address.port() == 0 {
        return Err("visual SSH fixture must be on 127.0.0.1".into());
    }
    if !state.borrow().profiles.is_empty() || state.borrow().workspace.tabs().next().is_some() {
        return Err("expected a clean start without profiles or sessions".into());
    }
    resize(window, state, 1440.0, 900.0);
    for (language, name) in [(1, "en"), (2, "zh")] {
        save_language(window, state, language)
            .ok_or("cannot set the clean-start language")?
            .await;
        settle().await?;
        snapshot(window, output, &format!("01-clean-{name}"), false)?;
    }
    let (app, owner) = {
        let shell = state.borrow();
        (shell.app.clone(), shell.owner)
    };
    // All three entries target the disposable, pinned loopback endpoint.
    // Use two distinct logged-in sessions and keep the third host saved only.
    for (id, name) in [
        (201, "atlas-prod"),
        (202, "relay-sg"),
        (203, "atlas-staging"),
    ] {
        let profile = ssh(id, name, "127.0.0.1", address.port(), "fixture")?;
        app.save_connection(Shell::request(owner), profile).await?;
    }
    let profiles = app.list_connections(Shell::request(owner)).await?;
    state.borrow_mut().profiles = profiles;
    state.borrow().render(window);
    let first = connect_visual_host(window, state, 201, pin).await?;
    let second = connect_visual_host(window, state, 203, pin).await?;
    if first == second || state.borrow().workspace.tabs().count() != 2 {
        return Err("expected two independent native SSH tabs".into());
    }
    let marker = "atlas-prod / SSH session A";
    let second_marker = "atlas-staging / SSH session B";
    // Echo-only fixture strings, not commands.
    send(state, second, second_marker.as_bytes())?;
    wait_for_output(window, second_marker).await?;
    window.invoke_tab_selected(0);
    send(state, first, marker.as_bytes())?;
    wait_for_output(window, marker).await?;
    if assert_output(window, second_marker).is_ok() {
        return Err("the active terminal unexpectedly shows output from the other SSH tab".into());
    }
    verify_visual_ai(window).await?;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join("archive"))?;
    std::fs::write(root.path().join("archive/README.txt"), b"Existing file")?;
    std::fs::write(root.path().join("README.txt"), b"Disposable local file")?;
    std::fs::write(
        root.path().join("测试文件.txt"),
        b"Disposable local CJK filename",
    )?;
    let mut updates = state.borrow().files.file_updates();
    super::files_view::mount(window, state, root.path().to_path_buf());
    super::files_view::applied(&mut updates).await?;
    if !window
        .get_files_left_rows()
        .iter()
        .any(|row| row.name == "README.txt")
    {
        return Err("temporary local file not visible in Files".into());
    }
    for (index, name) in [(2, "zh"), (1, "en")] {
        window.set_page(1);
        save_language(window, state, index)
            .ok_or("cannot set the workspace language")?
            .await;
        settle().await?;
        if !window.get_desktop_tools() {
            return Err("right-side desktop tools unavailable".into());
        }
        assert_output(window, marker)?;
        snapshot(window, output, &format!("02-ssh-{name}"), true)?;
        window.invoke_ai_toggle();
        settle().await?;
        assert_output(window, marker)?;
        if window.get_ai_tabs().row_count() != 2 || !window.get_ai_reply().contains("CHAT-A-ONLY") {
            return Err("reopening the AI dock lost the connected conversation".into());
        }
        let ai_dock = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_text().ai_title.as_str(),
        )
        .find(|element| {
            let position = element.absolute_position();
            let size = element.size();
            position.x >= 980.0
                && (40.0..=140.0).contains(&position.y)
                && (320.0..=390.0).contains(&size.width)
                && size.height >= 650.0
                && position.x + size.width <= 1405.0
        });
        if ai_dock.is_none() {
            return Err(
                "the AI workbench is not visibly docked beside the desktop terminal".into(),
            );
        }
        snapshot(window, output, &format!("06-ssh-ai-workbench-{name}"), true)?;
        window.invoke_ai_toggle();
        window.set_files_dock_open(true);
        state.borrow().render(window);
        settle().await?;
        snapshot(window, output, &format!("03-ssh-local-files-{name}"), true)?;
        // Directory enumeration order differs by filesystem. Keep the first-row
        // limit, then check every fixture against the actual list and dock.
        let list = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_file_strings().entries.as_str(),
        )
        .next()
        .ok_or("missing file list")?;
        let multi = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_files_selection_text().multi_select.as_str(),
        )
        .next()
        .ok_or("missing desktop multi-select")?;
        if multi.size().width < 80.0 || multi.size().height < 32.0 {
            return Err(format!("collapsed multi-select: {:?}", multi.size()).into());
        }
        let origin = list.absolute_position();
        let bounds = list.size();
        if origin.x < 900.0
            || origin.y < 40.0
            || origin.y >= 450.0
            || origin.x + bounds.width > 1405.0
            || origin.y + bounds.height >= 900.0
        {
            return Err(format!("Files dock list outside viewport: {origin:?} {bounds:?}").into());
        }
        for filename in ["archive", "README.txt", "测试文件.txt"] {
            let file =
                i_slint_backend_testing::ElementHandle::find_by_accessible_label(window, filename)
                    .next()
                    .ok_or("missing mounted file row")?;
            let position = file.absolute_position();
            let size = file.size();
            if position.x < origin.x - 1.0
                || position.y < origin.y - 1.0
                || size.height < 12.0
                || size.width < 100.0
                || position.y + size.height > origin.y + bounds.height + 1.0
                || position.x + size.width > origin.x + bounds.width + 1.0
            {
                return Err(format!(
                    "File {filename} outside list: {position:?} {size:?} in {origin:?} {bounds:?}"
                )
                .into());
            }
        }
        window.set_files_dock_open(false);
        window.set_transfer_dock_open(true);
        state.borrow().render(window);
        settle().await?;
        snapshot(window, output, &format!("04-ssh-transfers-{name}"), true)?;
        window.set_transfer_dock_open(false);
        window.set_files_dock_open(true);
        if name == "zh" {
            let archive = window
                .get_files_right_rows()
                .iter()
                .position(|row| row.directory && row.name == "archive")
                .ok_or("missing destination folder")?;
            window.invoke_files_navigate(1, archive as i32);
            super::files_view::applied(&mut updates).await?;
        }
        let readme = window
            .get_files_left_rows()
            .iter()
            .position(|row| row.name == "README.txt")
            .ok_or("missing source")?;
        window.invoke_files_select(0, readme as i32);
        window.invoke_files_copy(0);
        super::files_view::applied(&mut updates).await?;
        if !window.get_files_notice().contains("README (2).txt")
            || !window.get_files_retry_available()
            || std::fs::read(root.path().join("archive/README.txt"))? != b"Existing file"
        {
            return Err("transfer did not preserve the conflicting file".into());
        }
        settle().await?;
        snapshot(window, output, &format!("07-ssh-conflict-{name}"), true)?;
        window.set_files_dock_open(false);
        window.set_transfer_dock_open(true);
        state.borrow().render(window);
        settle().await?;
        let row = window
            .get_transfer_rows()
            .row_data(0)
            .ok_or("missing interrupted transfer")?;
        if !row.review || !row.path.contains("README.txt") {
            return Err("the transfer dock lost its conflict".into());
        }
        let review = format!("{} {}", row.action, row.path);
        let item =
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(window, &review)
                .next()
                .ok_or("missing review action")?;
        if item.size().height < 32.0 || item.absolute_position().y + item.size().height > 900.0 {
            return Err("interrupted transfer action is clipped".into());
        }
        item.invoke_accessible_default_action();
        settle().await?;
        snapshot(window, output, &format!("09-transfer-review-{name}"), true)?;
        window.set_transfer_dock_open(false);
        window.set_files_dock_open(true);
        state.borrow().render(window);
        settle().await?;
        let action = |label: &str| {
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(window, label).find(
                |element| {
                    let pos = element.absolute_position();
                    let size = element.size();
                    pos.x > 900.0
                        && pos.y > origin.y
                        && pos.x + size.width <= 1405.0
                        && pos.y + size.height < 900.0
                        && size.height >= 32.0
                        && element.accessible_enabled() == Some(true)
                },
            )
        };
        action(window.get_files_retry_label().as_str()).ok_or("missing inline Keep both")?;
        action(window.get_files_discard_partial_label().as_str())
            .ok_or("missing inline Cancel")?
            .invoke_accessible_default_action();
        if window.get_files_retry_available()
            || root.path().join("archive/README (2).txt").exists()
            || std::fs::read(root.path().join("archive/README.txt"))? != b"Existing file"
            || std::fs::read_dir(root.path().join("archive"))?.count() != 1
        {
            return Err("cancelling a file conflict started a copy".into());
        }
        window.set_files_dock_open(false);
        open_gateway(window).await?;
        if !window.get_ai_config_locked() {
            return Err("gateway still editable with retained messages".into());
        }
        snapshot(window, output, &format!("05-settings-{name}"), false)?;
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_text().terminal_settings.as_str(),
        )
        .next()
        .ok_or("missing Terminal settings action")?
        .invoke_accessible_default_action();
        settle().await?;
        if window.get_settings_section() != 3 {
            return Err("failed to open Terminal settings".into());
        }
        snapshot(
            window,
            output,
            &format!("08-settings-terminal-{name}"),
            false,
        )?;
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            window,
            window.get_transfer_settings_title().as_str(),
        )
        .next()
        .ok_or("missing transfer settings")?
        .invoke_accessible_default_action();
        settle().await?;
        if window.get_settings_section() != 6 {
            return Err("failed to open transfer settings".into());
        }
        snapshot(
            window,
            output,
            &format!("10-settings-transfers-{name}"),
            false,
        )?;
        #[cfg(windows)]
        {
            window.set_page(2);
            settle().await?;
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(
                window,
                window.get_text().monitor_start.as_str(),
            )
            .next()
            .ok_or("missing activity monitor")?
            .invoke_accessible_default_action();
            super::monitor::wait_for_readings(window).await?;
            settle().await?;
            snapshot(window, output, &format!("11-monitor-{name}"), false)?;
            window.set_page(1);
            settle().await?;
            if window.get_monitor_open() {
                return Err("activity sampling did not stop".into());
            }
        }
    }
    Ok(())
}
