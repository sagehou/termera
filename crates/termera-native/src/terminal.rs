// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    rc::Rc,
    sync::Arc,
};

#[cfg(not(target_os = "android"))]
use std::{
    cell::Cell,
    error::Error as StdError,
    time::{Duration, Instant},
};

#[cfg(not(target_os = "android"))]
use slint::ComponentHandle;
use slint::{Color, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use termera_session::{ConnectMode, Connector, SessionManager, SessionPolicy, Transport};
use termera_settings::{Rgb, TerminalTheme};
#[cfg(not(target_os = "android"))]
use termera_terminal::Screen;
use termera_terminal::ghostty::{ColorDefaults, ImageLayer, Limits};
use termera_terminal::{TerminalRuntime, Viewport, ViewportRow};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Handle,
    sync::{oneshot, watch},
};

use super::domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, Owner, Session,
    SessionId, SessionState,
};
#[cfg(not(target_os = "android"))]
use super::shell::TerminalProofWindow;
use super::shell::{
    TerminalBackground, TerminalFrame, TerminalGlyph, TerminalPicture, TerminalRow, model,
};

const FIXTURE: &str =
    "\x1b[?2027h\x1b[1;38;2;240;245;250;48;2;24;64;92m e\u{301}界👩\u{200d}💻 \x1b[0m";

/// Deterministic stream used by the smoke and visual fixtures, so a screenshot
/// never depends on the build agent's login shell.
pub(super) struct FixtureConnector;

impl Connector for FixtureConnector {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        match target {
            ConnectionTarget::LocalShell { .. } | ConnectionTarget::Ssh { .. } => {
                &[Capability::Terminal]
            }
            _ => &[],
        }
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        _: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            if mode == ConnectMode::Resume {
                return Err(Error::Unsupported);
            }
            let (stream, mut fixture) = tokio::io::duplex(4096);
            tokio::spawn(async move {
                if session.capability == Capability::Terminal
                    && fixture.write_all(FIXTURE.as_bytes()).await.is_err()
                {
                    return;
                }
                let mut input = [0; 4096];
                while let Ok(size) = fixture.read(&mut input).await {
                    if size == 0 || fixture.write_all(&input[..size]).await.is_err() {
                        break;
                    }
                }
            });
            Ok(Box::new(stream) as Box<dyn Transport>)
        })
    }
}

fn color_defaults(theme: &TerminalTheme) -> ColorDefaults {
    let palette = theme.palette();
    let rgb = |c: Rgb| [c.red(), c.green(), c.blue()];
    ColorDefaults {
        foreground: rgb(palette.foreground()),
        background: rgb(palette.background()),
        cursor: rgb(palette.cursor()),
        ansi: palette.ansi().map(rgb),
    }
}

pub(super) struct Terminals {
    colors: watch::Sender<ColorDefaults>,
    engine: Rc<TerminalRuntime>,
    manager: Arc<SessionManager>,
    runtime: Handle,
    limits: watch::Sender<Limits>,
    views: RefCell<BTreeMap<SessionId, TerminalView>>,
}

struct TerminalView {
    frames: Rc<VecModel<TerminalFrame>>,
    _stop: oneshot::Sender<()>,
    ready: watch::Receiver<bool>,
}

impl Terminals {
    pub(super) fn new(
        runtime: Handle,
        source: Arc<dyn Connector>,
    ) -> std::io::Result<(Self, Arc<SessionManager>)> {
        let engine = Rc::new(TerminalRuntime::new()?);
        let (limits, receiver) = watch::channel(Limits::default());
        let (colors, palette) = watch::channel(color_defaults(&TerminalTheme::default()));
        let connector = engine.connector_with_display(source, receiver, Some(palette));
        let manager = Arc::new(SessionManager::new(
            runtime.clone(),
            Arc::new(connector),
            SessionPolicy::default(),
        ));
        Ok((
            Self {
                engine,
                manager: manager.clone(),
                runtime,
                limits,
                colors,
                views: RefCell::new(BTreeMap::new()),
            },
            manager,
        ))
    }

    pub(super) fn connector(&self, source: Arc<dyn Connector>) -> impl Connector + use<> {
        self.engine.connector_with_display(
            source,
            self.limits.subscribe(),
            Some(self.colors.subscribe()),
        )
    }

