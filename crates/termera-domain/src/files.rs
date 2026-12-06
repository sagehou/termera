// SPDX-License-Identifier: GPL-3.0-only

//! File operations scoped to a provider's selected root and authenticated owner.

use std::{
    ffi::{OsStr, OsString},
    num::NonZeroU32,
    path::{Component, Path},
};

use crate::{CapabilityFuture, Error, RequestContext};

pub const MAX_READ_BYTES: u32 = 64 * 1024;

/// A single filename component. Preserve native filenames that cannot be represented as UTF-8.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileName(OsString);

impl FileName {
    pub fn new(name: impl Into<OsString>) -> Result<Self, Error> {
        let name = name.into();
        let mut components = Path::new(&name).components();
        if !matches!(components.next(), Some(Component::Normal(part)) if part == name)
            || components.next().is_some()
            || name.as_encoded_bytes().contains(&0)
            || (cfg!(windows) && name.as_encoded_bytes().contains(&b':'))
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self(name))
    }

    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }
}

/// A path made of validated names relative to the provider's root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FilePath(Vec<FileName>);

impl FilePath {
    pub fn join(&self, name: FileName) -> Self {
        let mut components = self.0.clone();
        components.push(name);
        Self(components)
    }

    pub fn components(&self) -> &[FileName] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileEntry {
    pub name: FileName,
    pub kind: FileKind,
    /// Byte length when reported for a regular file.
    pub size: Option<u64>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct DirectoryPage {
    pub entries: Vec<FileEntry>,
    /// An empty page with more entries can result from concurrent deletions.
    pub has_more: bool,
}

/// A single-use listing that the caller can release by dropping the reader.
pub trait DirectoryReader: Send + Sync {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage>;
}

/// An open regular file. Read calls may return short chunks.
pub trait FileReader: Send {
    fn size(&self) -> Option<u64>;

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>>;
}

pub trait FileProvider: Send + Sync {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>>;

    /// Return up to `limit` bytes from `offset`. An empty result marks EOF.
    fn read_range<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_are_single_lossless_components() {
        for invalid in ["", ".", "..", "/", "/file", "a/b", "a/", "a\0b"] {
            assert_eq!(FileName::new(invalid), Err(Error::InvalidInput));
        }
        #[cfg(windows)]
        for invalid in ["dir\\name", "C:name", "file:stream"] {
            assert_eq!(FileName::new(invalid), Err(Error::InvalidInput));
        }
        let name = FileName::new("数据.md").unwrap();
        let file = FilePath::default().join(name.clone());
        assert_eq!(file.components(), &[name]);
        assert_eq!(file.components()[0].as_os_str(), OsStr::new("数据.md"));
    }
}
