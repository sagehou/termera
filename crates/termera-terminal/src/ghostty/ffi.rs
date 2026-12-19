// SPDX-License-Identifier: GPL-3.0-only

use super::{Cell, State};
use std::ffi::c_void;

#[repr(C)]
pub(super) struct Reply {
    pub bytes: *mut u8,
    pub capacity: usize,
    pub length: usize,
    pub overflow: bool,
}

#[repr(C)]
pub(super) struct ImagePlacement {
    pub column: i32,
    pub row: i32,
    pub z: i32,
    pub layer: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub draw_width: u32,
    pub draw_height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
}

pub(super) type ImageVisitor =
    unsafe extern "C" fn(*mut c_void, *const ImagePlacement, *const u8, usize) -> bool;

unsafe extern "C" {
    pub fn termera_vt_abi_matches(
        state: usize,
        cell: usize,
        reply_size: usize,
        image_size: usize,
    ) -> bool;
    pub fn termera_vt_new(
        cols: u16,
        rows: u16,
        bytes: usize,
        lines: usize,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn termera_vt_free(vt: *mut c_void);
    pub fn termera_vt_colors(vt: *mut c_void, colors: *const u8) -> i32;
    pub fn termera_vt_write(vt: *mut c_void, bytes: *const u8, len: usize, sink: *mut Reply)
    -> i32;
    pub fn termera_vt_resize(
        vt: *mut c_void,
        cols: u16,
        rows: u16,
        cell_width: u32,
        cell_height: u32,
        sink: *mut Reply,
    ) -> i32;
    pub fn termera_vt_state(vt: *mut c_void, state: *mut State) -> i32;
    pub fn termera_vt_dec_mode(vt: *mut c_void, mode: u16, enabled: *mut bool) -> i32;
    pub fn termera_vt_begin_rows(vt: *mut c_void, full: *mut bool) -> i32;
    pub fn termera_vt_next_row(vt: *mut c_void, id: *mut u64, dirty: *mut bool) -> i32;
    pub fn termera_vt_copy_row(vt: *mut c_void, output: *mut Cell, cols: usize) -> i32;
    pub fn termera_vt_frame(vt: *mut c_void, output: *mut Cell, capacity: usize) -> i32;
    pub fn termera_vt_viewport_cursor(
        vt: *mut c_void,
        x: *mut u16,
        y: *mut u16,
        visible: *mut bool,
    ) -> i32;
    pub fn termera_vt_scroll(vt: *mut c_void, delta: i32, prompts: u8) -> i32;
    pub fn termera_vt_pwd(vt: *mut c_void, bytes: *mut u8, cap: usize, len: *mut usize) -> i32;
    pub fn termera_vt_link(
        vt: *mut c_void,
        x: u16,
        y: u16,
        bytes: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> i32;
    pub fn termera_vt_select_all(
        vt: *mut c_void,
        bytes: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> i32;
    pub fn termera_vt_search(
        vt: *mut c_void,
        bytes: *const u8,
        len: usize,
        matches: *mut usize,
    ) -> i32;
    pub fn termera_vt_snapshot(vt: *mut c_void, bytes: *mut u8, cap: usize, len: *mut usize)
    -> i32;
    pub fn termera_vt_restore(
        bytes: *const u8,
        len: usize,
        history_bytes: usize,
        history_lines: usize,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn termera_vt_find_next(
        vt: *mut c_void,
        bytes: *const u8,
        len: usize,
        matches: *mut usize,
        selected: *mut usize,
    ) -> i32;
    pub fn termera_vt_image_count(vt: *mut c_void, count: *mut usize) -> i32;
    pub fn termera_vt_visit_images(
        vt: *mut c_void,
        visit: ImageVisitor,
        context: *mut c_void,
    ) -> i32;
    pub fn termera_vt_memory(vt: *mut c_void, grid: *mut u64, images: *mut u64) -> i32;
    pub fn termera_vt_key(
        vt: *mut c_void,
        key: u8,
        letter: u8,
        control: bool,
        alt: bool,
        bytes: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> i32;
    pub fn termera_vt_mouse_button(
        vt: *mut c_void,
        state: State,
        cell_width: u32,
        cell_height: u32,
        x: f32,
        y: f32,
        button: u8,
        pressed: bool,
        mods: u16,
        bytes: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> i32;
    pub fn termera_vt_focus(gained: bool, bytes: *mut u8, cap: usize, len: *mut usize) -> i32;
    pub fn termera_vt_paste(
        text: *mut u8,
        text_len: usize,
        bracketed: bool,
        out: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> i32;
}
