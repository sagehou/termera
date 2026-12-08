// SPDX-License-Identifier: GPL-3.0-only

//! Bounded framebuffer exchange between a remote-desktop provider and its view.
//!
//! A provider owns its protocol surface and publishes complete RGB images. The
//! sink keeps at most one undelivered image: a newer image replaces it and is
//! counted, so a slow view can never grow an unbounded frame backlog.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use tokio::sync::Notify;

use crate::Failure;

/// The largest supported desktop. Multi-monitor layouts are bounded by their
/// bounding box, not by the number of monitors.
pub const MAX_FRAME_PIXELS: usize = 3840 * 2160;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    width: u16,
    height: u16,
}

impl Size {
    pub fn new(width: u16, height: u16) -> Result<Self, Failure> {
        let size = Self { width, height };
        if width == 0 || height == 0 || size.pixels() > MAX_FRAME_PIXELS {
            return Err(Failure::Geometry);
        }
        Ok(size)
    }

    pub fn from_u32(width: u32, height: u32) -> Result<Self, Failure> {
        Self::new(
            u16::try_from(width).map_err(|_| Failure::Geometry)?,
            u16::try_from(height).map_err(|_| Failure::Geometry)?,
        )
    }

    pub const fn width(self) -> u16 {
        self.width
    }

    pub const fn height(self) -> u16 {
        self.height
    }

    pub const fn pixels(self) -> usize {
        self.width as usize * self.height as usize
    }

    pub const fn rgb_bytes(self) -> usize {
        self.pixels() * 3
    }
}

/// One complete image in top-down RGB order.
#[derive(Clone, Debug)]
pub struct Frame {
    size: Size,
    sequence: u64,
    ready: Instant,
    rgb: Vec<u8>,
}

impl Frame {
    /// Builds a complete image from validated RGB bytes. Providers use the
    /// damage surface internally; this constructor is also useful to views and
    /// tests that need a frame without a protocol.
    pub fn from_rgb(size: Size, rgb: Vec<u8>) -> Result<Self, Failure> {
        if rgb.len() != size.rgb_bytes() {
            return Err(Failure::Geometry);
        }
        Ok(Self::new(size, 0, Instant::now(), rgb))
    }

    pub(crate) fn new(size: Size, sequence: u64, ready: Instant, rgb: Vec<u8>) -> Self {
        Self {
            size,
            sequence,
            ready,
            rgb,
        }
    }

    pub const fn size(&self) -> Size {
        self.size
    }

    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// When the provider finished decoding this image.
    pub const fn ready(&self) -> Instant {
        self.ready
    }

    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }
}

/// Protocol-independent damage surface. Every mutation is all-or-nothing.
pub(crate) struct Surface {
    size: Size,
    rgb: Vec<u8>,
}

impl Surface {
    pub(crate) fn new(size: Size) -> Self {
        Self {
            size,
            rgb: vec![0; size.rgb_bytes()],
        }
    }

    pub(crate) const fn size(&self) -> Size {
        self.size
    }

    /// Returns true when the size changed and the surface was cleared.
    pub(crate) fn resize(&mut self, size: Size) -> bool {
        if self.size == size {
            return false;
        }
        *self = Self::new(size);
        true
    }

    /// Applies an RGBX/RGBA rectangle (`rgbx.len() == width * height * 4`).
    pub(crate) fn apply_rgbx(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        rgbx: &[u8],
    ) -> Result<(), Failure> {
        let rectangle = self.rectangle(x, y, width, height)?;
        let expected = rectangle.pixels.checked_mul(4).ok_or(Failure::Geometry)?;
        if rgbx.len() != expected {
            return Err(Failure::Geometry);
        }
        let pitch = usize::from(self.size.width) * 3;
        for (row, source) in rgbx.chunks_exact(usize::from(width) * 4).enumerate() {
            let first = (usize::from(y) + row) * pitch + usize::from(x) * 3;
            let destination = &mut self.rgb[first..first + usize::from(width) * 3];
            for (pixel, target) in source
                .as_chunks::<4>()
                .0
                .iter()
                .zip(destination.as_chunks_mut::<3>().0)
            {
                *target = [pixel[0], pixel[1], pixel[2]];
            }
        }
        Ok(())
    }

