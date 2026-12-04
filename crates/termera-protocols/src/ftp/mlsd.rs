// SPDX-License-Identifier: GPL-3.0-only

//! Bounded parsing of RFC 3659 `MLSD` records.

use std::ffi::OsStr;

use termera_domain::{
    Error,
    files::{FileEntry, FileKind, FileName},
};

pub(super) const PAGE_ENTRIES: usize = 128;
pub(super) const MAX_LINE_BYTES: usize = 8 * 1024;
pub(super) const MAX_LINES_PER_PAGE: usize = PAGE_ENTRIES * 4;
pub(super) const MAX_DIRECTORY_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_DIRECTORY_ENTRIES: usize = 256 * 1024;

/// Parse one `MLSD` record. `Ok(None)` omits the fake `.`/`..` entries and
/// names that cannot be represented as one safe path component.
pub(super) fn parse(line: &[u8]) -> Result<Option<FileEntry>, Error> {
    let line = line.strip_suffix(b"\r".as_slice()).unwrap_or(line);
    if line.is_empty() {
        return Ok(None);
    }
    let split = line
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or(Error::Unavailable)?;
    let (facts, name) = (&line[..split], &line[split + 1..]);
    if facts.is_empty() || !facts.ends_with(b";".as_slice()) || name.is_empty() {
        return Err(Error::Unavailable);
    }

    let mut kind = None;
    let mut size = None;
    for fact in facts.split(|byte| *byte == b';') {
        if fact.is_empty() {
            continue;
        }
        let equals = fact
            .iter()
            .position(|byte| *byte == b'=')
            .ok_or(Error::Unavailable)?;
        let (key, value) = (&fact[..equals], &fact[equals + 1..]);
        if key.eq_ignore_ascii_case(b"type") {
            kind = Some(if value.eq_ignore_ascii_case(b"file") {
                FileKind::File
            } else if value.eq_ignore_ascii_case(b"dir") {
                FileKind::Directory
            } else if value.eq_ignore_ascii_case(b"cdir") || value.eq_ignore_ascii_case(b"pdir") {
                return Ok(None);
            } else if value
                .windows(5)
                .any(|part| part.eq_ignore_ascii_case(b"slink"))
                || value
                    .windows(7)
                    .any(|part| part.eq_ignore_ascii_case(b"symlink"))
            {
                FileKind::Symlink
            } else {
                FileKind::Other
            });
        } else if key.eq_ignore_ascii_case(b"size")
            && let Ok(text) = std::str::from_utf8(value)
            && let Ok(bytes) = text.parse::<u64>()
        {
            size = Some(bytes);
        }
    }
    let kind = kind.ok_or(Error::Unavailable)?;
    if (name.len() == 1 && name[0] == b'.')
        || (name.len() == 2 && name[0] == b'.' && name[1] == b'.')
        || name
            .iter()
            .any(|byte| matches!(byte, 0 | b'/' | b'\\' | b'\r' | b'\n' | 0xff))
    {
        return Ok(None);
    }
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(name)
    };
    #[cfg(not(unix))]
    let name = {
        let Ok(name) = std::str::from_utf8(name) else {
            return Ok(None);
        };
        OsStr::new(name)
    };
    let Ok(name) = FileName::new(name) else {
        return Ok(None);
    };
    Ok(Some(FileEntry {
        name,
        kind,
        size: size.filter(|_| kind == FileKind::File),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_with_facts_are_classified() {
        let entry = parse(b"type=file;size=12; name.txt").unwrap().unwrap();
        assert_eq!(entry.name.as_os_str(), OsStr::new("name.txt"));
        assert_eq!(entry.kind, FileKind::File);
        assert_eq!(entry.size, Some(12));

        let entry = parse(b"Type=DIR; subdir").unwrap().unwrap();
        assert_eq!(entry.kind, FileKind::Directory);
        assert_eq!(entry.size, None);

        let entry = parse(b"type=OS.unix=slink; link").unwrap().unwrap();
        assert_eq!(entry.kind, FileKind::Symlink);

        let entry = parse("type=file;size=7; 数据.md".as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(entry.name.as_os_str(), OsStr::new("数据.md"));
    }

    #[test]
    fn fake_and_unsafe_names_are_omitted() {
        for line in [
            b"type=cdir; .".as_slice(),
            b"type=pdir; ..".as_slice(),
            b"type=file; ../escape".as_slice(),
            b"type=file; dir/file".as_slice(),
            b"type=file; dir\\file".as_slice(),
            b"type=file; bad\0name".as_slice(),
            b"type=file; .".as_slice(),
            b"type=file; ..".as_slice(),
            b"".as_slice(),
        ] {
            assert_eq!(parse(line), Ok(None), "{line:?}");
        }
    }

    #[test]
    fn malformed_facts_are_rejected() {
        for line in [
            b"type=file;".as_slice(),
            b"type=file;name".as_slice(),
            b"size=1; name".as_slice(),
            b" type=file; name".as_slice(),
        ] {
            assert_eq!(parse(line), Err(Error::Unavailable), "{line:?}");
        }
        assert_eq!(
            parse(b"type=file; name"),
            Ok(Some(FileEntry {
                name: FileName::new(OsStr::new("name")).unwrap(),
                kind: FileKind::File,
                size: None,
            }))
        );
        assert_eq!(parse(b"size=1; name"), Err(Error::Unavailable));
        assert_eq!(parse(b"type=file"), Err(Error::Unavailable));
    }

    #[test]
    fn an_invalid_size_does_not_reject_the_entry() {
        let entry = parse(b"type=file;size=nope; name").unwrap().unwrap();
        assert_eq!(entry.size, None);
    }
}
