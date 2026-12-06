// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::Write;

use termera_domain::{
    TenantId, UserId,
    files::{FileName, FileReader},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use super::*;

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(user: u128) -> RequestContext<'static> {
    RequestContext::new(
        owner(user),
        Instant::now() + Duration::from_secs(5),
        &|| false,
    )
}

fn file_path() -> FilePath {
    FilePath::default().join(FileName::new("sample #1.txt").unwrap())
}

fn provider(server: &TcpListener, stop: &CancellationToken) -> WebDavFiles {
    let url = format!("http://{}/files%20home/", server.local_addr().unwrap());
    WebDavFiles::new(owner(1), &url, None, stop).unwrap()
}

async fn accept(server: &TcpListener) -> (TcpStream, String) {
    let (stream, headers, _) = accept_body(server).await;
    (stream, headers)
}

async fn accept_body(server: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .unwrap()
        .unwrap();
    let mut stream = BufReader::new(stream);
    let mut headers = String::new();
    let mut length = None;
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let line = line.to_ascii_lowercase();
        if let Some(value) = line.strip_prefix("content-length: ") {
            length = Some(value.trim().parse().unwrap());
        }
        headers.push_str(&line);
    }
    let mut body = Vec::new();
    if let Some(length) = length {
        body.resize(length, 0);
        stream.read_exact(&mut body).await.unwrap();
    }
    (stream.into_inner(), headers, body)
}

async fn reply(stream: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len(),
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn listing_fixture(body: String) -> (WebDavFiles, JoinHandle<()>) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers) = accept(&server).await;
        assert!(headers.starts_with("propfind /files%20home/ http/1.1\r\n"));
        assert!(headers.contains("depth: 1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &body,
        )
        .await;
    });
    (files, fixture)
}

#[tokio::test]
async fn list_paginates_scoped_resources_and_keeps_file_metadata() {
    let mut body = String::from(
        r#"<D:multistatus xmlns:D="DAV:">
          <D:response><D:href>/files%20home/</D:href><D:propstat><D:prop>
            <D:resourcetype><D:collection/></D:resourcetype>
          </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>
          <D:response><D:href>/files%20home/sub%20dir/</D:href><D:propstat><D:prop>
            <D:resourcetype><D:collection/></D:resourcetype>
          </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#,
    );
    for index in 0..PAGE_ENTRIES {
        write!(
            body,
            "<D:response><D:href>/files%20home/file-{index}</D:href><D:propstat><D:prop>\
             <D:resourcetype/><D:getcontentlength>{index}</D:getcontentlength></D:prop>\
             <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        )
        .unwrap();
    }
    body.push_str("</D:multistatus>");
    let (files, fixture) = listing_fixture(body).await;
    let mut directory = files
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    fixture.await.unwrap();
    assert_eq!(directory.next_page(request(2)).await, Err(Error::NotFound));
    let first = directory.next_page(request(1)).await.unwrap();
    assert_eq!(first.entries.len(), PAGE_ENTRIES);
    assert!(first.has_more);
    assert_eq!(first.entries[0].name.as_os_str(), "sub dir");
    assert_eq!(first.entries[0].kind, FileKind::Directory);
    let second = directory.next_page(request(1)).await.unwrap();
    assert_eq!(second.entries.len(), 1);
    assert_eq!(second.entries[0].kind, FileKind::File);
    assert_eq!(second.entries[0].size, Some((PAGE_ENTRIES - 1) as u64));
    assert!(!second.has_more);
}

#[tokio::test]
async fn rejects_an_out_of_scope_listing() {
    let body = r#"<multistatus xmlns="DAV:"><response><href>/other/report.txt</href>
      <propstat><prop><resourcetype/></prop><status>HTTP/1.1 200 OK</status></propstat>
      </response></multistatus>"#;
    let (files, fixture) = listing_fixture(body.to_owned()).await;
    assert!(matches!(
        files.open_directory(request(1), &FilePath::default()).await,
        Err(Error::Unavailable)
    ));
    fixture.await.unwrap();
}

#[tokio::test]
async fn validates_range_responses_and_eof() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let cases = [
            (
                "2-4",
                "206 Partial Content",
                "Content-Range: bytes 2-4/5\r\n",
                "cde",
            ),
            (
                "5-7",
                "416 Range Not Satisfiable",
                "Content-Range: bytes */5\r\n",
                "",
            ),
            (
                "2-4",
                "206 Partial Content",
                "Content-Range: bytes 1-3/5\r\n",
                "bcd",
            ),
            (
                "2-4",
                "206 Partial Content",
                "Content-Range: bytes 2-4/5\r\n",
                "cd",
            ),
            (
                "2-4",
                "416 Range Not Satisfiable",
                "Content-Range: bytes */5\r\n",
                "",
            ),
            ("2-4", "200 OK", "", "abcde"),
        ];
        for (range, status, extra, body) in cases {
            let (mut stream, headers) = accept(&server).await;
            assert!(headers.starts_with("get /files%20home/sample%20%231.txt http/1.1\r\n"));
            assert!(headers.contains(&format!("range: bytes={range}\r\n")));
            assert!(headers.contains("accept-encoding: identity\r\n"));
            reply(&mut stream, status, extra, body).await;
        }
    });
    let path = file_path();
    let limit = NonZeroU32::new(3).unwrap();
    assert_eq!(
        files.read_range(request(1), &path, 2, limit).await.unwrap(),
        b"cde"
    );
    assert!(
        files
            .read_range(request(1), &path, 5, limit)
            .await
            .unwrap()
            .is_empty()
    );
    for expected in [
        Error::Unavailable,
        Error::Unavailable,
        Error::Unavailable,
        Error::Unsupported,
    ] {
        assert_eq!(
            files.read_range(request(1), &path, 2, limit).await,
            Err(expected)
        );
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn shutdown_releases_a_request_waiting_for_the_server() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stop = CancellationToken::new();
    let files = provider(&server, &stop);
    let path = file_path();
    let _connection = tokio::join!(
        async {
            assert_eq!(
                files
                    .read_range(request(1), &path, 0, NonZeroU32::MIN)
                    .await,
                Err(Error::Cancelled)
            );
        },
        async {
            let (stream, _) = accept(&server).await;
            stop.cancel();
            stream
        },
    );
}

