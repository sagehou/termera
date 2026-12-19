// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashSet;

use crate::domain::{Error, files::MAX_READ_BYTES};

pub(super) const PAGE_ROWS: usize = 128;
pub(super) const MAX_PREVIEW: usize = MAX_READ_BYTES as usize;

/// A rejected replacement is not evidence that the existing tree is unusable.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ReadScope {
    Picker,
    Remote,
    Connect,
    Transfer,
    Current,
}

impl ReadScope {
    pub(super) fn cancel_notice(self) -> Option<&'static str> {
        match self {
            Self::Transfer => Some("files-copy-cancelled"),
            Self::Connect => Some("files-remote-connect-cancelled"),
            Self::Remote | Self::Picker | Self::Current => None,
        }
    }

    pub(super) fn invalidates_tree(self, error: Error) -> bool {
        self == Self::Current && error == Error::PermissionDenied
    }
}

#[derive(Clone)]
pub(super) struct Document {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) size: Option<u64>,
}

pub(super) struct Page {
    pub(super) documents: Vec<Document>,
    pub(super) next: Option<i32>,
}

impl Page {
    /// Never transfer a selection by row number or by display name after a refresh.
    pub(super) fn refreshed_selection(&self, selected: &Document) -> Option<usize> {
        // Folder::append discards duplicate IDs. Even a duplicate *before*
        // the selected row could otherwise shift this index onto a different file.
        let mut seen = HashSet::new();
        if self.documents.iter().any(|doc| !seen.insert(&doc.id)) {
            return None;
        }
        self.documents.iter().position(|document| {
            document.id == selected.id && document.directory == selected.directory
        })
    }

    pub(super) fn decode(offset: i32, fields: &[String]) -> Result<Self, Error> {
        let (next, rows) = fields.split_first().ok_or(Error::Unavailable)?;
        let (rows, remainder) = rows.as_chunks::<4>();
        if !remainder.is_empty() || rows.len() > PAGE_ROWS {
            return Err(Error::Unavailable);
        }
        let next = match next.parse::<i32>() {
            Ok(-1) => None,
            Ok(next) if next > offset && next - offset <= PAGE_ROWS as i32 => Some(next),
            _ => return Err(Error::Unavailable),
        };
        let documents = rows
            .iter()
            .filter_map(|[id, name, kind, size]| {
                if id.is_empty() || id.len() > 4096 || name.is_empty() || name.len() > 4096 {
                    return None;
                }
                let directory = kind == "vnd.android.document/directory";
                Some(Document {
                    id: id.clone(),
                    name: name
                        .chars()
                        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
                        .collect(),
                    directory,
                    size: if directory { None } else { size.parse().ok() },
                })
            })
            .collect();
        Ok(Self { documents, next })
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum PreviewError {
    TooLarge,
    NotText,
}

pub(super) fn preview_text(bytes: Vec<u8>) -> Result<String, PreviewError> {
    if bytes.len() > MAX_PREVIEW {
        return Err(PreviewError::TooLarge);
    }
    let text = String::from_utf8(bytes).map_err(|_| PreviewError::NotText)?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(PreviewError::NotText);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn provider_ids_stay_opaque_when_display_names_collide() {
        let page = Page::decode(
            0,
            &response(&[
                "128",
                "drive:a/path",
                "same",
                "vnd.android.document/directory",
                "9",
                "drive:b/path",
                "same",
                "text/plain",
                "15",
            ]),
        )
        .unwrap();
        assert_eq!(page.next, Some(128));
        let [directory, file] = page.documents.as_slice() else {
            panic!("missing rows")
        };
        assert_eq!(directory.name, file.name);
        assert_ne!(directory.id, file.id);
        assert!(directory.directory && !file.directory);
        assert_eq!(directory.size, None);
        assert_eq!(file.size, Some(15));
    }

    #[test]
    fn remote_denials_do_not_discard_local_access_and_cancelling_reads_is_quiet() {
        for scope in [ReadScope::Remote, ReadScope::Connect, ReadScope::Transfer] {
            assert!(!scope.invalidates_tree(Error::PermissionDenied));
        }
        assert_eq!(ReadScope::Remote.cancel_notice(), None);
        assert_eq!(
            ReadScope::Connect.cancel_notice(),
            Some("files-remote-connect-cancelled")
        );
        assert_eq!(
            ReadScope::Transfer.cancel_notice(),
            Some("files-copy-cancelled")
        );
    }

    #[test]
    fn grant_loss_is_scoped_to_the_active_tree() {
        assert!(ReadScope::Current.invalidates_tree(Error::PermissionDenied));
        assert!(!ReadScope::Picker.invalidates_tree(Error::PermissionDenied));
        for error in [Error::Cancelled, Error::NotFound, Error::DeadlineExceeded] {
            assert!(!ReadScope::Current.invalidates_tree(error));
        }
    }

    #[test]
    fn refresh_restores_only_an_unambiguous_document_identity() {
        let mut page = Page::decode(
            0,
            &response(&[
                "-1",
                "a",
                "same",
                "text/plain",
                "1",
                "b",
                "same",
                "text/plain",
                "2",
            ]),
        )
        .unwrap();
        let selected = page.documents[0].clone();
        page.documents.swap(0, 1);
        page.documents[1].name = "renamed".to_owned();
        assert_eq!(page.refreshed_selection(&selected), Some(1));
        page.documents.insert(0, page.documents[0].clone());
        assert_eq!(page.refreshed_selection(&selected), None);
        page.documents.remove(0);
        page.documents.push(selected.clone());
        assert_eq!(page.refreshed_selection(&selected), None);
        page.documents.pop();
        page.documents[1].directory = true;
        assert_eq!(page.refreshed_selection(&selected), None);
        page.documents.pop();
        assert_eq!(page.refreshed_selection(&selected), None);
    }

    #[test]
    fn paging_requires_a_bounded_forward_offset() {
        let eof = Page::decode(128, &response(&["-1"])).unwrap();
        assert_eq!(eof.next, None);
        assert!(eof.documents.is_empty());
        for next in ["0", "128", "257", "2147483647"] {
            assert!(Page::decode(128, &response(&[next])).is_err());
        }
        assert!(Page::decode(0, &response(&["-1", "missing columns"])).is_err());
    }

    #[test]
    fn preview_accepts_bounded_utf8_and_rejects_binary_data() {
        let text = "文本\r\nmore\t";
        assert_eq!(preview_text(text.as_bytes().to_vec()).as_deref(), Ok(text));
        assert_eq!(
            preview_text(vec![b'x'; MAX_PREVIEW]).unwrap().len(),
            MAX_PREVIEW
        );
        assert_eq!(
            preview_text(vec![b'x'; MAX_PREVIEW + 1]),
            Err(PreviewError::TooLarge)
        );
        assert_eq!(preview_text(vec![0]), Err(PreviewError::NotText));
        assert_eq!(preview_text(vec![0xff]), Err(PreviewError::NotText));
    }
}
