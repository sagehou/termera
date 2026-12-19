// SPDX-License-Identifier: GPL-3.0-only

//! A bounded, synchronous adapter for the pinned Ghostty VT library.

mod ffi;
mod image;

pub use image::{ImageLayer, InlineImage};

use std::{ffi::c_void, fmt, marker::PhantomData, ptr::NonNull, rc::Rc};

pub const VERSION: &str = "1.0.2";
pub const MAX_BATCH: usize = 64 * 1024;
const MAX_SNAPSHOT: usize = 4 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;
const OUT_OF_SPACE: i32 = -3;
const LIMIT_EXCEEDED: i32 = -6;
const REJECTED: i32 = -7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    AbiMismatch,
    InvalidDimensions,
    SizeLimit,
    ReplyLimit,
    PasteRejected,
    InvalidUtf8,
    Native(i32),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbiMismatch => write!(formatter, "Ghostty VT {VERSION} ABI check failed"),
            Self::InvalidDimensions => {
                formatter.write_str("terminal dimensions exceed the supported bounds")
            }
            Self::SizeLimit => {
                formatter.write_str("terminal input or output exceeds its size limit")
            }
            Self::ReplyLimit => {
                formatter.write_str("terminal accepted input but generated too many replies")
            }
            Self::PasteRejected => {
                formatter.write_str("clipboard text requires paste confirmation")
            }
            Self::InvalidUtf8 => formatter.write_str("terminal metadata is not UTF-8"),
            Self::Native(code) => write!(formatter, "Ghostty VT returned error {code}"),
        }
    }
}

impl std::error::Error for Error {}

