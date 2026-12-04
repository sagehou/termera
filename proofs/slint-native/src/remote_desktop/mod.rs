// SPDX-License-Identifier: GPL-3.0-only

mod smoke;

use std::{
    cell::Cell,
    error::Error,
    rc::Rc,
    sync::{Arc, Mutex},
};

use slint::{
    ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer,
    platform::{Key, PointerEventButton},
};
use termera_remote_desktop_proof::{
    Commands, Failure, Frame, Input, Session, Size, Source, Update,
};

use crate::RemoteDesktopWindow;

#[derive(Default)]
struct Pending {
    scheduled: bool,
    connection: Option<bool>,
    reset: bool,
    error: Option<Failure>,
    frame: Option<Frame>,
    clipboard: Option<String>,
}

#[derive(Default)]
struct Metrics {
    offered: u64,
    replaced: u64,
    installed: u64,
    connections: u64,
    install_ms: f64,
}

impl Pending {
    fn offer(&mut self, update: Update, metrics: &mut Metrics) -> bool {
        match update {
            Update::Connecting => {
                self.connection = Some(false);
                self.reset = true;
                self.frame = None;
                self.clipboard = None;
                self.error = None;
            }
            Update::Connected => self.connection = Some(true),
            Update::Frame(frame) => {
                metrics.offered += 1;
                if self.frame.replace(frame).is_some() {
                    metrics.replaced += 1;
                }
            }
            Update::Clipboard(text) => self.clipboard = Some(text),
            Update::Failure(error) => self.error = Some(error),
        }
        !std::mem::replace(&mut self.scheduled, true)
    }

    fn present(self, app: &RemoteDesktopWindow, metrics: &Mutex<Metrics>) {
        if self.reset {
            app.set_desktop(Image::default());
            app.set_desktop_width(1);
            app.set_desktop_height(1);
            app.set_remote_clipboard("".into());
        }
        if let Some(connected) = self.connection {
            app.set_connected(connected);
            app.set_status(if connected { "Connected" } else { "Connecting" }.into());
            if connected {
                metrics.lock().unwrap().connections += 1;
            }
        }
        if let Some(error) = self.error {
            show_failure(app, error);
        }
        if let Some(clipboard) = self.clipboard {
            app.set_remote_clipboard(clipboard.into());
        }
        if let Some(frame) = self.frame {
            let width = frame.size.width();
            let height = frame.size.height();
            let pixels = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                frame.rgb(),
                width.into(),
                height.into(),
            );
            app.set_desktop_width(width.into());
            app.set_desktop_height(height.into());
            app.set_desktop(Image::from_rgb8(pixels));
            let mut metrics = metrics.lock().unwrap();
            metrics.installed += 1;
            metrics.install_ms += frame.ready.elapsed().as_secs_f64() * 1000.0;
        }
    }
}

fn show_failure(app: &RemoteDesktopWindow, error: Failure) {
    if !matches!(error, Failure::Resize | Failure::Clipboard) {
        app.set_connected(false);
    }
    app.set_status(error.to_string().into());
}

fn submit(app: &slint::Weak<RemoteDesktopWindow>, commands: &Commands, input: Input) {
    if let Err(error) = commands.send(input)
        && let Some(app) = app.upgrade()
    {
        show_failure(&app, error);
    }
}

fn keysym(text: &str) -> Option<u32> {
    let mut chars = text.chars();
    let key = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let special = [
        (Key::Backspace, 0xff08),
        (Key::Tab, 0xff09),
        (Key::Return, 0xff0d),
        (Key::Escape, 0xff1b),
        (Key::Home, 0xff50),
        (Key::LeftArrow, 0xff51),
        (Key::UpArrow, 0xff52),
        (Key::RightArrow, 0xff53),
        (Key::DownArrow, 0xff54),
        (Key::End, 0xff57),
        (Key::F8, 0xffc5),
        (Key::Shift, 0xffe1),
        (Key::Control, 0xffe3),
        (Key::Alt, 0xffe9),
        (Key::Delete, 0xffff),
    ];
    special
        .iter()
        .find_map(|(slint_key, x11)| (char::from(*slint_key) == key).then_some(*x11))
        .or_else(|| (key.is_ascii_graphic() || key == ' ').then_some(u32::from(key)))
}

fn position(x: f32, y: f32, width: i32, height: i32) -> Option<(u16, u16)> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let width = u16::try_from(width).ok()?;
    let height = u16::try_from(height).ok()?;
    Some((
        ((x.clamp(0.0, 1.0) * f32::from(width)) as u16).min(width.checked_sub(1)?),
        ((y.clamp(0.0, 1.0) * f32::from(height)) as u16).min(height.checked_sub(1)?),
    ))
}