    pub(super) fn set_palette(&self, theme: &TerminalTheme) {
        let defaults = color_defaults(theme);
        self.colors.send_if_modified(|current| {
            if *current == defaults {
                return false;
            }
            *current = defaults;
            true
        });
    }

    pub(super) fn set_scrollback(&self, lines: u16) {
        self.limits.send_replace(Limits {
            scrollback_lines: usize::from(lines),
            ..Limits::default()
        });
    }

    pub(super) fn manager(&self) -> &Arc<SessionManager> {
        &self.manager
    }

    pub(super) fn runtime(&self) -> &Handle {
        &self.runtime
    }

    pub(super) fn engine(&self) -> Rc<TerminalRuntime> {
        self.engine.clone()
    }

    pub(super) fn close(&self, owner: Owner, id: SessionId) {
        let manager = self.manager.clone();
        self.runtime.spawn(async move {
            let _ = manager.close(owner, id).await;
        });
    }

    pub(super) fn keep_views(&self, visible: impl Fn(SessionId) -> bool) {
        self.views.borrow_mut().retain(|id, _| visible(*id));
    }

    pub(super) fn view_ready(&self, id: SessionId) -> Option<watch::Receiver<bool>> {
        self.views.borrow().get(&id).map(|view| view.ready.clone())
    }

    pub(super) fn view(&self, owner: Owner, id: SessionId) -> ModelRc<TerminalFrame> {
        let mut views = self.views.borrow_mut();
        if let Some(view) = views.get(&id) {
            return view.frames.clone().into();
        }
        let Ok(subscription) = self.manager.subscribe(owner, id) else {
            return ModelRc::default();
        };
        let engine = Rc::downgrade(&self.engine);
        let frames = Rc::new(VecModel::default());
        let target = frames.clone();
        let (stop, stopped) = oneshot::channel();
        let (shown, ready) = watch::channel(false);
        let observe = async move {
            let mut states = subscription.state;
            loop {
                match states.current().state {
                    SessionState::Active => break,
                    SessionState::Closing | SessionState::Closed | SessionState::Failed(_) => {
                        return;
                    }
                    _ => {
                        if states.recv().await.is_none() {
                            return;
                        }
                    }
                }
            }
            let Some(mut source) = engine
                .upgrade()
                .and_then(|engine| engine.attach(owner, id).ok())
            else {
                return;
            };
            let mut previous = None;
            loop {
                let viewport = source.borrow_and_update().clone();
                if let Some(viewport) = viewport {
                    present(&target, previous.as_deref(), &viewport);
                    if previous.is_none() {
                        shown.send_replace(true);
                    }
                    previous = Some(viewport);
                }
                if source.changed().await.is_err() {
                    return;
                }
            }
        };
        if slint::spawn_local(async move {
            tokio::select! { _ = stopped => {}, _ = observe => {} }
        })
        .is_err()
        {
            return ModelRc::default();
        }
        views.insert(
            id,
            TerminalView {
                frames: frames.clone(),
                _stop: stop,
                ready,
            },
        );
        frames.into()
    }
}