    /// Applies a 0x00RRGGBB rectangle decoded by the RDP framebuffer.
    pub(crate) fn apply_rrggbb(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        pixels: &[u32],
        stride: usize,
    ) -> Result<(), Failure> {
        let rectangle = self.rectangle(x, y, width, height)?;
        if stride < rectangle.width || pixels.len() < stride * rectangle.height {
            return Err(Failure::Geometry);
        }
        let pitch = usize::from(self.size.width) * 3;
        for row in 0..rectangle.height {
            let source = &pixels[row * stride..row * stride + rectangle.width];
            let first = (usize::from(y) + row) * pitch + usize::from(x) * 3;
            let destination = &mut self.rgb[first..first + rectangle.width * 3];
            for (pixel, target) in source.iter().zip(destination.as_chunks_mut::<3>().0) {
                *target = [
                    ((pixel >> 16) & 0xff) as u8,
                    ((pixel >> 8) & 0xff) as u8,
                    (*pixel & 0xff) as u8,
                ];
            }
        }
        Ok(())
    }

    /// Copies an existing region. Overlapping source and destination are safe.
    pub(crate) fn copy(
        &mut self,
        x: u16,
        y: u16,
        source_x: u16,
        source_y: u16,
        width: u16,
        height: u16,
    ) -> Result<(), Failure> {
        self.rectangle(x, y, width, height)?;
        self.rectangle(source_x, source_y, width, height)?;
        let pitch = usize::from(self.size.width) * 3;
        let row_bytes = usize::from(width) * 3;
        let mut temporary = vec![
            0;
            row_bytes
                .checked_mul(usize::from(height))
                .ok_or(Failure::Geometry)?
        ];
        for row in 0..usize::from(height) {
            let first = (usize::from(source_y) + row) * pitch + usize::from(source_x) * 3;
            temporary[row * row_bytes..(row + 1) * row_bytes]
                .copy_from_slice(&self.rgb[first..first + row_bytes]);
        }
        for row in 0..usize::from(height) {
            let first = (usize::from(y) + row) * pitch + usize::from(x) * 3;
            self.rgb[first..first + row_bytes]
                .copy_from_slice(&temporary[row * row_bytes..(row + 1) * row_bytes]);
        }
        Ok(())
    }

    pub(crate) fn frame(&self, ready: Instant) -> Frame {
        Frame::new(self.size, 0, ready, self.rgb.clone())
    }

    fn rectangle(&self, x: u16, y: u16, width: u16, height: u16) -> Result<Rectangle, Failure> {
        let right = u32::from(x) + u32::from(width);
        let bottom = u32::from(y) + u32::from(height);
        if width == 0
            || height == 0
            || right > u32::from(self.size.width)
            || bottom > u32::from(self.size.height)
        {
            return Err(Failure::Geometry);
        }
        Ok(Rectangle {
            width: usize::from(width),
            height: usize::from(height),
            pixels: usize::from(width) * usize::from(height),
        })
    }
}

struct Rectangle {
    width: usize,
    height: usize,
    pixels: usize,
}

#[derive(Default)]
struct SinkState {
    pending: Option<Frame>,
    closed: bool,
    offered: u64,
    coalesced: u64,
}

/// The producer side of a one-frame queue. Cloning shares the same queue.
#[derive(Clone)]
pub struct FrameSink {
    state: Arc<Mutex<SinkState>>,
    notify: Arc<Notify>,
}

