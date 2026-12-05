// SPDX-License-Identifier: GPL-3.0-only

//! Read-only parser for WebDAV `PROPFIND` multistatus responses.
//!
//! Elements are matched by expanded name, so any prefix bound to `DAV:` and a
//! default `DAV:` namespace both work. Only direct children of the expected
//! parents are inspected; nested XML inside dead properties cannot add records
//! or metadata.
//!
//! Returned `href` values are not resolved, percent-decoded, or otherwise
//! normalized. Only surrounding XML whitespace is removed. URL and path
//! validation belongs to the caller.
//!
//! Failed propstats are skipped, including malformed property values. A
//! response without a successful propstat still yields a record whose
//! `directory` is `false` and `size` is `None`. An optional `getetag` or
//! `getcontenttype` that cannot be sent back safely is omitted instead of
//! failing the whole response.
//!
//! Malformed XML, a non-`DAV:multistatus` root, document type declarations with
//! entities, and missing, duplicate, or empty `href` values are rejected with
//! [`Error::Unavailable`]. Resource bounds are reported as
//! [`Error::ResourceExhausted`].

use roxmltree::{Document, Node, ParsingOptions};
use termera_domain::Error;

const DAV_NAMESPACE: &str = "DAV:";

/// Largest response body accepted by [`parse`].
pub(super) const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Largest single `href` accepted by [`parse`].
pub(super) const MAX_HREF_BYTES: usize = 8 * 1024;
/// Largest `getetag` value accepted by [`parse`].
pub(super) const MAX_ETAG_BYTES: usize = 512;
/// Largest `getcontenttype` value accepted by [`parse`].
pub(super) const MAX_CONTENT_TYPE_BYTES: usize = 255;
/// Largest XML node count handed to the parser.
const MAX_NODES: u32 = 200_000;

/// One response entry from a multistatus body.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Record {
    pub(super) href: String,
    pub(super) directory: bool,
    pub(super) size: Option<u64>,
    pub(super) etag: Option<String>,
    pub(super) content_type: Option<String>,
}

pub(super) fn parse(body: &[u8]) -> Result<Vec<Record>, Error> {
    if body.len() > MAX_BODY_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let body = std::str::from_utf8(body).map_err(|_| Error::Unavailable)?;
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        entity_resolver: None,
    };
    let document = Document::parse_with_options(body, options).map_err(xml_error)?;
    let root = document
        .root()
        .first_element_child()
        .ok_or(Error::Unavailable)?;
    if !is_dav(root, "multistatus") {
        return Err(Error::Unavailable);
    }

    let mut records = Vec::new();
    for response in root.children().filter(Node::is_element) {
        if is_dav(response, "response") {
            records.push(parse_response(response)?);
        }
    }
    Ok(records)
}

fn xml_error(error: roxmltree::Error) -> Error {
    match error {
        roxmltree::Error::NodesLimitReached
        | roxmltree::Error::AttributesLimitReached
        | roxmltree::Error::NamespacesLimitReached => Error::ResourceExhausted,
        _ => Error::Unavailable,
    }
}

fn parse_response(response: Node<'_, '_>) -> Result<Record, Error> {
    let mut href = None;
    for child in response.children().filter(Node::is_element) {
        if !is_dav(child, "href") {
            continue;
        }
        if href.is_some() {
            return Err(Error::Unavailable);
        }
        href = Some(parse_href(child)?);
    }
    let href = href.ok_or(Error::Unavailable)?;

    let mut directory = false;
    let mut size = None;
    let mut etag = None;
    let mut content_type = None;
    for propstat in response.children().filter(Node::is_element) {
        if !is_dav(propstat, "propstat") || !propstat_succeeded(propstat) {
            continue;
        }
        for prop in propstat.children().filter(Node::is_element) {
            if !is_dav(prop, "prop") {
                continue;
            }
            for value in prop.children().filter(Node::is_element) {
                if is_dav(value, "resourcetype") {
                    directory |= is_collection(value);
                } else if is_dav(value, "getcontentlength") && size.is_none() {
                    size = Some(parse_size(value)?);
                } else if is_dav(value, "getetag") && etag.is_none() {
                    etag = parse_property(value, MAX_ETAG_BYTES)?;
                } else if is_dav(value, "getcontenttype") && content_type.is_none() {
                    content_type = parse_property(value, MAX_CONTENT_TYPE_BYTES)?;
                }
            }
        }
    }

    Ok(Record {
        href,
        directory,
        size,
        etag,
        content_type,
    })
}

