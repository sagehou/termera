// SPDX-License-Identifier: GPL-3.0-only

use std::mem;

use termera_domain::Error;

pub(super) const ZRQINIT: u8 = 0;
pub(super) const ZRINIT: u8 = 1;
pub(super) const ZSINIT: u8 = 2;
pub(super) const ZACK: u8 = 3;
pub(super) const ZFILE: u8 = 4;
pub(super) const ZSKIP: u8 = 5;
pub(super) const ZNAK: u8 = 6;
pub(super) const ZABORT: u8 = 7;
pub(super) const ZFIN: u8 = 8;
pub(super) const ZRPOS: u8 = 9;
pub(super) const ZDATA: u8 = 10;
pub(super) const ZEOF: u8 = 11;
pub(super) const ZFERR: u8 = 12;
pub(super) const ZCAN: u8 = 16;

pub(super) const CANFDX: u8 = 0x01;
pub(super) const CANFC32: u8 = 0x20;
pub(super) const ZCBIN: u8 = 1;
pub(super) const ZCRCE: u8 = b'h';
pub(super) const ZCRCG: u8 = b'i';
pub(super) const ZCRCQ: u8 = b'j';
pub(super) const ZCRCW: u8 = b'k';

pub(super) const ZDLE: u8 = 0x18;
pub(super) const CAN_LIMIT: u8 = 5;
const XON: u8 = 0x11;
const ZBIN: u8 = b'A';
const ZBIN32: u8 = b'C';
const ZRUB0: u8 = b'l';
const ZRUB1: u8 = b'm';
const HEADER_LIMIT: usize = 256;
const PACKET_LIMIT: usize = 8 * 1024;
const ENCODED_PACKET_LIMIT: usize = 2 * (PACKET_LIMIT + 5) + HEADER_LIMIT;

#[derive(Clone, Copy)]
pub(super) enum Crc {
    Crc16,
    Crc32,
}

impl Crc {
    fn len(self) -> usize {
        match self {
            Self::Crc16 => 2,
            Self::Crc32 => 4,
        }
    }

    fn verify(self, data: &[u8], end: Option<u8>, check: &[u8]) -> Result<(), Error> {
        let data = data.iter().copied().chain(end);
        let valid = match self {
            Self::Crc16 => check == crc16(data).to_be_bytes(),
            Self::Crc32 => check == crc32(data).to_le_bytes(),
        };
        valid.then_some(()).ok_or(Error::InvalidInput)
    }
}

pub(super) enum Event {
    Header { kind: u8, position: u32, crc: Crc },
    Packet { bytes: Vec<u8>, end: u8 },
    Finished,
}

pub(super) struct Wire {
    input: Input,
    trailer: Trailer,
    length: usize,
    cans: u8,
}

enum Input {
    Pad,
    Prefix,
    Header(Header),
    Packet(Packet),
    Finish { saw_o: bool },
}

#[derive(Default)]
enum Trailer {
    #[default]
    None,
    CrOrLf,
    Lf,
}

impl Wire {
    pub(super) fn start(kind: u8) -> Self {
        let mut header = Header::new(Crc::Crc16, true);
        header.bytes[0] = kind;
        header.length = 2;
        Self {
            input: Input::Header(header),
            trailer: Trailer::None,
            length: 6,
            cans: 0,
        }
    }

    pub(super) fn expect_packet(&mut self, crc: Crc) {
        self.input = Input::Packet(Packet::new(crc));
    }

    pub(super) fn expect_finish(&mut self) {
        self.input = Input::Finish { saw_o: false };
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cans == CAN_LIMIT
    }