fn terminal_color([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn render_row(row: &ViewportRow) -> TerminalRow {
    TerminalRow {
        backgrounds: model(row.backgrounds.iter().map(|run| TerminalBackground {
            column: i32::from(run.column),
            columns: i32::from(run.width),
            color: terminal_color(run.color),
        })),
        glyphs: model(row.glyphs.iter().map(|glyph| TerminalGlyph {
            column: i32::from(glyph.column),
            columns: i32::from(glyph.width),
            content: glyph.text.as_str().into(),
            color: terminal_color(glyph.color),
            bold: glyph.bold,
        })),
    }
}

// The previous viewport belongs to this subscription. Compare actual rows,
// since watch can coalesce any number of intermediate frames while we draw.
fn present(target: &VecModel<TerminalFrame>, previous: Option<&Viewport>, next: &Viewport) {
    let Some(mut current) = target.row_data(0) else {
        target.push(frame(next));
        return;
    };
    let Some(old) = previous.filter(|old| {
        old.state.cols == next.state.cols
            && old.rows.len() == next.rows.len()
            && old.images.is_empty()
            && next.images.is_empty()
    }) else {
        target.set_row_data(0, frame(next));
        return;
    };
    // Cache old positions only for a scroll or multi-row edit. Collect
    // replacements before mutating the model so both directions are safe.
    let mut changes = old
        .rows
        .iter()
        .zip(&next.rows)
        .enumerate()
        .filter(|(_, (before, after))| !Arc::ptr_eq(before, after) && before != after)
        .map(|(index, (_, after))| (index, after));
    if let Some((first, row)) = changes.next() {
        if let Some(second) = changes.next() {
            let positions: HashMap<_, _> = old
                .rows
                .iter()
                .enumerate()
                .map(|(i, previous)| (Arc::as_ptr(previous), i))
                .collect();
            let updates: Vec<_> = [(first, row), second]
                .into_iter()
                .chain(changes)
                .map(|(index, after)| {
                    let rendered = positions
                        .get(&Arc::as_ptr(after))
                        .and_then(|&i| current.rows.row_data(i))
                        .unwrap_or_else(|| render_row(after));
                    (index, rendered)
                })
                .collect();
            for (index, rendered) in updates {
                current.rows.set_row_data(index, rendered);
            }
        } else {
            current.rows.set_row_data(first, render_row(row));
        }
    }
    if old.state.cursor_x != next.state.cursor_x
        || old.state.cursor_y != next.state.cursor_y
        || old.state.cursor_visible() != next.state.cursor_visible()
    {
        current.cursor_row = i32::from(next.state.cursor_y);
        current.cursor_column = i32::from(next.state.cursor_x);
        current.cursor_visible = next.state.cursor_visible();
        target.set_row_data(0, current);
    }
}

fn frame(viewport: &Viewport) -> TerminalFrame {
    let mut below_background = Vec::new();
    let mut below_text = Vec::new();
    let mut above_text = Vec::new();
    for image in &viewport.images {
        let list = match image.layer {
            ImageLayer::BelowBackground => &mut below_background,
            ImageLayer::BelowText => &mut below_text,
            ImageLayer::AboveText => &mut above_text,
        };
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            image.pixels.as_flattened(),
            image.texture_size[0],
            image.texture_size[1],
        );
        list.push(TerminalPicture {
            column: image.cell[0],
            row: image.cell[1],
            offset_x: image.offset[0] as f32,
            offset_y: image.offset[1] as f32,
            pixel_width: image.draw_size[0] as f32,
            pixel_height: image.draw_size[1] as f32,
            source: Image::from_rgba8(buffer),
        });
    }
    TerminalFrame {
        columns: i32::from(viewport.state.cols),
        rows: model(viewport.rows.iter().map(|row| render_row(row))),
        cursor_row: i32::from(viewport.state.cursor_y),
        cursor_column: i32::from(viewport.state.cursor_x),
        cursor_visible: viewport.state.cursor_visible(),
        below_background: model(below_background),
        below_text: model(below_text),
        above_text: model(above_text),
    }
}

pub(super) fn visible_text(frame: &TerminalFrame) -> String {
    let mut text = String::new();
    for (index, row) in frame.rows.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let mut column = 0;
        for glyph in row.glyphs.iter() {
            text.extend(std::iter::repeat_n(
                ' ',
                (glyph.column - column).max(0) as usize,
            ));
            text.push_str(glyph.content.as_str());
            column = glyph.column + glyph.columns;
        }
    }
    text.truncate(text.trim_end_matches('\n').len());
    text
}