fn bind_input(app: &RemoteDesktopWindow, commands: &Commands) {
    let send = {
        let weak = app.as_weak();
        let commands = commands.clone();
        move |input| submit(&weak, &commands, input)
    };
    let send_key = send.clone();
    app.on_send_key(move |text, down| {
        if let Some(symbol) = keysym(text.as_str()) {
            send_key(Input::Key { symbol, down });
        }
    });

    let buttons = Rc::new(Cell::new(0u8));
    let move_pointer = {
        let app = app.as_weak();
        let buttons = buttons.clone();
        let send = send.clone();
        move |x, y| {
            if let Some(app) = app.upgrade()
                && let Some((x, y)) =
                    position(x, y, app.get_desktop_width(), app.get_desktop_height())
            {
                send(Input::Pointer {
                    x,
                    y,
                    buttons: buttons.get(),
                });
            }
        }
    };
    app.on_move_pointer(move_pointer.clone());
    let held = buttons.clone();
    app.on_send_pointer(move |x, y, button, down| {
        let mask = match button {
            PointerEventButton::Left => 1,
            PointerEventButton::Middle => 2,
            PointerEventButton::Right => 4,
            _ => return,
        };
        held.set(if down {
            held.get() | mask
        } else {
            held.get() & !mask
        });
        move_pointer(x, y);
    });
    let release = send.clone();
    app.on_release_input(move || {
        buttons.set(0);
        release(Input::Release);
    });
    let clipboard = send.clone();
    app.on_send_clipboard(move |text| clipboard(Input::Clipboard(text.to_string())));
    let resize = send.clone();
    let weak = app.as_weak();
    app.on_resize_desktop(move || {
        if let Some(app) = weak.upgrade() {
            let (width, height) = if app.get_desktop_width() == 640 {
                (800, 600)
            } else {
                (640, 480)
            };
            if let Ok(size) = Size::new(width, height) {
                resize(Input::Resize(size));
            }
        }
    });
    app.on_reconnect(move || send(Input::Reconnect));
}

pub fn run(flag: &str, mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let source = if matches!(flag, "--vnc" | "--vnc-smoke") {
        let port: u16 = args
            .next()
            .ok_or("VNC proof requires a loopback port")?
            .parse()?;
        if port == 0 {
            return Err("VNC port must be nonzero".into());
        }
        Source::LoopbackVnc(port)
    } else {
        Source::Synthetic
    };
    if args.next().is_some() {
        return Err("Unexpected remote desktop proof argument".into());
    }
    let metrics = Arc::new(Mutex::new(Metrics::default()));
    let app = RemoteDesktopWindow::new()?;
    app.show()?;
    let mut session = {
        let pending = Arc::new(Mutex::new(Pending::default()));
        let metrics = Arc::clone(&metrics);
        let weak = app.as_weak();
        Session::start(source, move |update| {
            let schedule = pending
                .lock()
                .unwrap()
                .offer(update, &mut metrics.lock().unwrap());
            if schedule {
                let pending = Arc::clone(&pending);
                let metrics = Arc::clone(&metrics);
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let update = std::mem::take(&mut *pending.lock().unwrap());
                    update.present(&app, &metrics);
                });
            }
        })?
    };
    bind_input(&app, &session.commands());
    let result = if flag.ends_with("-smoke") {
        smoke::run(&app, source, &metrics)
    } else {
        slint::run_event_loop().map_err(Into::into)
    };
    session
        .shutdown()
        .map_err(|_| "Remote desktop worker panicked")?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_stay_within_remote_frame() {
        assert_eq!(position(0.25, 0.5, 640, 480), Some((160, 240)));
        assert_eq!(position(1.2, -0.1, 800, 600), Some((799, 0)));
        assert_eq!(position(f32::NAN, 0.5, 640, 480), None);
        assert_eq!(position(0.0, 0.0, 640, 0), None);
    }

    #[test]
    fn input_maps_printable_and_special_keys() {
        assert_eq!(keysym("a"), Some(0x61));
        assert_eq!(keysym(&char::from(Key::F8).to_string()), Some(0xffc5));
        assert_eq!(keysym("測試"), None);
        assert_eq!(keysym(""), None);
    }

    #[test]
    fn one_pending_frame_replaces_older_frames_without_extra_wakes() {
        let (frames, rx) = std::sync::mpsc::sync_channel(2);
        let mut session = Session::start(Source::Synthetic, move |update| {
            if let Update::Frame(frame) = update {
                let _ = frames.try_send(frame);
            }
        })
        .unwrap();
        let first = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let second = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let newest = second.ready;
        session.shutdown().unwrap();

        let mut pending = Pending::default();
        let mut metrics = Metrics::default();
        assert!(pending.offer(Update::Frame(first), &mut metrics));
        assert!(!pending.offer(Update::Frame(second), &mut metrics));
        assert_eq!(pending.frame.unwrap().ready, newest);
        assert_eq!((metrics.offered, metrics.replaced), (2, 1));
    }
}