    pub(super) fn push(&mut self, byte: u8) -> Result<Option<Event>, Error> {
        self.length += 1;
        let limit = if matches!(self.input, Input::Packet(_)) {
            ENCODED_PACKET_LIMIT
        } else {
            HEADER_LIMIT
        };
        if self.length > limit {
            return Err(Error::ResourceExhausted);
        }
        if matches!(byte & 0x7f, XON | 0x13) {
            return Ok(None);
        }
        match (mem::take(&mut self.trailer), byte & 0x7f) {
            (Trailer::CrOrLf, b'\r') => {
                self.trailer = Trailer::Lf;
                return Ok(None);
            }
            (Trailer::CrOrLf | Trailer::Lf, b'\n') => return Ok(None),
            _ => {}
        }
        if byte == ZDLE {
            self.cans += 1;
            return if self.cancelled() {
                Err(Error::Cancelled)
            } else {
                Ok(None)
            };
        }
        let escaped = match mem::take(&mut self.cans) {
            0 => false,
            1 => true,
            _ => return Err(Error::InvalidInput),
        };
        let event = match &mut self.input {
            Input::Pad | Input::Prefix if !escaped => {
                self.input = if byte == b'*' {
                    Input::Prefix
                } else {
                    Input::Pad
                };
                None
            }
            Input::Prefix => {
                self.input = Input::Header(match byte {
                    b'A' => Header::new(Crc::Crc16, false),
                    b'B' => Header::new(Crc::Crc16, true),
                    b'C' => Header::new(Crc::Crc32, false),
                    _ => return Err(Error::InvalidInput),
                });
                None
            }
            Input::Pad => None,
            Input::Header(header) => {
                let event = header.push(byte, escaped)?;
                if event.is_some() && header.hex {
                    self.trailer = Trailer::CrOrLf;
                }
                event
            }
            Input::Packet(packet) => packet.push(byte, escaped)?,
            Input::Finish { saw_o } if byte == b'O' && !escaped => {
                if mem::replace(saw_o, true) {
                    Some(Event::Finished)
                } else {
                    None
                }
            }
            Input::Finish { .. } => return Err(Error::InvalidInput),
        };
        if let Some(event) = &event {
            self.input = match (event, &self.input) {
                (
                    Event::Packet {
                        end: ZCRCG | ZCRCQ, ..
                    },
                    Input::Packet(packet),
                ) => Input::Packet(Packet::new(packet.crc)),
                _ => Input::Pad,
            };
            self.length = 0;
        }
        Ok(event)
    }
}

struct Header {
    crc: Crc,
    hex: bool,
    bytes: [u8; 9],
    length: usize,
}

impl Header {
    fn new(crc: Crc, hex: bool) -> Self {
        Self {
            crc,
            hex,
            bytes: [0; 9],
            length: 0,
        }
    }

    fn push(&mut self, byte: u8, escaped: bool) -> Result<Option<Event>, Error> {
        let length = 5 + self.crc.len();
        if self.hex {
            if escaped {
                return Err(Error::InvalidInput);
            }
            let digit = char::from(byte & 0x7f)
                .to_digit(16)
                .ok_or(Error::InvalidInput)? as u8;
            let slot = &mut self.bytes[self.length / 2];
            *slot = (*slot << 4) | digit;
            self.length += 1;
            if self.length != length * 2 {
                return Ok(None);
            }
        } else {
            self.bytes[self.length] = decode(byte, escaped)?;
            self.length += 1;
            if self.length != length {
                return Ok(None);
            }
        }
        let [kind, p0, p1, p2, p3, ..] = self.bytes;
        self.crc
            .verify(&self.bytes[..5], None, &self.bytes[5..length])?;
        Ok(Some(Event::Header {
            kind,
            position: u32::from_le_bytes([p0, p1, p2, p3]),
            crc: self.crc,
        }))
    }
}

struct Packet {
    crc: Crc,
    bytes: Vec<u8>,
    end: Option<u8>,
    check: [u8; 4],
    check_len: usize,
}

impl Packet {
    fn new(crc: Crc) -> Self {
        Self {
            crc,
            bytes: Vec::new(),
            end: None,
            check: [0; 4],
            check_len: 0,
        }
    }

