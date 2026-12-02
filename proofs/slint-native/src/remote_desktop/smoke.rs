// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::RefCell,
    error::Error,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Timer, TimerMode,
    platform::{Key, PointerEventButton, WindowEvent},
};
use termera_remote_desktop_proof::Source;

use super::{Metrics, RemoteDesktopWindow};

enum Step {
    Initial,
    Pointer(Instant),
    Key(Instant),
    Released,
    Resized,
    Clipboard,
    Reconnected,
}

struct Smoke {
    step: Step,
    start: Instant,
    pointer_ms: f64,
    key_ms: f64,
}

const INITIAL: [u8; 3] = [31, 162, 144];
const CLICKED: [u8; 3] = [38, 108, 209];
const KEY_PRESSED: [u8; 3] = [211, 116, 38];
const RELEASED: [u8; 3] = [135, 58, 186];
const LOCAL_CLIPBOARD: &str = "termera-local-clipboard";
const REMOTE_CLIPBOARD: &str = "termera-remote-clipboard";

impl Smoke {
    fn advance(
        &mut self,
        app: &RemoteDesktopWindow,
        synthetic: bool,
        metrics: &Mutex<Metrics>,
    ) -> Result<bool, Box<dyn Error>> {
        if self.start.elapsed() > Duration::from_secs(20) {
            let step = match self.step {
                Step::Initial => "initial frame",
                Step::Pointer(_) => "pointer",
                Step::Key(_) => "key",
                Step::Released => "focus release",
                Step::Resized => "remote resize",
                Step::Clipboard => "clipboard",
                Step::Reconnected => "reconnect",
            };
            return Err(format!("timed out at {step} ({})", app.get_status()).into());
        }
        let window = app.window();
        match self.step {
            Step::Initial if app.get_desktop_width() == 640 && pixel(app) == Some(INITIAL) => {
                snapshot(app, INITIAL)?;
                window.dispatch_event_with_result(WindowEvent::Resized {
                    size: LogicalSize::new(720.0, 540.0),
                })?;
                let location = LogicalPosition::new(
                    app.get_view_x() + app.get_view_width() * 0.25,
                    app.get_view_y() + app.get_view_height() * 0.5,
                );
                let start = Instant::now();
                window.dispatch_event_with_result(WindowEvent::PointerPressed {
                    position: location,
                    button: PointerEventButton::Left,
                })?;
                window.dispatch_event_with_result(WindowEvent::PointerReleased {
                    position: location,
                    button: PointerEventButton::Left,
                })?;
                self.step = Step::Pointer(start);
            }
            Step::Pointer(start) if pixel(app) == Some(CLICKED) => {
                snapshot(app, CLICKED)?;
                self.pointer_ms = start.elapsed().as_secs_f64() * 1000.0;
                app.invoke_focus_desktop();
                let start = Instant::now();
                window.dispatch_event_with_result(WindowEvent::KeyPressed {
                    text: Key::F8.into(),
                })?;
                self.step = Step::Key(start);
            }
            Step::Key(start) if pixel(app) == Some(KEY_PRESSED) => {
                snapshot(app, KEY_PRESSED)?;
                self.key_ms = start.elapsed().as_secs_f64() * 1000.0;
                app.invoke_leave_desktop();
                self.step = Step::Released;
            }
            Step::Released if pixel(app) == Some(RELEASED) => {
                app.invoke_resize_desktop();
                self.step = Step::Resized;
            }
            Step::Resized if app.get_desktop_width() == 800 && app.get_desktop_height() == 600 => {
                if synthetic {
                    app.invoke_send_clipboard(LOCAL_CLIPBOARD.into());
                } else {
                    app.invoke_write_clipboard(LOCAL_CLIPBOARD.into());
                    let text = app.invoke_read_clipboard();
                    if text != LOCAL_CLIPBOARD {
                        return Err("local clipboard could not stage the test text".into());
                    }
                    app.invoke_send_clipboard(text);
                }
                self.step = Step::Clipboard;
            }
            Step::Clipboard => {
                let expected = if synthetic {
                    LOCAL_CLIPBOARD
                } else {
                    REMOTE_CLIPBOARD
                };
                if app.get_remote_clipboard() == expected {
                    if !synthetic {
                        if app.invoke_read_clipboard() != LOCAL_CLIPBOARD {
                            return Err(
                                "remote text changed the clipboard without an explicit copy".into(),
                            );
                        }
                        app.invoke_write_clipboard(app.get_remote_clipboard());
                        if app.invoke_read_clipboard() != REMOTE_CLIPBOARD {
                            return Err("remote clipboard text did not copy locally".into());
                        }
                    }
                    app.invoke_reconnect();
                    self.step = Step::Reconnected;
                }
            }
            Step::Reconnected => {
                let stats = metrics.lock().unwrap();
                let width = if synthetic { 640 } else { 800 };
                if stats.connections >= 2
                    && app.get_desktop_width() == width
                    && stats.installed >= if synthetic { 90 } else { 4 }
                {
                    eprintln!(
                        "offered={} installed={} coalesced={} mean_install_ms={:.3} pointer_readback_ms={:.2} key_readback_ms={:.2} elapsed_ms={:.2}",
                        stats.offered,
                        stats.installed,
                        stats.replaced,
                        stats.install_ms / stats.installed as f64,
                        self.pointer_ms,
                        self.key_ms,
                        self.start.elapsed().as_secs_f64() * 1000.0
                    );
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

fn pixel(app: &RemoteDesktopWindow) -> Option<[u8; 3]> {
    let frame = app.get_desktop().to_rgb8()?;
    let index = (frame.width() * (frame.height() / 4) + frame.width() / 4) as usize;
    let pixel = frame.as_slice().get(index)?;
    Some([pixel.r, pixel.g, pixel.b])
}

fn snapshot(app: &RemoteDesktopWindow, rgb: [u8; 3]) -> Result<(), Box<dyn Error>> {
    let pixels = app.window().take_snapshot()?;
    if pixels.as_slice().iter().any(|p| [p.r, p.g, p.b] == rgb) {
        Ok(())
    } else {
        Err("Slint window snapshot is missing the expected frame color".into())
    }
}

pub(super) fn run(
    app: &RemoteDesktopWindow,
    source: Source,
    metrics: &Arc<Mutex<Metrics>>,
) -> Result<(), Box<dyn Error>> {
    let result = Rc::new(RefCell::new(None));
    let timer = Timer::default();
    let output = result.clone();
    let weak = app.as_weak();
    let metrics = Arc::clone(metrics);
    let state = RefCell::new(Smoke {
        step: Step::Initial,
        start: Instant::now(),
        pointer_ms: 0.0,
        key_ms: 0.0,
    });
    timer.start(TimerMode::Repeated, Duration::from_millis(35), move || {
        if output.borrow().is_some() {
            return;
        }
        let Some(app) = weak.upgrade() else {
            return;
        };
        let synthetic = matches!(source, Source::Synthetic);
        match state.borrow_mut().advance(&app, synthetic, &metrics) {
            Ok(false) => {}
            outcome => {
                let closed = app
                    .hide()
                    .map_err(Into::into)
                    .and_then(|()| slint::quit_event_loop().map_err(Into::into));
                *output.borrow_mut() = Some(outcome.and(closed));
            }
        }
    });
    slint::run_event_loop()?;
    result
        .borrow_mut()
        .take()
        .ok_or("remote proof window closed before smoke finished")?
}