/// A propstat without a valid HTTP status line cannot be trusted, so its
/// properties are ignored just like explicit failures.
fn propstat_succeeded(propstat: Node<'_, '_>) -> bool {
    let Some(status) = propstat.children().find(|child| is_dav(*child, "status")) else {
        return false;
    };
    text_content(status).is_ok_and(|status| success_status(&status))
}

fn success_status(status: &str) -> bool {
    let mut parts = status.split_ascii_whitespace();
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else {
        return false;
    };
    version.starts_with("HTTP/")
        && code.len() == 3
        && code.starts_with('2')
        && code.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_collection(resourcetype: Node<'_, '_>) -> bool {
    resourcetype
        .children()
        .any(|child| is_dav(child, "collection"))
}

fn parse_href(node: Node<'_, '_>) -> Result<String, Error> {
    let value = text_content(node)?;
    let value = value.trim_matches(is_xml_whitespace);
    if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(Error::Unavailable);
    }
    if value.len() > MAX_HREF_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok(value.to_owned())
}

fn parse_size(node: Node<'_, '_>) -> Result<u64, Error> {
    let value = text_content(node)?;
    let value = value.trim_matches(is_xml_whitespace);
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::Unavailable);
    }
    value.parse().map_err(|_| Error::Unavailable)
}

/// Read a header-like property that is later sent back in a conditional request.
///
/// Only visible ASCII and space are accepted so a value cannot inject a header
/// or a control character into an outgoing request. An empty or malformed value
/// is treated as absent instead of failing the whole response, because these
/// properties are optional metadata. An oversized value still counts against
/// the parser bound and is reported as [`Error::ResourceExhausted`].
fn parse_property(node: Node<'_, '_>, maximum: usize) -> Result<Option<String>, Error> {
    let value = text_content(node)?;
    let value = value.trim_matches(is_xml_whitespace);
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > maximum {
        return Err(Error::ResourceExhausted);
    }
    if !value
        .bytes()
        .all(|byte| byte == b' ' || (0x21..=0x7e).contains(&byte))
    {
        return Ok(None);
    }
    Ok(Some(value.to_owned()))
}

fn text_content(node: Node<'_, '_>) -> Result<String, Error> {
    let mut text = String::new();
    for child in node.children() {
        if child.is_text() {
            text.push_str(child.text().unwrap_or_default());
        } else if !child.is_comment() {
            return Err(Error::Unavailable);
        }
    }
    Ok(text)
}

fn is_dav(node: Node<'_, '_>, name: &str) -> bool {
    node.has_tag_name((DAV_NAMESPACE, name))
}