    fn push(&mut self, byte: u8, escaped: bool) -> Result<Option<Event>, Error> {
        if let Some(end) = self.end {
            self.check[self.check_len] = decode(byte, escaped)?;
            self.check_len += 1;
            if self.check_len == self.crc.len() {
                self.crc
                    .verify(&self.bytes, Some(end), &self.check[..self.check_len])?;
                return Ok(Some(Event::Packet {
                    bytes: mem::take(&mut self.bytes),
                    end,
                }));
            }
        } else if escaped && matches!(byte, ZCRCE | ZCRCG | ZCRCQ | ZCRCW) {
            self.end = Some(byte);
        } else {
            if self.bytes.len() == PACKET_LIMIT {
                return Err(Error::ResourceExhausted);
            }
            self.bytes.push(decode(byte, escaped)?);
        }
        Ok(None)
    }
}

fn decode(byte: u8, escaped: bool) -> Result<u8, Error> {
    if !escaped {
        return Ok(byte);
    }
    match byte {
        b'l' => Ok(0x7f),
        b'm' => Ok(0xff),
        _ if byte & 0x60 == 0x40 => Ok(byte ^ 0x40),
        _ => Err(Error::InvalidInput),
    }
}

pub(super) fn reply(output: &mut Vec<u8>, kind: u8, position: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let [p0, p1, p2, p3] = position.to_le_bytes();
    let header = [kind, p0, p1, p2, p3];
    output.extend_from_slice(b"**\x18B");
    for byte in header.into_iter().chain(crc16(header).to_be_bytes()) {
        output.push(HEX[usize::from(byte >> 4)]);
        output.push(HEX[usize::from(byte & 0xf)]);
    }
    output.extend_from_slice(b"\r\n");
    if !matches!(kind, ZACK | ZFIN) {
        output.push(XON);
    }
}

pub(super) fn abort(output: &mut Vec<u8>) {
    reply(output, ZABORT, 0);
    output.extend_from_slice(&[ZDLE; 8]);
}

/// Encode a binary header with the sender's negotiated frame check.
pub(super) fn frame(output: &mut Vec<u8>, kind: u8, position: u32, crc: Crc) {
    output.extend_from_slice(&[
        b'*',
        ZDLE,
        match crc {
            Crc::Crc16 => ZBIN,
            Crc::Crc32 => ZBIN32,
        },
    ]);
    let [p0, p1, p2, p3] = position.to_le_bytes();
    let header = [kind, p0, p1, p2, p3];
    for byte in header {
        escape(output, byte);
    }
    match crc {
        Crc::Crc16 => {
            for byte in crc16(header).to_be_bytes() {
                escape(output, byte);
            }
        }
        Crc::Crc32 => {
            for byte in crc32(header).to_le_bytes() {
                escape(output, byte);
            }
        }
    }
}

/// Encode one data subpacket. The end marker is covered by the frame check.
pub(super) fn packet(output: &mut Vec<u8>, data: &[u8], end: u8, crc: Crc) {
    for &byte in data {
        escape(output, byte);
    }
    output.push(ZDLE);
    output.push(end);
    match crc {
        Crc::Crc16 => {
            for byte in crc16(data.iter().copied().chain([end])).to_be_bytes() {
                escape(output, byte);
            }
        }
        Crc::Crc32 => {
            for byte in crc32(data.iter().copied().chain([end])).to_le_bytes() {
                escape(output, byte);
            }
        }
    }
    if end == ZCRCW {
        output.push(XON);
    }
}

/// Escape control characters and the two rubout forms that must not pass raw.
fn escape(output: &mut Vec<u8>, byte: u8) {
    match byte {
        0x7f => output.extend_from_slice(&[ZDLE, ZRUB0]),
        0xff => output.extend_from_slice(&[ZDLE, ZRUB1]),
        _ if (byte & 0x7f) < 0x20 => output.extend_from_slice(&[ZDLE, byte ^ 0x40]),
        _ => output.push(byte),
    }
}

fn crc16(bytes: impl IntoIterator<Item = u8>) -> u16 {
    let mut crc = 0u16;
    for byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            };
        }
    }
    crc
}

fn crc32(bytes: impl IntoIterator<Item = u8>) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xedb8_8320
            };
        }
    }
    !crc
}