#[tokio::test]
async fn rejects_redirects_outside_the_collection() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    tokio::join!(
        async {
            assert_eq!(
                files
                    .read_range(request(1), &file_path(), 0, NonZeroU32::MIN)
                    .await,
                Err(Error::Unavailable)
            );
        },
        async {
            let (mut stream, _) = accept(&server).await;
            reply(
                &mut stream,
                "302 Found",
                "Location: /private/data.txt\r\n",
                "",
            )
            .await;
            assert!(
                tokio::time::timeout(Duration::from_millis(200), server.accept())
                    .await
                    .is_err()
            );
        },
    );
}

#[test]
fn credentials_require_https_and_cannot_be_embedded_in_the_url() {
    let stop = CancellationToken::new();
    let credentials = WebDavCredentials::new(
        "test-user".to_owned(),
        SecretBytes::new(b"test-password".to_vec()).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        WebDavFiles::new(
            owner(1),
            "http://dav.example/files/",
            Some(credentials),
            &stop
        ),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        WebDavFiles::new(
            owner(1),
            "https://test-user@dav.example/files/",
            None,
            &stop
        ),
        Err(Error::InvalidInput)
    ));
}

fn metadata_body(
    href: &str,
    collection: bool,
    etag: Option<&str>,
    content_type: Option<&str>,
) -> String {
    let resource = if collection { "<D:collection/>" } else { "" };
    let etag = etag.map_or_else(String::new, |value| {
        format!("<D:getetag>{value}</D:getetag>")
    });
    let content_type = content_type.map_or_else(String::new, |value| {
        format!("<D:getcontenttype>{value}</D:getcontenttype>")
    });
    format!(
        r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>{href}</D:href>
        <D:propstat><D:prop><D:resourcetype>{resource}</D:resourcetype>{etag}{content_type}</D:prop>
        <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
    )
}