fn is_xml_whitespace(value: char) -> bool {
    matches!(value, ' ' | '\t' | '\r' | '\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefixed_dav_elements() {
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype><D:collection/></D:resourcetype>
        <D:getcontentlength>0</D:getcontentlength>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/report%20final.txt</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>1234</D:getcontentlength>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![
                Record {
                    href: "/dav/".to_owned(),
                    directory: true,
                    size: Some(0),
                    etag: None,
                    content_type: None,
                },
                Record {
                    href: "/dav/report%20final.txt".to_owned(),
                    directory: false,
                    size: Some(1234),
                    etag: None,
                    content_type: None,
                },
            ])
        );
    }

    #[test]
    fn accepts_default_and_rebound_dav_namespaces() {
        let body = r#"<multistatus xmlns="DAV:">
  <response xmlns:x="DAV:">
    <href>/share/</href>
    <x:propstat>
      <x:prop>
        <x:resourcetype><x:collection/></x:resourcetype>
      </x:prop>
      <x:status>HTTP/2 200</x:status>
    </x:propstat>
  </response>
</multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![Record {
                href: "/share/".to_owned(),
                directory: true,
                size: None,
                etag: None,
                content_type: None,
            }])
        );
    }

    #[test]
    fn reads_properties_only_from_successful_propstats() {
        let body = r#"<D:multistatus xmlns:D="DAV:" xmlns:X="urn:example:prop">
  <D:response>
    <D:href>/dav/notes.txt</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype><D:collection/></D:resourcetype>
        <D:getcontentlength>invalid</D:getcontentlength>
      </D:prop>
      <D:status>HTTP/1.1 404 Not Found</D:status>
    </D:propstat>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>17</D:getcontentlength>
        <X:resourcetype><X:collection/></X:resourcetype>
        <X:getcontentlength>999</X:getcontentlength>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/subdir/</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype><D:collection/></D:resourcetype>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
    <D:propstat>
      <D:prop>
        <D:getcontentlength>999</D:getcontentlength>
      </D:prop>
      <D:status>HTTP/1.1 403 Forbidden</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![
                Record {
                    href: "/dav/notes.txt".to_owned(),
                    directory: false,
                    size: Some(17),
                    etag: None,
                    content_type: None,
                },
                Record {
                    href: "/dav/subdir/".to_owned(),
                    directory: true,
                    size: None,
                    etag: None,
                    content_type: None,
                },
            ])
        );
    }

    #[test]
    fn ignores_nested_dav_lookalikes_in_dead_properties() {
        let body = r#"<D:multistatus xmlns:D="DAV:" xmlns:X="urn:example:prop">
  <D:response>
    <D:href>/dav/file</D:href>
    <D:propstat>
      <D:prop>
        <D:getcontentlength>5</D:getcontentlength>
        <X:dead>
          <D:resourcetype><D:collection/></D:resourcetype>
          <D:getcontentlength>9</D:getcontentlength>
        </X:dead>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![Record {
                href: "/dav/file".to_owned(),
                directory: false,
                size: Some(5),
                etag: None,
                content_type: None,
            }])
        );
    }

    #[test]
    fn accepts_an_empty_multistatus() {
        assert_eq!(parse(br#"<D:multistatus xmlns:D="DAV:"/>"#), Ok(vec![]));
    }

    #[test]
    fn returns_hrefs_without_resolving_or_decoding_them() {
        let body = r#"<D:multistatus xmlns:D="DAV:">
  <D:response><D:href> ../share/a%2Fb/ </D:href></D:response>
  <D:response><D:href>/dav/space%20name</D:href></D:response>
</D:multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![
                Record {
                    href: "../share/a%2Fb/".to_owned(),
                    directory: false,
                    size: None,
                    etag: None,
                    content_type: None,
                },
                Record {
                    href: "/dav/space%20name".to_owned(),
                    directory: false,
                    size: None,
                    etag: None,
                    content_type: None,
                },
            ])
        );
    }

    #[test]
    fn rejects_dtds() {
        let body = br#"<!DOCTYPE D:multistatus [
<!ENTITY payload "expanded">
]>
<D:multistatus xmlns:D="DAV:">
  <D:response><D:href>/dav/&payload;</D:href></D:response>