#[cfg(all(feature = "shell-tests", not(target_os = "android")))]
fn check_native_input() {
    use super::shell::TerminalInputProbe;
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        SharedString,
        platform::{Key, WindowEvent},
    };

    let probe = TerminalInputProbe::new().unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    probe.on_committed(move |value| log.borrow_mut().push(("text", value)));
    let log = events.clone();
    probe.on_pasted(move |value| log.borrow_mut().push(("paste", value)));
    let log = events.clone();
    probe.on_special_key(move |key| log.borrow_mut().push(("key", key)));
    let log = events.clone();
    probe.on_find(move |value| log.borrow_mut().push(("find", value)));
    let commands = Rc::new(Cell::new(0));
    let opened = commands.clone();
    probe.on_commands_requested(move || opened.set(opened.get() + 1));
    let scrolls = Rc::new(RefCell::new(Vec::new()));
    let steps = scrolls.clone();
    probe.on_scroll_page(move |delta, prompts| steps.borrow_mut().push((delta, prompts)));
    probe.set_selection_text("界 👩\u{200d}💻".into());
    probe.show().unwrap();
    probe
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));

    let click = |label| {
        ElementHandle::find_by_accessible_label(&probe, label)
            .next()
            .unwrap()
            .invoke_accessible_default_action();
    };
    let keys = |keys: &[SharedString]| {
        for text in keys {
            probe
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        }
        for text in keys.iter().rev() {
            probe
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.clone() });
        }
    };

    click("Capture input");
    assert!(probe.get_captured());
    keys(&["中文".into()]);
    keys(&[Key::UpArrow.into()]);
    keys(&[Key::Escape.into()]);
    keys(&[Key::Control.into(), "c".into()]);
    let shortcut = if cfg!(target_os = "macos") {
        Key::Meta
    } else {
        Key::Control
    };
    probe.invoke_set_clipboard("測試\n中文".into());
    keys(&[shortcut.into(), "v".into()]);
    keys(&[Key::Control.into(), Key::Shift.into(), "p".into()]);
    assert_eq!(commands.get(), 1);
    keys(&[Key::Shift.into(), Key::PageUp.into()]);
    keys(&[Key::Control.into(), Key::Shift.into(), Key::PageDown.into()]);
    assert_eq!(&*scrolls.borrow(), &[(-1, false), (1, true)]);
    // Windows consumes Alt as a menu modifier, so the release chord also
    // accepts Ctrl+Shift+Home, which every platform delivers.
    let release = if cfg!(windows) {
        [Key::Control.into(), Key::Shift.into(), Key::Home.into()]
    } else {
        [Key::Control.into(), Key::Alt.into(), Key::Home.into()]
    };
    keys(&release);
    assert!(!probe.get_captured());

    click("Select text");
    keys(&[shortcut.into(), "a".into()]);
    keys(&[shortcut.into(), "c".into()]);
    // Selection copy is handled by the platform text control. Asserting the
    // round trip would test the host clipboard service, which hosted macOS
    // runners do not provide; what matters here is that the shortcut never
    // reaches the remote shell as input.
    assert_eq!(probe.get_selection_text(), "界 👩\u{200d}💻");
    let selection = ElementHandle::find_by_accessible_label(&probe, "Select text")
        .find(|element| element.accessible_checked() == Some(true))
        .expect("select mode should remain active after copying");
    keys(&[Key::Escape.into()]);
    assert_ne!(selection.accessible_checked(), Some(true));
    assert!(!probe.get_captured());
    click("Find in terminal");
    keys(&["界".into()]);
    keys(&[Key::Return.into()]);
    // Find opened from the toolbar must not start sending keys to the shell.
    keys(&[Key::Escape.into()]);
    assert!(!probe.get_captured());
    click("Capture input");
    keys(&[Key::Control.into(), "f".into()]);
    keys(&[shortcut.into(), Key::Shift.into(), "F".into()]);
    assert!(!probe.get_captured());
    keys(&["中文".into()]);
    keys(&[Key::Return.into()]);
    keys(&[Key::Escape.into()]);
    assert!(probe.get_captured());
    keys(&["x".into()]);
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .cloned()
            .collect::<Vec<_>>(),
        [
            ("text", "中文".into()),
            ("key", "up".into()),
            ("key", "escape".into()),
            ("key", "interrupt".into()),
            ("paste", "測試\n中文".into()),
            ("find", "界".into()),
            ("key", "ctrl-f".into()),
            ("find", "中文".into()),
            ("text", "x".into()),
        ],
    );
    probe.hide().unwrap();
}