fn listing_body(href: &str, entries: &[&str]) -> String {
    let mut body = format!(
        r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>{href}</D:href>
        <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
        <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#
    );
    for entry in entries {
        write!(
            body,
            "<D:response><D:href>{entry}</D:href><D:propstat><D:prop><D:resourcetype/></D:prop>\
             <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        )
        .unwrap();
    }
    body.push_str("</D:multistatus>");
    body
}

fn request_target(headers: &str) -> String {
    headers
        .split_whitespace()
        .nth(1)
        .expect("request line")
        .to_owned()
}

struct MemorySource {
    data: Vec<u8>,
    cancel_on_read: Option<CancellationToken>,
}

impl FileReader for MemorySource {
    fn size(&self) -> Option<u64> {
        Some(self.data.len() as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if let Some(cancel) = &self.cancel_on_read {
                cancel.cancel();
                return Err(Error::Cancelled);
            }
            let start = usize::try_from(offset).map_err(|_| Error::InvalidInput)?;
            let end = start
                .saturating_add(limit.get() as usize)
                .min(self.data.len());
            Ok(self.data.get(start..end).unwrap_or_default().to_vec())
        })
    }
}

struct OversizedSource;

impl FileReader for OversizedSource {
    fn size(&self) -> Option<u64> {
        Some(super::changes::MAX_UPLOAD_BYTES + 1)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        _: u64,
        _: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async { Err(Error::Internal) })
    }
}

