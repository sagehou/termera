// SPDX-License-Identifier: GPL-3.0-only

//! Native presentation and input mapping for the remote-desktop providers.
//!
//! The adapter owns no session and no protocol state. It converts a complete
//! [`Frame`] to a Slint image and maps viewport coordinates and key events to
//! provider input. A future view can drive [`FrameSink::take`] from its event
//! loop; the sink keeps only the newest image.

use slint::{
    Image, Rgb8Pixel, SharedPixelBuffer,
    platform::{Key, PointerEventButton},
};

use termera_remote::{Frame, Size};

/// The letterboxed desktop rectangle inside the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    desktop: Size,
}

impl Viewport {
    /// Fits the desktop into the view without changing its aspect ratio.
    pub fn fit(view_width: f32, view_height: f32, desktop: Size) -> Option<Self> {
        if !view_width.is_finite()
            || !view_height.is_finite()
            || view_width <= 0.0
            || view_height <= 0.0
        {
            return None;
        }
        let desktop_width = f32::from(desktop.width());
        let desktop_height = f32::from(desktop.height());
        let scale = (view_width / desktop_width).min(view_height / desktop_height);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let width = desktop_width * scale;
        let height = desktop_height * scale;
        Some(Self {
            left: (view_width - width) / 2.0,
            top: (view_height - height) / 2.0,
            width,
            height,
            desktop,
        })
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn left(&self) -> f32 {
        self.left
    }

    pub fn top(&self) -> f32 {
        self.top
    }

    pub fn desktop(&self) -> Size {
        self.desktop
    }

    /// Maps a view point into desktop pixels, clamping to the image edge.
    /// Points outside the letterboxed rectangle return None.
    pub fn desktop_point(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if x < self.left
            || y < self.top
            || x > self.left + self.width
            || y > self.top + self.height
        {
            return None;
        }
        let scaled_x = ((x - self.left) / self.width) * f32::from(self.desktop.width());
        let scaled_y = ((y - self.top) / self.height) * f32::from(self.desktop.height());
        Some((
            (scaled_x as u16).min(self.desktop.width().saturating_sub(1)),
            (scaled_y as u16).min(self.desktop.height().saturating_sub(1)),
        ))
    }
}

pub fn frame_image(frame: &Frame) -> Image {
    let size = frame.size();
    let pixels = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        frame.rgb(),
        u32::from(size.width()),
        u32::from(size.height()),
    );
    Image::from_rgb8(pixels)
}

/// Maps the proof's key surface to an X11 keysym. Printable ASCII and the
/// navigation/modifier keys the providers consume are supported; other text
/// is sent through [`Input::Text`] where the provider offers Unicode input.
pub fn keysym(text: &str) -> Option<u32> {
    let mut characters = text.chars();
    let key = characters.next()?;
    if characters.next().is_some() {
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
        (Key::Delete, 0xffff),
        (Key::Shift, 0xffe1),
        (Key::Control, 0xffe3),
        (Key::Alt, 0xffe9),
        (Key::F8, 0xffc5),
    ];
    special
        .iter()
        .find_map(|(slint_key, x11)| (char::from(*slint_key) == key).then_some(*x11))
        .or_else(|| (key.is_ascii_graphic() || key == ' ').then_some(u32::from(key)))
}

pub fn button_mask(button: PointerEventButton) -> Option<u8> {
    match button {
        PointerEventButton::Left => Some(termera_remote::buttons::LEFT),
        PointerEventButton::Middle => Some(termera_remote::buttons::MIDDLE),
        PointerEventButton::Right => Some(termera_remote::buttons::RIGHT),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: u16, height: u16) -> Size {
        Size::new(width, height).unwrap()
    }

    #[test]
    fn viewport_letterboxes_and_maps_to_desktop_pixels() {
        let viewport = Viewport::fit(800.0, 800.0, size(640, 480)).unwrap();
        assert_eq!((viewport.left(), viewport.top()), (0.0, 100.0));
        assert_eq!((viewport.width(), viewport.height()), (800.0, 600.0));
        assert_eq!(viewport.desktop_point(400.0, 400.0), Some((320, 240)));
        assert_eq!(viewport.desktop_point(0.0, 0.0), None);
        assert_eq!(viewport.desktop_point(-1.0, 100.0), None);
        assert_eq!(viewport.desktop_point(800.0, 700.0), Some((639, 479)));
        assert!(Viewport::fit(0.0, 800.0, size(640, 480)).is_none());
        assert!(Viewport::fit(f32::NAN, 800.0, size(640, 480)).is_none());
    }

    #[test]
    fn keys_and_buttons_map_to_the_provider_contract() {
        assert_eq!(keysym("a"), Some(0x61));
        assert_eq!(keysym(&char::from(Key::F8).to_string()), Some(0xffc5));
        assert_eq!(keysym("測試"), None);
        assert_eq!(keysym(""), None);
        assert_eq!(button_mask(PointerEventButton::Left), Some(1));
        assert_eq!(button_mask(PointerEventButton::Middle), Some(2));
        assert_eq!(button_mask(PointerEventButton::Right), Some(4));
    }

    #[test]
    fn a_frame_becomes_a_slint_image_with_the_same_geometry() {
        let frame = Frame::from_rgb(
            size(2, 2),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
        )
        .unwrap();
        let image = frame_image(&frame);
        assert_eq!(image.size().width, 2);
        assert_eq!(image.size().height, 2);
    }
}