#[cfg(not(target_os = "android"))]
fn fixture_frame() -> Result<TerminalFrame, Box<dyn StdError>> {
    let now = Instant::now();
    let mut screen = Screen::new(36, 10, Limits::default())?;
    screen.ingest(FIXTURE.as_bytes(), now)?;
    screen.ingest(
        b"\x1b7\x1b[3;3H\x1b_Ga=T,f=24,s=1,v=1,i=1,c=1,r=1;AP8A\x1b\\\x1b8",
        now,
    )?;
    let viewport = screen
        .viewport(now)?
        .ok_or("terminal fixture has no viewport")?;
    Ok(frame(&viewport))
}

#[cfg(not(target_os = "android"))]
pub fn run_terminal_smoke() -> Result<(), Box<dyn StdError>> {
    #[cfg(feature = "shell-tests")]
    check_prompt_updates()?;
    let window = TerminalProofWindow::new()?;
    window.set_frame(fixture_frame()?);
    window.show()?;
    let completed = Rc::new(Cell::new(false));
    let observed = completed.clone();
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::from_millis(150), move || {
        if let Some(window) = weak.upgrade() {
            let snapshot = window
                .window()
                .take_snapshot()
                .expect("terminal window snapshot");
            let rendered = snapshot
                .as_slice()
                .iter()
                .filter(|pixel| [pixel.r, pixel.g, pixel.b] == [24, 64, 92])
                .count();
            assert!(
                rendered > 300,
                "ANSI color should reach the native framebuffer"
            );
            assert!(
                snapshot
                    .as_slice()
                    .iter()
                    .filter(|pixel| [pixel.r, pixel.g, pixel.b] == [0, 255, 0])
                    .count()
                    > 50,
                "Kitty image pixels should reach the native framebuffer"
            );
            if std::env::var("SLINT_SCALE_FACTOR").as_deref() == Ok("2") {
                assert_eq!(window.window().scale_factor(), 2.0);
                assert!(snapshot.width() >= 640 && snapshot.height() >= 360);
            }
            #[cfg(feature = "shell-tests")]
            check_native_input();
            observed.set(true);
            window.hide().expect("close terminal smoke window");
        }
    });
    slint::run_event_loop()?;
    if completed.get() {
        Ok(())
    } else {
        Err("terminal window closed before verification".into())
    }
}

