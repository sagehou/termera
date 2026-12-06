// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;

use super::{Error, Terminal, ffi, status};

const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PLACEMENTS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlineImage {
    pub cell: [i32; 2],
    pub offset: [u32; 2],
    pub draw_size: [u32; 2],
    pub texture_size: [u32; 2],
    pub layer: ImageLayer,
    pub z: i32,
    pub pixels: Vec<[u8; 4]>,
}

struct Images {
    remaining: usize,
    placements: Vec<InlineImage>,
}

impl Terminal {
    /// Copy image placements from the render state used for the current frame.
    pub(crate) fn frame_images(&mut self) -> Result<Vec<InlineImage>, Error> {
        let mut images = Images {
            remaining: MAX_IMAGE_BYTES,
            placements: Vec::new(),
        };
        // SAFETY: The visitor runs synchronously and only copies the borrowed pixels.
        status(unsafe {
            ffi::termera_vt_visit_images(self.handle.as_ptr(), visit, (&raw mut images).cast())
        })?;
        images
            .placements
            .sort_by_key(|image| (image.layer, image.z));
        Ok(images.placements)
    }
}

unsafe extern "C" fn visit(
    context: *mut c_void,
    placement: *const ffi::ImagePlacement,
    pixels: *const u8,
    length: usize,
) -> bool {
    if length == 0 || length > MAX_IMAGE_BYTES || pixels.is_null() {
        return true;
    }
    // SAFETY: C passes a live placement and pixel slice while the owning terminal
    // is exclusively borrowed. The context points to this call's writable Images.
    let (images, placement, pixels) = unsafe {
        (
            &mut *context.cast::<Images>(),
            &*placement,
            std::slice::from_raw_parts(pixels, length),
        )
    };
    if let Some(image) = copy_placement(placement, pixels, images.remaining) {
        images.remaining -= image.pixels.len() * 4;
        images.placements.push(image);
    }
    images.remaining >= 4 && images.placements.len() < MAX_PLACEMENTS
}

fn copy_placement(
    info: &ffi::ImagePlacement,
    source: &[u8],
    remaining: usize,
) -> Option<InlineImage> {
    let layer = match info.layer {
        0 => ImageLayer::BelowBackground,
        1 => ImageLayer::BelowText,
        2 => ImageLayer::AboveText,
        _ => return None,
    };
    if !matches!(info.channels, 3 | 4)
        || info.source_width == 0
        || info.source_height == 0
        || info.draw_width == 0
        || info.draw_height == 0
        || info.source_x.checked_add(info.source_width)? > info.width
        || info.source_y.checked_add(info.source_height)? > info.height
    {
        return None;
    }
    let channels = info.channels as usize;
    let stride = (info.width as usize).checked_mul(channels)?;
    if stride.checked_mul(info.height as usize)? != source.len() {
        return None;
    }
    let count = (info.source_width as usize).checked_mul(info.source_height as usize)?;
    if count.checked_mul(4)? > remaining {
        return None;
    }
    let mut pixels = Vec::with_capacity(count);
    let skip = info.source_x as usize * channels;
    let line_width = info.source_width as usize * channels;
    for row in (info.source_y..info.source_y + info.source_height).map(|y| y as usize) {
        let start = row * stride + skip;
        for pixel in source
            .get(start..start + line_width)?
            .chunks_exact(channels)
        {
            let [r, g, b, tail @ ..] = pixel else {
                return None;
            };
            pixels.push([*r, *g, *b, tail.first().copied().unwrap_or(u8::MAX)]);
        }
    }
    Some(InlineImage {
        cell: [info.column, info.row],
        offset: [info.offset_x, info.offset_y],
        draw_size: [info.draw_width, info.draw_height],
        texture_size: [info.source_width, info.source_height],
        layer,
        z: info.z,
        pixels,
    })
}