</D:multistatus>"#;

        assert_eq!(parse(body), Err(Error::Unavailable));
    }

    #[test]
    fn rejects_invalid_content_lengths() {
        for length in ["", " ", "-1", "+1", "1.5", "12x", "18446744073709551616"] {
            let body = format!(
                r#"<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/file</D:href>
    <D:propstat>
      <D:prop><D:getcontentlength>{length}</D:getcontentlength></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#
            );
            assert_eq!(
                parse(body.as_bytes()),
                Err(Error::Unavailable),
                "length {length:?}"
            );
        }
    }

    #[test]
    fn reads_etag_and_content_type_from_successful_propstats() {
        let body = r#"<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/notes.txt</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getetag> "v1" </D:getetag>
        <D:getcontenttype>text/plain; charset=utf-8</D:getcontenttype>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

        assert_eq!(
            parse(body.as_bytes()),
            Ok(vec![Record {
                href: "/dav/notes.txt".to_owned(),
                directory: false,
                size: None,
                etag: Some("\"v1\"".to_owned()),
                content_type: Some("text/plain; charset=utf-8".to_owned()),
            }])
        );
        for (value, expected_etag, expected_type) in [
            ("<D:getetag>\"a&#13;b\"</D:getetag>", None, None),
            ("<D:getcontenttype></D:getcontenttype>", None, None),
            (
                "<D:getcontenttype>text/plain</D:getcontenttype>",
                None,
                Some("text/plain".to_owned()),
            ),
        ] {
            let body = format!(
                r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/file</D:href>
                <D:propstat><D:prop>{value}</D:prop>
                <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
            );
            assert_eq!(
                parse(body.as_bytes()),
                Ok(vec![Record {
                    href: "/dav/file".to_owned(),
                    directory: false,
                    size: None,
                    etag: expected_etag,
                    content_type: expected_type,
                }])
            );
        }

        for value in [
            format!("<D:getetag>\"{}\"</D:getetag>", "a".repeat(MAX_ETAG_BYTES)),
            format!(
                "<D:getcontenttype>{}</D:getcontenttype>",
                "a".repeat(MAX_CONTENT_TYPE_BYTES + 1)
            ),
        ] {
            let body = format!(
                r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/file</D:href>
                <D:propstat><D:prop>{value}</D:prop>
                <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
            );
            assert_eq!(parse(body.as_bytes()), Err(Error::ResourceExhausted));
        }
    }

    #[test]
    fn rejects_markup_inside_simple_properties() {
        for body in [
            r#"<D:multistatus xmlns:D="DAV:">
  <D:response><D:href>/dav/<D:injected/>file</D:href></D:response>
</D:multistatus>"#,
            r#"<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/file</D:href>
    <D:propstat>
      <D:prop><D:getcontentlength>1<D:injected/>2</D:getcontentlength></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#,
        ] {
            assert_eq!(parse(body.as_bytes()), Err(Error::Unavailable));
        }
    }

    #[test]
    fn rejects_missing_empty_or_ambiguous_hrefs() {
        for body in [
            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:propstat><D:prop><D:getcontentlength>1</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#,
            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href/></D:response></D:multistatus>"#,
            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>  </D:href></D:response></D:multistatus>"#,
            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/a</D:href><D:href>/b</D:href></D:response></D:multistatus>"#,
        ] {
            assert_eq!(parse(body.as_bytes()), Err(Error::Unavailable));
        }
    }

    #[test]
    fn rejects_malformed_or_foreign_documents() {
        for body in [
            r#"<multistatus xmlns="urn:example"><response><href>/a</href></response></multistatus>"#,
            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/a</D:href></D:multistatus>"#,
            "not xml",
        ] {
            assert_eq!(parse(body.as_bytes()), Err(Error::Unavailable));
        }
        assert_eq!(parse(&[0xff, 0xfe, b'<']), Err(Error::Unavailable));
    }

    #[test]
    fn rejects_oversized_bodies_hrefs_and_node_trees() {
        let oversized = b" ".repeat(MAX_BODY_BYTES + 1);
        assert_eq!(parse(&oversized), Err(Error::ResourceExhausted));

        let body = format!(
            r#"<D:multistatus xmlns:D="DAV:">
  <D:response><D:href>/{}</D:href></D:response>
</D:multistatus>"#,
            "a".repeat(MAX_HREF_BYTES)
        );
        assert_eq!(parse(body.as_bytes()), Err(Error::ResourceExhausted));

        let mut body = String::from(r#"<D:multistatus xmlns:D="DAV:">"#);
        for _ in 0..MAX_NODES {
            body.push_str("<!--x-->");
        }
        body.push_str("</D:multistatus>");
        assert_eq!(parse(body.as_bytes()), Err(Error::ResourceExhausted));
    }
}