// Keep parsing, transport, GPU and window startup out of the row-model sample.
// Only the deterministic reuse count is a gate. CI timings are diagnostic.
#[cfg(all(feature = "shell-tests", not(target_os = "android")))]
fn check_prompt_updates() -> Result<(), Box<dyn StdError>> {
    const FRAMES: usize = 64;
    let now = Instant::now();
    let line = "a".repeat(100);
    let content = (0..40)
        .map(|i| format!("{i:02} {line}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    for (workload, input, offset) in [("prompt", "\r> ", 0), ("scroll", "\r\n40", 1)] {
        let mut screen = Screen::new(120, 40, Limits::default())?;
        screen.ingest(content.as_bytes(), now)?;
        let first = screen.viewport(now)?.ok_or("missing initial viewport")?;
        screen.ingest(input.as_bytes(), now)?;
        let second = screen.viewport(now)?.ok_or("missing updated viewport")?;
        let target = VecModel::default();
        present(&target, None, &first);
        let previous: Vec<_> = target
            .row_data(0)
            .unwrap()
            .rows
            .iter()
            .map(|row| row.glyphs)
            .collect();
        present(&target, Some(&first), &second);
        let updated = target.row_data(0).unwrap();
        let reused = updated
            .rows
            .iter()
            .zip(previous.into_iter().skip(offset))
            .filter(|(row, old)| row.glyphs == *old)
            .count();
        assert_eq!(reused, 39);
        assert_eq!(visible_text(&updated), visible_text(&frame(&second)));
        for incremental in [false, true] {
            let start = Instant::now();
            for i in 0..FRAMES {
                let (previous, next) = if i % 2 == 0 {
                    (&second, &first)
                } else {
                    (&first, &second)
                };
                present(&target, incremental.then_some(previous), next);
            }
            println!(
                "Slint {workload} 120x40 incremental={incremental} frames={FRAMES} reused_rows={} total_us={}",
                if incremental { reused } else { 0 },
                start.elapsed().as_micros()
            );
            assert_eq!(
                visible_text(&target.row_data(0).unwrap()),
                visible_text(&frame(&second))
            );
        }
    }
    Ok(())
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn scrolling_preserves_slint_models_in_both_directions() {
        let mut screen = Screen::new(40, 4, Limits::default()).unwrap();
        let now = Instant::now();
        screen
            .ingest("aa\r\nbb\r\ncc界\r\ndd".as_bytes(), now)
            .unwrap();
        let before = screen.viewport(now).unwrap().unwrap();
        let target = VecModel::default();
        present(&target, None, &before);
        let rows = target.row_data(0).unwrap().rows;
        let kept = rows.row_data(2).unwrap().glyphs;
        screen.ingest(b"\r\nee", now).unwrap();
        let after = screen.viewport(now).unwrap().unwrap();
        present(&target, Some(&before), &after);
        assert!(kept == rows.row_data(1).unwrap().glyphs);
        assert_eq!(
            visible_text(&target.row_data(0).unwrap()),
            "bb\ncc界\ndd\nee"
        );
        present(&target, Some(&after), &before);
        assert!(kept == rows.row_data(2).unwrap().glyphs);
        assert_eq!(
            visible_text(&target.row_data(0).unwrap()),
            "aa\nbb\ncc界\ndd"
        );
    }

    #[test]
    fn sparse_updates_keep_unchanged_rows_and_rebuild_on_resize() {
        let now = Instant::now();
        let mut screen = Screen::new(80, 24, Limits::default()).unwrap();
        screen.ingest("界\r\nabc".as_bytes(), now).unwrap();
        let first = screen.viewport(now).unwrap().unwrap();
        let target = VecModel::default();
        present(&target, None, &first);
        let initial = target.row_data(0).unwrap();
        let kept = initial.rows.row_data(0).unwrap().glyphs;
        let changed = initial.rows.row_data(1).unwrap().glyphs;
        screen.ingest(b"\r\x1b[31mabc", now).unwrap();
        let second = screen.viewport(now).unwrap().unwrap();
        present(&target, Some(&first), &second);
        let styled = target.row_data(0).unwrap();
        assert!(kept == styled.rows.row_data(0).unwrap().glyphs);
        assert!(changed != styled.rows.row_data(1).unwrap().glyphs);
        assert_eq!(visible_text(&styled), "界\nabc");
        screen.ingest(b"\x1b[?25l\x1b[4;8H", now).unwrap();
        let third = screen.viewport(now).unwrap().unwrap();
        present(&target, Some(&second), &third);
        let moved = target.row_data(0).unwrap();
        assert_eq!((moved.cursor_column, moved.cursor_row), (7, 3));
        assert!(!moved.cursor_visible);
        screen.resize(100, 30, 9, 18).unwrap();
        let resized = screen.viewport(now).unwrap().unwrap();
        present(&target, Some(&third), &resized);
        let last = target.row_data(0).unwrap();
        assert_eq!((last.columns, last.rows.row_count()), (100, 30));
        assert_eq!(visible_text(&last), visible_text(&frame(&resized)));
    }

    #[test]
    fn slint_rows_preserve_wide_cells_and_the_owned_cursor() {
        let frame = fixture_frame().unwrap();
        assert_eq!(visible_text(&frame).trim_end(), " e\u{301}界👩\u{200d}💻");
        let glyphs = frame.rows.row_data(0).unwrap().glyphs;
        let wide = glyphs.iter().find(|glyph| glyph.content == "界").unwrap();
        let emoji = glyphs
            .iter()
            .find(|glyph| glyph.content == "👩\u{200d}💻")
            .unwrap();
        assert_eq!((wide.column, wide.columns), (2, 2));
        assert_eq!((emoji.column, emoji.columns), (4, 2));
        assert!(wide.bold);
        assert_eq!(frame.cursor_column, 7);
        assert_eq!(frame.above_text.row_count(), 1);
    }

    #[cfg(feature = "shell-tests")]
    #[test]
    fn captured_input_search_and_clipboard() {
        i_slint_backend_testing::init_no_event_loop();
        check_native_input();
    }

    #[cfg(feature = "shell-tests")]
    #[test]
    fn pointer_release_stays_local_in_narrow_and_wide_panes() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::{PointerEventButton, WindowEvent};

        i_slint_backend_testing::init_no_event_loop();
        let probe = super::super::shell::TerminalInputProbe::new().unwrap();
        probe.on_committed(|_| panic!("released input reached the shell"));
        probe.show().unwrap();
        let window = probe.window();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        for width in [268, 760] {
            window.set_size(slint::PhysicalSize::new(width, 120));
            window.dispatch_event(WindowEvent::Resized {
                size: slint::LogicalSize::new(width as f32, 120.0),
            });
            // The accessible action skips pointer focus transfer and would
            // miss Release immediately re-capturing the shell.
            let click = |label| {
                let button = ElementHandle::find_by_accessible_label(&probe, label)
                    .next()
                    .unwrap();
                let origin = button.absolute_position();
                let size = button.size();
                assert!(size.width >= 32.0 && size.height >= 32.0);
                assert!(origin.x >= 0.0 && origin.x + size.width <= width as f32);
                let position = slint::LogicalPosition::new(
                    origin.x + size.width / 2.0,
                    origin.y + size.height / 2.0,
                );
                window.dispatch_event(WindowEvent::PointerMoved { position });
                window.dispatch_event(WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                });
                window.dispatch_event(WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                });
            };
            click("Capture input");
            assert!(probe.get_captured());
            click("Release input");
            assert!(!probe.get_captured());
            window.dispatch_event(WindowEvent::KeyPressed { text: "x".into() });
            window.dispatch_event(WindowEvent::KeyReleased { text: "x".into() });
            click("Find in terminal");
            assert!(!probe.get_captured());
            click("Find in terminal");
        }
    }

    #[cfg(feature = "shell-tests")]
    #[test]
    fn touch_keys_keep_capture_and_clear_their_modifier_after_one_key() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::WindowEvent;

        i_slint_backend_testing::init_no_event_loop();
        let probe = super::super::shell::TerminalInputProbe::new().unwrap();
        probe.set_touch_layout(true);
        let keys = Rc::new(RefCell::new(Vec::new()));
        let delivered = keys.clone();
        probe.on_special_key(move |key| delivered.borrow_mut().push(key));
        probe.show().unwrap();
        probe
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let click = |label| {
            ElementHandle::find_by_accessible_label(&probe, label)
                .next()
                .unwrap_or_else(|| panic!("touch key {label} must be available"))
                .invoke_accessible_default_action();
        };
        click("Capture input");
        click("Ctrl");
        click("↑");
        click("↑");
        click("More terminal keys");
        click("Alt");
        click("←");
        click("←");
        assert!(probe.get_captured());
        assert!(
            keys.borrow()
                .iter()
                .map(slint::SharedString::as_str)
                .eq(["ctrl-up", "up", "alt-left", "left"])
        );
    }

    #[cfg(feature = "shell-tests")]
    #[test]
    fn preedit_stays_local_and_ime_commit_is_sent_once() {
        use i_slint_backend_testing::ElementHandle;
        use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType};
        use slint::platform::WindowEvent;

        i_slint_backend_testing::init_no_event_loop();
        let probe = super::super::shell::TerminalInputProbe::new().unwrap();
        let commits = Rc::new(RefCell::new(Vec::new()));
        let received = commits.clone();
        probe.on_committed(move |text| received.borrow_mut().push(text));
        probe.show().unwrap();
        probe
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        ElementHandle::find_by_accessible_label(&probe, "Capture input")
            .next()
            .unwrap()
            .invoke_accessible_default_action();
        let composition = |event_type, preedit: &str, committed: &str| {
            let mut key_event = KeyEvent::default();
            key_event.text = committed.into();
            probe
                .window()
                .dispatch_event(WindowEvent::internal(InternalKeyEvent {
                    event_type,
                    key_event,
                    preedit_text: preedit.into(),
                    ..Default::default()
                }));
        };
        composition(KeyEventType::UpdateComposition, "zhong", "");
        composition(KeyEventType::UpdateComposition, "", "");
        assert!(commits.borrow().is_empty());
        composition(KeyEventType::UpdateComposition, "zhongwen", "");
        composition(KeyEventType::CommitComposition, "", "中文");
        assert!(
            commits
                .borrow()
                .iter()
                .map(slint::SharedString::as_str)
                .eq(["中文"])
        );
    }
}
