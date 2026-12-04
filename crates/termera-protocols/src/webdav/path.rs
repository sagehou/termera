// SPDX-License-Identifier: GPL-3.0-only

use percent_encoding::percent_decode_str;
use termera_domain::{
    Error,
    files::{FileName, FilePath},
};
use url::{Origin, Url};

const MAX_URL_BYTES: usize = 8192;

pub(super) fn root(input: &str) -> Result<Url, Error> {
    if !valid_url_text(input) {
        return Err(Error::InvalidInput);
    }
    let url = Url::parse(input).map_err(|_| Error::InvalidInput)?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() || has_userinfo(&url) {
        return Err(Error::InvalidInput);
    }
    segments(url_path(input)?)?;
    Ok(url)
}

pub(super) fn request_url(root: &Url, path: &FilePath, directory: bool) -> Result<Url, Error> {
    let mut url = root.clone();
    {
        let mut target = url.path_segments_mut().map_err(|_| Error::InvalidInput)?;
        target.pop_if_empty();
        let mut maximum = root.as_str().len();
        for name in path.components() {
            let name = name.as_os_str().to_str().ok_or(Error::InvalidInput)?;
            maximum = maximum.saturating_add(name.len().saturating_mul(3) + 1);
            if maximum >= MAX_URL_BYTES || !valid_name(name) {
                return Err(Error::InvalidInput);
            }
            target.push(name);
        }
        if directory {
            target.push("");
        }
    }
    Ok(url)
}

pub(super) struct Collection {
    origin: Origin,
    path: Vec<FileName>,
}

pub(super) fn collection(url: &Url) -> Result<Collection, Error> {
    Ok(Collection {
        origin: url.origin(),
        path: segments(url.path())?,
    })
}

impl Collection {
    /// Accept the collection itself and its direct children on the same origin.
    pub(super) fn child(&self, href: &str) -> Result<Option<FileName>, Error> {
        let path = if !valid_url_text(href) || href.starts_with("//") {
            return Err(Error::Unavailable);
        } else if href.starts_with('/') {
            href
        } else {
            let url = Url::parse(href).map_err(|_| Error::Unavailable)?;
            if url.origin() != self.origin || has_userinfo(&url) {
                return Err(Error::Unavailable);
            }
            url_path(href).map_err(|_| Error::Unavailable)?
        };
        let names = segments(path).map_err(|_| Error::Unavailable)?;
        match names.strip_prefix(self.path.as_slice()) {
            Some([]) => Ok(None),
            Some([name]) => Ok(Some(name.clone())),
            _ => Err(Error::Unavailable),
        }
    }
}

fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn valid_url_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() < MAX_URL_BYTES
        && !text.contains([' ', '\\', '?', '#'])
        && !text.chars().any(char::is_control)
}

fn valid_name(name: &str) -> bool {
    !name.contains('\\') && !name.chars().any(char::is_control)
}

fn url_path(absolute: &str) -> Result<&str, Error> {
    let (_, rest) = absolute.split_once("://").ok_or(Error::InvalidInput)?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::InvalidInput);
    }
    Ok(rest.find('/').map_or("/", |start| &rest[start..]))
}

fn segments(path: &str) -> Result<Vec<FileName>, Error> {
    if path.starts_with("//") {
        return Err(Error::InvalidInput);
    }
    let path = path.strip_prefix('/').ok_or(Error::InvalidInput)?;
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.split('/')
        .map(|part| {
            let bytes = part.as_bytes();
            for (index, &byte) in bytes.iter().enumerate() {
                if byte == b'%'
                    && !bytes
                        .get(index + 1..index + 3)
                        .is_some_and(|code| code.iter().all(u8::is_ascii_hexdigit))
                {
                    return Err(Error::InvalidInput);
                }
            }
            let decoded = percent_decode_str(part)
                .decode_utf8()
                .map_err(|_| Error::InvalidInput)?;
            if !valid_name(&decoded) {
                return Err(Error::InvalidInput);
            }
            FileName::new(decoded.as_ref())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_bound_urls_from_file_components() {
        let root = root("https://dav.example/files%20home").unwrap();
        let path = FilePath::default().join(FileName::new("notes #1%.txt").unwrap());
        assert_eq!(
            request_url(&root, &path, false).unwrap().as_str(),
            "https://dav.example/files%20home/notes%20%231%25.txt"
        );
        let collection = request_url(&root, &FilePath::default(), true).unwrap();
        assert_eq!(collection.as_str(), "https://dav.example/files%20home/");
        for invalid in [
            "https://:@dav.example/files/",
            "https://dav.example/files ",
            "https://dav.example//",
            "https://dav.example/a/%2E%2E/root/",
        ] {
            assert_eq!(super::root(invalid), Err(Error::InvalidInput), "{invalid}");
        }
    }

    #[test]
    fn validates_origin_and_decodes_only_one_direct_child() {
        let root = root("https://dav.example/dav/").unwrap();
        let collection = collection(&root).unwrap();
        assert_eq!(collection.child("/dav"), Ok(None));
        assert_eq!(
            collection.child("https://dav.example:443/dav/raw%20name.txt"),
            Ok(Some(FileName::new("raw name.txt").unwrap()))
        );
        for href in [
            "https://other.example/dav/file",
            "http://dav.example/dav/file",
            "https://user@dav.example/dav/file",
            "//dav.example/dav/file",
            "/dav/%2fescape",
            "/dav/%2e%2e/dav/file",
            "/dav/sub/file",
            "/dav/invalid%",
            "/dav/%ff",
            "/dav/%5cfile",
            "/dav-other/file",
            "/dav/file?query",
        ] {
            assert_eq!(collection.child(href), Err(Error::Unavailable), "{href}");
        }
    }
}
