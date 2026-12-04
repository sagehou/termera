// SPDX-License-Identifier: GPL-3.0-only

use std::time::Instant;

use crate::Failure;

const MAX_PIXELS: usize = 1920 * 1080;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    width: u16,
    height: u16,
}

impl Size {
    pub fn new(width: u16, height: u16) -> Result<Self, Failure> {
        if width == 0 || height == 0 || usize::from(width) * usize::from(height) > MAX_PIXELS {
            return Err(Failure::Geometry);
        }
        Ok(Self { width, height })
    }

    pub fn width(self) -> u16 {
        self.width
    }

    pub fn height(self) -> u16 {
        self.height
    }
}

#[derive(Debug)]
pub struct Frame {
    pub size: Size,
    pub ready: Instant,
    pub(crate) rgb: Vec<u8>,
}

impl Frame {
    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }
}

pub(crate) struct Surface {
    size: Size,
    rgb: Vec<u8>,
}

impl Surface {
    pub(crate) fn new(size: Size) -> Self {
        let bytes = usize::from(size.width) * usize::from(size.height) * 3;
        Self {
            size,
            rgb: vec![0; bytes],
        }
    }

    pub(crate) fn resize(&mut self, size: Size) -> bool {
        if self.size == size {
            return false;
        }
        *self = Self::new(size);
        true
    }

    pub(crate) fn apply(&mut self, rect: vnc::Rect, rgbx: &[u8]) -> Result<(), Failure> {
        let (x, y, width, height) = (
            usize::from(rect.x),
            usize::from(rect.y),
            usize::from(rect.width),
            usize::from(rect.height),
        );
        let pitch = usize::from(self.size.width) * 3;
        if width == 0
            || height == 0
            || x + width > usize::from(self.size.width)
            || y + height > usize::from(self.size.height)
            || rgbx.len() != width * height * 4
        {
            return Err(Failure::Geometry);
        }
        for (dy, row) in rgbx.chunks_exact(width * 4).enumerate() {
            let first = (y + dy) * pitch + x * 3;
            let destination = &mut self.rgb[first..first + width * 3];
            let (pixels, _) = row.as_chunks::<4>();
            let (destinations, _) = destination.as_chunks_mut::<3>();
            for (pixel, destination) in pixels.iter().zip(destinations) {
                *destination = [pixel[0], pixel[1], pixel[2]];
            }
        }
        Ok(())
    }

    pub(crate) fn frame(&self, ready: Instant) -> Frame {
        Frame {
            size: self.size,
            ready,
            rgb: self.rgb.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_updates_opaque_rgb_and_preserves_neighbors() {
        let size = Size::new(3, 3).unwrap();
        let mut surface = Surface::new(size);
        let rect = vnc::Rect {
            x: 2,
            y: 1,
            width: 1,
            height: 2,
        };
        surface.apply(rect, &[1, 2, 3, 0, 4, 5, 6, 255]).unwrap();
        let frame = surface.frame(Instant::now());
        assert_eq!(
            frame.rgb(),
            &[
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 4, 5, 6
            ]
        );
        assert!(!surface.resize(size));
        assert_eq!(surface.rgb, frame.rgb());
        assert!(surface.resize(Size::new(2, 2).unwrap()));
        assert_eq!(surface.rgb, [0; 12]);
        assert_eq!(frame.rgb()[24..], [4, 5, 6]);
    }

    #[test]
    fn invalid_geometry_and_incomplete_updates_leave_surface_unchanged() {
        assert_eq!(Size::new(0, 5), Err(Failure::Geometry));
        assert_eq!(Size::new(8192, 8192), Err(Failure::Geometry));
        let mut surface = Surface::new(Size::new(2, 2).unwrap());
        let rect = vnc::Rect {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        assert_eq!(surface.apply(rect, &[1; 7]), Err(Failure::Geometry));
        assert_eq!(
            surface.apply(vnc::Rect { x: 2, ..rect }, &[1; 8]),
            Err(Failure::Geometry)
        );
        assert_eq!(surface.rgb, [0; 12]);
    }
}