#[tokio::test]
async fn creates_and_removes_an_empty_collection_with_conditions() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("mkcol /files%20home/new%20dir/ http/1.1\r\n"));
        assert!(headers.contains("if-none-match: *\r\n"));
        reply(&mut stream, "201 Created", "", "").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/new%20dir http/1.1\r\n"));
        assert!(headers.contains("depth: 0\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/new%20dir/", true, Some("\"d1\""), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/new%20dir/ http/1.1\r\n"));
        assert!(headers.contains("depth: 1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &listing_body("/files%20home/new%20dir/", &[]),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("delete /files%20home/new%20dir/ http/1.1\r\n"));
        assert!(headers.contains("if-match: \"d1\"\r\n"));
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let directory = FilePath::default().join(FileName::new("new dir").unwrap());
    files
        .create_directory(request(1), &directory)
        .await
        .unwrap();
    files
        .remove_directory(request(1), &directory)
        .await
        .unwrap();
    fixture.await.unwrap();
}

#[tokio::test]
async fn create_directory_maps_an_existing_entry_to_a_conflict() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("mkcol /files%20home/new%20dir/ http/1.1\r\n"));
        assert!(headers.contains("if-none-match: *\r\n"));
        reply(&mut stream, "405 Method Not Allowed", "", "").await;
    });
    let directory = FilePath::default().join(FileName::new("new dir").unwrap());
    assert_eq!(
        files.create_directory(request(1), &directory).await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn remove_file_refuses_a_collection() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/new%20dir http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/new%20dir/", true, Some("\"d1\""), None),
        )
        .await;
    });
    let directory = FilePath::default().join(FileName::new("new dir").unwrap());
    assert_eq!(
        files.remove_file(request(1), &directory).await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn remove_file_reports_a_missing_entry() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/sample%20%231.txt http/1.1\r\n"));
        reply(&mut stream, "404 Not Found", "", "").await;
    });
    assert_eq!(
        files.remove_file(request(1), &file_path()).await,
        Err(Error::NotFound)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn remove_directory_refuses_a_non_empty_collection() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/new%20dir http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/new%20dir/", true, Some("\"d1\""), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/new%20dir/ http/1.1\r\n"));
        assert!(headers.contains("depth: 1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &listing_body(
                "/files%20home/new%20dir/",
                &["/files%20home/new%20dir/file"],
            ),
        )
        .await;
    });
    let directory = FilePath::default().join(FileName::new("new dir").unwrap());
    assert_eq!(
        files.remove_directory(request(1), &directory).await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn uploads_publish_only_vacant_destinations() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let authority = server.local_addr().unwrap();
        let (mut stream, headers, body) = accept_body(&server).await;
        let staged = request_target(&headers);
        assert!(staged.starts_with("/files%20home/.termera-upload-"));
        assert!(headers.contains("if-none-match: *\r\n"));
        assert!(headers.contains("content-type: application/octet-stream\r\n"));
        assert_eq!(body, b"contents");
        reply(&mut stream, "201 Created", "", "").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with(&format!("move {staged} http/1.1\r\n")));
        assert!(headers.contains(&format!(
            "destination: http://{authority}/files%20home/published.txt\r\n"
        )));
        assert!(headers.contains("overwrite: f\r\n"));
        reply(&mut stream, "201 Created", "", "").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        let second = request_target(&headers);
        assert!(second.starts_with("/files%20home/.termera-upload-"));
        assert_ne!(second, staged);
        reply(&mut stream, "201 Created", "", "").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with(&format!("move {second} http/1.1\r\n")));
        reply(&mut stream, "412 Precondition Failed", "", "").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with(&format!("delete {second} http/1.1\r\n")));
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let destination = FilePath::default().join(FileName::new("published.txt").unwrap());
    let cancel = CancellationToken::new();
    let (progress, received) = tokio::sync::watch::channel(0);
    let mut source = MemorySource {
        data: b"contents".to_vec(),
        cancel_on_read: None,
    };
    assert_eq!(
        files
            .upload_new_file(request(1), &destination, &mut source, &cancel, progress)
            .await,
        Ok(8)
    );
    assert_eq!(*received.borrow(), 8);

    let (progress, _) = tokio::sync::watch::channel(0);
    let mut source = MemorySource {
        data: b"contents".to_vec(),
        cancel_on_read: None,
    };
    assert_eq!(
        files
            .upload_new_file(request(1), &destination, &mut source, &cancel, progress)
            .await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn upload_cancellation_discards_the_staging_entry() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("delete /files%20home/.termera-upload-"));
        reply(&mut stream, "404 Not Found", "", "").await;
    });
    let destination = FilePath::default().join(FileName::new("cancelled.txt").unwrap());
    let cancel = CancellationToken::new();
    let (progress, received) = tokio::sync::watch::channel(0);
    let mut source = MemorySource {
        data: b"contents".to_vec(),
        cancel_on_read: Some(cancel.clone()),
    };
    assert_eq!(
        files
            .upload_new_file(request(1), &destination, &mut source, &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(*received.borrow(), 0);
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_uploads_above_the_provider_limit() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let destination = FilePath::default().join(FileName::new("large.bin").unwrap());
    let cancel = CancellationToken::new();
    let (progress, _) = tokio::sync::watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(
                request(1),
                &destination,
                &mut OversizedSource,
                &cancel,
                progress
            )
            .await,
        Err(Error::ResourceExhausted)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn replaces_a_file_with_if_match_and_keeps_the_media_type() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/notes.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body(
                "/files%20home/notes.txt",
                false,
                Some("\"v1\""),
                Some("text/plain; charset=utf-8"),
            ),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("get /files%20home/notes.txt http/1.1\r\n"));
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        reply(&mut stream, "200 OK", "", "old").await;

        let (mut stream, headers, body) = accept_body(&server).await;
        assert!(headers.starts_with("put /files%20home/notes.txt http/1.1\r\n"));
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        assert!(headers.contains("content-type: text/plain; charset=utf-8\r\n"));
        assert_eq!(body, b"new");
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    files
        .replace_small_file(request(1), &path, b"old", b"new", &CancellationToken::new())
        .await
        .unwrap();
    fixture.await.unwrap();
}

#[tokio::test]
async fn replace_conflicts_when_the_snapshot_changed() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/notes.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/notes.txt", false, Some("\"v1\""), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("get /files%20home/notes.txt http/1.1\r\n"));
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        reply(&mut stream, "200 OK", "", "changed").await;
    });
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    assert_eq!(
        files
            .replace_small_file(request(1), &path, b"old", b"new", &CancellationToken::new())
            .await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn replace_quotes_an_unquoted_server_etag() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/notes.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/notes.txt", false, Some("v1"), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("get /files%20home/notes.txt http/1.1\r\n"));
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        reply(&mut stream, "200 OK", "", "old").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("put /files%20home/notes.txt http/1.1\r\n"));
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    files
        .replace_small_file(request(1), &path, b"old", b"new", &CancellationToken::new())
        .await
        .unwrap();
    fixture.await.unwrap();
}