fn status(code: i32) -> Result<(), Error> {
    match code {
        0 => Ok(()),
        OUT_OF_SPACE | LIMIT_EXCEEDED => Err(Error::SizeLimit),
        REJECTED => Err(Error::PasteRejected),
        code => Err(Error::Native(code)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ColorDefaults {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub scrollback_bytes: usize,
    pub scrollback_lines: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchMatch {
    /// The index in newest-to-oldest order.
    pub index: usize,
    pub count: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            scrollback_bytes: 1024 * 1024,
            scrollback_lines: 500,
        }
    }
}

impl Limits {
    fn check(self) -> Result<(), Error> {
        if self.scrollback_bytes > 8 * 1024 * 1024 || self.scrollback_lines > 5_000 {
            return Err(Error::SizeLimit);
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub cols: u16,
    pub rows: u16,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub history_rows: usize,
    alternate: u8,
    cursor_visible: u8,
    pub kitty_flags: u8,
    at_prompt: u8,
}

impl State {
    pub fn alternate_screen(self) -> bool {
        self.alternate != 0
    }
    pub fn cursor_visible(self) -> bool {
        self.cursor_visible != 0
    }
    pub fn at_prompt(self) -> bool {
        self.at_prompt != 0
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Cell {
    codepoints: [u32; 16],
    count: u8,
    pub width: u8,
    truncated: u8,
    bold: u8,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    background_explicit: u8,
}

impl Cell {
    pub fn text(&self) -> impl Iterator<Item = char> + '_ {
        self.codepoints
            .iter()
            .take(usize::from(self.count))
            .map(|&cp| char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    pub(crate) fn has_text(&self) -> bool {
        self.count != 0
    }

    pub(crate) fn text_matches(&self, text: &str) -> bool {
        if self.count == 1 && self.codepoints[0] < 128 {
            return text.as_bytes() == [self.codepoints[0] as u8];
        }
        self.text().eq(text.chars())
    }

    pub fn truncated(&self) -> bool {
        self.truncated != 0
    }
    pub fn bold(&self) -> bool {
        self.bold != 0
    }

    pub fn has_background(&self) -> bool {
        self.background_explicit != 0
    }
}

pub(crate) type RenderedRows<T> = (State, Vec<([u64; 2], T)>);

pub struct Frame {
    state: State,
    cells: Vec<Cell>,
}

impl Frame {
    pub fn state(&self) -> State {
        self.state
    }

    pub fn rows(&self) -> impl Iterator<Item = &[Cell]> {
        self.cells.chunks_exact(usize::from(self.state.cols))
    }
}

/// A snapshot emitted locally by this version of the adapter.
pub struct Snapshot {
    bytes: Vec<u8>,
    limits: Limits,
}

impl Snapshot {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
}

#[derive(Clone, Copy, Debug)]
pub struct MouseButtonEvent {
    pub position: [f32; 2],
    pub button: MouseButton,
    pub pressed: bool,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub enum Key {
    Up,
    Enter,
    Escape,
    Backspace,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    Tab,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

#[derive(Clone, Copy, Debug)]
pub enum KeyInput {
    Named(Key),
    Letter(u8),
}

/// An instance and all of its native state are confined to the owning thread.
pub struct Terminal {
    handle: NonNull<c_void>,
    limits: Limits,
    thread: PhantomData<Rc<()>>,
}

impl Terminal {
    pub fn new(cols: u16, rows: u16, limits: Limits) -> Result<Self, Error> {
        check_dimensions(cols, rows, 1, 1)?;
        limits.check()?;
        check_abi()?;
        let mut handle = std::ptr::null_mut();
        // SAFETY: The out pointer is writable for one pointer; C owns all native allocations.
        status(unsafe {
            ffi::termera_vt_new(
                cols,
                rows,
                limits.scrollback_bytes,
                limits.scrollback_lines,
                &mut handle,
            )
        })?;
        Self::from_owned_handle(handle, limits)
    }

    fn from_owned_handle(handle: *mut c_void, limits: Limits) -> Result<Self, Error> {
        let handle = NonNull::new(handle).ok_or(Error::AbiMismatch)?;
        Ok(Self {
            handle,
            limits,
            thread: PhantomData,
        })
    }

    /// Apply up to 64 KiB of VT output and return the corresponding PTY replies.
    /// A reply limit or native error can occur after the input has been consumed.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        if bytes.len() > MAX_BATCH {
            return Err(Error::SizeLimit);
        }
        collect_replies(MAX_BATCH, |sink| {
            // SAFETY: The handle is unique and both buffers outlive the synchronous call.
            unsafe {
                ffi::termera_vt_write(self.handle.as_ptr(), bytes.as_ptr(), bytes.len(), sink)
            }
        })
    }

    /// Resize the grid and collect any in-band size report for the PTY.
    pub(super) fn set_colors(&mut self, colors: ColorDefaults) -> Result<(), Error> {
        let mut bytes = [[0u8; 3]; 19];
        bytes[..3].copy_from_slice(&[colors.foreground, colors.background, colors.cursor]);
        bytes[3..].copy_from_slice(&colors.ansi);
        // SAFETY: The exclusive terminal and exactly 19 RGB triples remain
        // live throughout the synchronous call. Ghostty copies the values.
        status(unsafe {
            ffi::termera_vt_colors(self.handle.as_ptr(), bytes.as_flattened().as_ptr())
        })
    }

    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<Vec<u8>, Error> {
        check_dimensions(cols, rows, cell_width, cell_height)?;
        collect_replies(64, |sink| {
            // SAFETY: The live terminal and reply sink are exclusive for the synchronous call.
            unsafe {
                ffi::termera_vt_resize(
                    self.handle.as_ptr(),
                    cols,
                    rows,
                    cell_width,
                    cell_height,
                    sink,
                )
            }
        })
    }

    pub fn state(&self) -> Result<State, Error> {
        let mut state = State::default();
        // SAFETY: `State` uses the checked C layout and remains writable for the call.
        status(unsafe { ffi::termera_vt_state(self.handle.as_ptr(), &mut state) })?;
        Ok(state)
    }

    pub fn dec_mode(&self, mode: u16) -> Result<bool, Error> {
        let mut enabled = false;
        // SAFETY: The bridge maps the mode and writes one bool to the stack out pointer.
        status(unsafe { ffi::termera_vt_dec_mode(self.handle.as_ptr(), mode, &mut enabled) })?;
        Ok(enabled)
    }

    /// Copy the viewport. During a synchronized-output hold, keep the previous frame.
    /// The eventual session renderer owns the timeout policy for an unfinished hold.
    pub fn frame(&mut self) -> Result<Option<Frame>, Error> {
        if self.dec_mode(2026)? {
            return Ok(None);
        }
        self.copy_frame().map(Some)
    }

    pub(crate) fn copy_frame(&mut self) -> Result<Frame, Error> {
        let mut state = self.state()?;
        check_dimensions(state.cols, state.rows, 1, 1)?;
        let mut cells = vec![Cell::default(); usize::from(state.cols) * usize::from(state.rows)];
        // SAFETY: The C function writes at most `cells.len()` checked-layout cells.
        status(unsafe {
            ffi::termera_vt_frame(self.handle.as_ptr(), cells.as_mut_ptr(), cells.len())
        })?;
        self.viewport_cursor(&mut state)?;
        Ok(Frame { state, cells })
    }

    /// Decode only rows missing from the immediately previous render state.
    /// The opaque identity is scoped to this terminal and both words matter.
    pub(crate) fn render_rows<T>(
        &mut self,
        mut reuse: impl FnMut([u64; 2]) -> Option<T>,
        mut decode: impl FnMut(&[Cell], Option<T>) -> T,
    ) -> Result<RenderedRows<T>, Error> {
        let mut state = self.state()?;
        check_dimensions(state.cols, state.rows, 1, 1)?;
        let mut full = true;
        // SAFETY: The handle and its iterator are exclusive for the whole loop.
        status(unsafe { ffi::termera_vt_begin_rows(self.handle.as_ptr(), &mut full) })?;
        let mut cells = Vec::new();
        let mut rows = Vec::with_capacity(usize::from(state.rows));
        for _ in 0..state.rows {
            let mut id = [0; 2];
            let mut dirty = true;
            // SAFETY: C writes two u64 words and one bool, and rejects a missing row.
            status(unsafe {
                ffi::termera_vt_next_row(self.handle.as_ptr(), id.as_mut_ptr(), &mut dirty)
            })?;
            let cached = if id == [0; 2] { None } else { reuse(id) };
            if !full
                && !dirty
                && let Some(row) = cached
            {
                rows.push((id, row));
                continue;
            }
            cells.resize(usize::from(state.cols), Cell::default());
            // SAFETY: The bridge checks capacity and fills all fields consumed by
            // Cell accessors. Only the first count codepoints are meaningful.
            status(unsafe {
                ffi::termera_vt_copy_row(self.handle.as_ptr(), cells.as_mut_ptr(), cells.len())
            })?;
            rows.push((id, decode(&cells, cached)));
        }
        self.viewport_cursor(&mut state)?;
        Ok((state, rows))
    }

    fn viewport_cursor(&mut self, state: &mut State) -> Result<(), Error> {
        let mut viewport_cursor = false;
        // SAFETY: The render state is current and the pointers refer to writable scalars.
        status(unsafe {
            ffi::termera_vt_viewport_cursor(
                self.handle.as_ptr(),
                &mut state.cursor_x,
                &mut state.cursor_y,
                &mut viewport_cursor,
            )
        })?;
        state.cursor_visible &= u8::from(viewport_cursor);
        Ok(())
    }

    pub fn scroll(&mut self, delta: i32, prompts: bool) -> Result<(), Error> {
        // SAFETY: The terminal handle is exclusive and the bridge copies the scalar offset.
        status(unsafe { ffi::termera_vt_scroll(self.handle.as_ptr(), delta, u8::from(prompts)) })
    }

    pub fn working_directory(&self) -> Result<String, Error> {
        let bytes = buffer(8 * 1024, |out, cap, len| {
            // SAFETY: C copies the borrowed string into our destination during this call.
            unsafe { ffi::termera_vt_pwd(self.handle.as_ptr(), out, cap, len) }
        })?;
        String::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)
    }

    pub fn hyperlink(&self, x: u16, y: u16) -> Result<String, Error> {
        let bytes = buffer(8 * 1024, |out, cap, len| {
            // SAFETY: The grid reference is used only inside C during this read.
            unsafe { ffi::termera_vt_link(self.handle.as_ptr(), x, y, out, cap, len) }
        })?;
        String::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)
    }

    /// Extract plain text from the active screen and its retained history.
    pub fn extract_text(&mut self) -> Result<String, Error> {
        let bytes = buffer(MAX_TEXT, |out, cap, len| {
            // SAFETY: The formatter and selection remain inside C and cannot outlive the call.
            unsafe { ffi::termera_vt_select_all(self.handle.as_ptr(), out, cap, len) }
        })?;
        String::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)
    }

    pub fn search_count(&mut self, needle: &str) -> Result<usize, Error> {
        if needle.len() > 1024 {
            return Err(Error::SizeLimit);
        }
        if needle.is_empty() {
            return Ok(0);
        }
        let mut matches = 0;
        // SAFETY: The search is freed before returning and the string outlives it.
        status(unsafe {
            ffi::termera_vt_search(
                self.handle.as_ptr(),
                needle.as_ptr(),
                needle.len(),
                &mut matches,
            )
        })?;
        Ok(matches)
    }

    /// Select the next older match, wrapping to the newest when necessary.
    pub fn find_next(&mut self, needle: &str) -> Result<Option<SearchMatch>, Error> {
        if needle.len() > 1024 {
            return Err(Error::SizeLimit);
        }
        if needle.is_empty() {
            return Ok(None);
        }
        let (mut count, mut index) = (0, 0);
        // SAFETY: The bridge copies the needle and writes only the two caller-owned counters.
        status(unsafe {
            ffi::termera_vt_find_next(
                self.handle.as_ptr(),
                needle.as_ptr(),
                needle.len(),
                &mut count,
                &mut index,
            )
        })?;
        Ok((count > 0).then_some(SearchMatch { index, count }))
    }

    pub fn snapshot(&mut self) -> Result<Snapshot, Error> {
        let bytes = buffer(MAX_SNAPSHOT, |out, cap, len| {
            // SAFETY: Encoding is synchronous with exclusive terminal access and bounded output.
            unsafe { ffi::termera_vt_snapshot(self.handle.as_ptr(), out, cap, len) }
        })?;
        Ok(Snapshot {
            bytes,
            limits: self.limits,
        })
    }

    pub fn restore(snapshot: &Snapshot) -> Result<Self, Error> {
        check_abi()?;
        let mut handle = std::ptr::null_mut();
        // SAFETY: Only locally encoded snapshots can reach here. The buffer stays immutable
        // through the decode; the decoder releases its borrow before returning ownership.
        status(unsafe {
            ffi::termera_vt_restore(
                snapshot.bytes.as_ptr(),
                snapshot.bytes.len(),
                snapshot.limits.scrollback_bytes,
                snapshot.limits.scrollback_lines,
                &mut handle,
            )
        })?;
        Self::from_owned_handle(handle, snapshot.limits)
    }

    pub fn image_count(&mut self) -> Result<usize, Error> {
        let mut count = 0;
        // SAFETY: The terminal and its render iterator are exclusive during the call.
        status(unsafe { ffi::termera_vt_image_count(self.handle.as_ptr(), &mut count) })?;
        Ok(count)
    }

    /// Ghostty grid and image allocations, excluding process and renderer overhead.
    pub fn native_memory(&self) -> Result<(u64, u64), Error> {
        let (mut grid, mut images) = (0, 0);
        // SAFETY: The result is copied into two caller-owned integers.
        status(unsafe { ffi::termera_vt_memory(self.handle.as_ptr(), &mut grid, &mut images) })?;
        Ok((grid, images))
    }

    pub fn key(&mut self, key: Key) -> Result<Vec<u8>, Error> {
        self.encode_key(KeyInput::Named(key), false, false)
    }

    pub fn encode_key(
        &mut self,
        key: KeyInput,
        control: bool,
        alt: bool,
    ) -> Result<Vec<u8>, Error> {
        let (index, letter) = match key {
            KeyInput::Named(key) => (key as u8, 0),
            KeyInput::Letter(value) => (u8::MAX, value.to_ascii_lowercase()),
        };
        buffer(64, |out, cap, len| {
            // SAFETY: The key enum maps to the bridge's indices and C retains no buffer.
            unsafe {
                ffi::termera_vt_key(
                    self.handle.as_ptr(),
                    index,
                    letter,
                    control,
                    alt,
                    out,
                    cap,
                    len,
                )
            }
        })
    }

    pub fn mouse_press(
        &mut self,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, Error> {
        self.mouse_button(
            MouseButtonEvent {
                position: [x, y],
                button: MouseButton::Left,
                pressed: true,
                shift: false,
                control: false,
                alt: false,
            },
            width,
            height,
        )
    }

    pub fn mouse_button(
        &mut self,
        event: MouseButtonEvent,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, Error> {
        let state = self.state()?;
        check_dimensions(state.cols, state.rows, width, height)?;
        let [mut x, mut y] = event.position;
        let max_x = (u32::from(state.cols) * width) as f32;
        let max_y = (u32::from(state.rows) * height) as f32;
        if !x.is_finite() || !y.is_finite() {
            return Err(Error::InvalidDimensions);
        }
        if event.pressed {
            if x < 0.0 || y < 0.0 || x >= max_x || y >= max_y {
                return Err(Error::InvalidDimensions);
            }
        } else {
            // Finish a drag that released just beyond the visible grid.
            x = x.clamp(0.0, max_x - 1.0);
            y = y.clamp(0.0, max_y - 1.0);
        }
        let mods =
            u16::from(event.shift) | (u16::from(event.control) << 1) | (u16::from(event.alt) << 2);
        buffer(64, |out, cap, len| {
            // SAFETY: Pixel geometry is checked and all buffers are caller-owned.
            unsafe {
                ffi::termera_vt_mouse_button(
                    self.handle.as_ptr(),
                    state,
                    width,
                    height,
                    x,
                    y,
                    event.button as u8,
                    event.pressed,
                    mods,
                    out,
                    cap,
                    len,
                )
            }
        })
    }

    pub fn focus(&self, gained: bool) -> Result<Vec<u8>, Error> {
        if !self.dec_mode(1004)? {
            return Ok(Vec::new());
        }
        buffer(16, |out, cap, len| {
            // SAFETY: The encoder only writes into the supplied buffer and length.
            unsafe { ffi::termera_vt_focus(gained, out, cap, len) }
        })
    }

    pub fn paste(&self, text: &str) -> Result<Vec<u8>, Error> {
        if text.len() > MAX_BATCH {
            return Err(Error::SizeLimit);
        }
        let bracketed = self.dec_mode(2004)?;
        let mut text = text.as_bytes().to_vec();
        buffer(text.len() + 16, |out, cap, len| {
            // SAFETY: C may normalize the input in place, but both buffers are exclusive and bounded.
            unsafe {
                ffi::termera_vt_paste(text.as_mut_ptr(), text.len(), bracketed, out, cap, len)
            }
        })
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: This instance uniquely owns the bridge handle and drops it exactly once.
        unsafe { ffi::termera_vt_free(self.handle.as_ptr()) };
    }
}

fn check_abi() -> Result<(), Error> {
    // SAFETY: This function compares the linked version and plain C layout sizes.
    if unsafe {
        ffi::termera_vt_abi_matches(
            size_of::<State>(),
            size_of::<Cell>(),
            size_of::<ffi::Reply>(),
            size_of::<ffi::ImagePlacement>(),
        )
    } {
        Ok(())
    } else {
        Err(Error::AbiMismatch)
    }
}

fn check_dimensions(cols: u16, rows: u16, width: u32, height: u32) -> Result<(), Error> {
    if !(1..=400).contains(&cols)
        || !(1..=200).contains(&rows)
        || !(1..=256).contains(&width)
        || !(1..=256).contains(&height)
    {
        return Err(Error::InvalidDimensions);
    }
    Ok(())
}

fn buffer(
    capacity: usize,
    write: impl FnOnce(*mut u8, usize, *mut usize) -> i32,
) -> Result<Vec<u8>, Error> {
    let mut bytes = vec![0; capacity];
    let mut length = 0;
    status(write(bytes.as_mut_ptr(), capacity, &mut length))?;
    if length > capacity {
        return Err(Error::AbiMismatch);
    }
    bytes.truncate(length);
    Ok(bytes)
}

fn collect_replies(
    capacity: usize,
    call: impl FnOnce(&mut ffi::Reply) -> i32,
) -> Result<Vec<u8>, Error> {
    let mut replies = Vec::with_capacity(capacity);
    let mut sink = ffi::Reply {
        bytes: replies.as_mut_ptr(),
        capacity,
        length: 0,
        overflow: false,
    };
    status(call(&mut sink))?;
    if sink.overflow || sink.length > capacity {
        return Err(Error::ReplyLimit);
    }
    // SAFETY: The private call initializes exactly the reply bytes counted in length.
    unsafe { replies.set_len(sink.length) };
    Ok(replies)
}