impl FrameSink {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SinkState::default())),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Publishes a complete image. Returns false after the consumer closed.
    pub fn offer(&self, mut frame: Frame) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closed {
            return false;
        }
        state.offered = state.offered.saturating_add(1);
        frame.sequence = state.offered;
        if state.pending.replace(frame).is_some() {
            state.coalesced = state.coalesced.saturating_add(1);
        }
        drop(state);
        self.notify.notify_one();
        true
    }

    /// Takes the latest image without waiting.
    pub fn take(&self) -> Option<Frame> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .take()
    }

    /// Waits for the next image. Returns None once the sink is closed and drained.
    pub async fn next(&self) -> Option<Frame> {
        loop {
            let notified = self.notify.notified();
            if let Some(frame) = self.take() {
                return Some(frame);
            }
            if self.state.lock().unwrap_or_else(|e| e.into_inner()).closed {
                return None;
            }
            notified.await;
        }
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        state.pending = None;
        drop(state);
        self.notify.notify_waiters();
    }

    pub fn offered(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .offered
    }

    pub fn coalesced(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .coalesced
    }

    pub fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed
    }
}

impl Default for FrameSink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(size: Size, colour: u8) -> Frame {
        Frame::new(size, 0, Instant::now(), vec![colour; size.rgb_bytes()])
    }

    #[test]
    fn size_bounds_and_rgb_conversion_are_checked() {
        assert_eq!(Size::new(0, 5), Err(Failure::Geometry));
        assert_eq!(Size::new(3841, 2160), Err(Failure::Geometry));
        assert_eq!(Size::from_u32(70000, 1), Err(Failure::Geometry));
        let size = Size::new(3, 2).unwrap();
        assert_eq!((size.pixels(), size.rgb_bytes()), (6, 18));
    }

    #[test]
    fn rgbx_updates_are_atomic_and_preserve_neighbours() {
        let mut surface = Surface::new(Size::new(3, 3).unwrap());
        surface
            .apply_rgbx(2, 1, 1, 2, &[1, 2, 3, 255, 4, 5, 6, 255])
            .unwrap();
        assert_eq!(&surface.rgb[15..18], &[1, 2, 3]);
        assert_eq!(&surface.rgb[24..27], &[4, 5, 6]);
        assert_eq!(
            surface.apply_rgbx(2, 1, 1, 2, &[1; 7]),
            Err(Failure::Geometry)
        );
        assert_eq!(&surface.rgb[15..18], &[1, 2, 3]);
        assert_eq!(
            surface.apply_rgbx(3, 1, 1, 1, &[0; 4]),
            Err(Failure::Geometry)
        );
    }

    #[test]
    fn rdp_updates_and_overlapping_copies_are_bounded() {
        let mut surface = Surface::new(Size::new(3, 2).unwrap());
        surface
            .apply_rrggbb(0, 0, 3, 1, &[0x00112233, 0x00445566, 0x00778899], 3)
            .unwrap();
        assert_eq!(
            &surface.rgb[..9],
            &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99]
        );
        surface.copy(1, 0, 0, 0, 2, 1).unwrap();
        assert_eq!(
            &surface.rgb[..9],
            &[0x11, 0x22, 0x33, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66]
        );
        assert_eq!(
            surface.apply_rrggbb(2, 1, 2, 1, &[0; 4], 2),
            Err(Failure::Geometry)
        );
        assert_eq!(surface.copy(2, 0, 2, 0, 2, 1), Err(Failure::Geometry));
    }

    #[test]
    fn the_sink_keeps_only_the_latest_frame() {
        let sink = FrameSink::new();
        let size = Size::new(2, 2).unwrap();
        assert!(sink.offer(frame(size, 1)));
        assert!(sink.offer(frame(size, 2)));
        assert_eq!(sink.offered(), 2);
        assert_eq!(sink.coalesced(), 1);
        assert_eq!(sink.take().unwrap().sequence(), 2);
        assert!(sink.take().is_none());
        sink.close();
        assert!(!sink.offer(frame(size, 3)));
        assert!(sink.is_closed());
    }

    #[tokio::test]
    async fn waiting_consumers_wake_for_a_new_frame_and_on_close() {
        let sink = FrameSink::new();
        let producer = sink.clone();
        let size = Size::new(2, 2).unwrap();
        let task = tokio::spawn(async move { sink.next().await.map(|frame| frame.sequence()) });
        producer.offer(frame(size, 1));
        assert_eq!(task.await.unwrap(), Some(1));
        let sink = producer.clone();
        let task = tokio::spawn(async move { sink.next().await });
        producer.close();
        assert!(task.await.unwrap().is_none());
    }
}