#[tokio::test]
async fn replace_requires_a_strong_etag() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/notes.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/notes.txt", false, Some("W/\"v1\""), None),
        )
        .await;
    });
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    assert_eq!(
        files
            .replace_small_file(request(1), &path, b"old", b"new", &CancellationToken::new())
            .await,
        Err(Error::Unsupported)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn replace_uses_the_default_media_type_when_absent() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/notes.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/notes.txt", false, Some("\"v1\""), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.contains("if-match: \"v1\"\r\n"));
        reply(&mut stream, "200 OK", "", "old").await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.contains("content-type: application/octet-stream\r\n"));
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    files
        .replace_small_file(request(1), &path, b"old", b"new", &CancellationToken::new())
        .await
        .unwrap();
    fixture.await.unwrap();
}

#[tokio::test]
async fn replace_rejects_inputs_above_the_read_limit() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let path = FilePath::default().join(FileName::new("notes.txt").unwrap());
    let oversized = vec![0; MAX_READ_BYTES as usize + 1];
    assert_eq!(
        files
            .replace_small_file(
                request(1),
                &path,
                b"old",
                &oversized,
                &CancellationToken::new()
            )
            .await,
        Err(Error::InvalidInput)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn follows_only_the_exact_collection_redirect() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/archive http/1.1\r\n"));
        reply(
            &mut stream,
            "301 Moved Permanently",
            "Location: /files%20home/archive/\r\n",
            "",
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/archive/ http/1.1\r\n"));
        assert!(headers.contains("depth: 0\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &metadata_body("/files%20home/archive/", true, Some("\"d1\""), None),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/archive/ http/1.1\r\n"));
        assert!(headers.contains("depth: 1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Type: application/xml\r\n",
            &listing_body("/files%20home/archive/", &[]),
        )
        .await;

        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("delete /files%20home/archive/ http/1.1\r\n"));
        assert!(headers.contains("if-match: \"d1\"\r\n"));
        reply(&mut stream, "204 No Content", "", "").await;
    });
    let directory = FilePath::default().join(FileName::new("archive").unwrap());
    files
        .remove_directory(request(1), &directory)
        .await
        .unwrap();
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_redirects_to_another_origin() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/archive http/1.1\r\n"));
        reply(
            &mut stream,
            "301 Moved Permanently",
            "Location: http://evil.example/archive/\r\n",
            "",
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.accept())
                .await
                .is_err()
        );
    });
    let directory = FilePath::default().join(FileName::new("archive").unwrap());
    assert_eq!(
        files.remove_directory(request(1), &directory).await,
        Err(Error::Unavailable)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_encoded_metadata_bodies() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, headers, _) = accept_body(&server).await;
        assert!(headers.starts_with("propfind /files%20home/sample%20%231.txt http/1.1\r\n"));
        reply(
            &mut stream,
            "207 Multi-Status",
            "Content-Encoding: gzip\r\nContent-Type: application/xml\r\n",
            &metadata_body(
                "/files%20home/sample%20%231.txt",
                false,
                Some("\"v1\""),
                None,
            ),
        )
        .await;
    });
    assert_eq!(
        files.remove_file(request(1), &file_path()).await,
        Err(Error::Unsupported)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_a_pending_mutation() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stop = CancellationToken::new();
    let files = provider(&server, &stop);
    let path = file_path();
    tokio::join!(
        async {
            assert_eq!(
                files.remove_file(request(1), &path).await,
                Err(Error::Cancelled)
            );
        },
        async {
            let (_stream, headers, _) = accept_body(&server).await;
            assert!(headers.starts_with("propfind "));
            stop.cancel();
        },
    );
}
