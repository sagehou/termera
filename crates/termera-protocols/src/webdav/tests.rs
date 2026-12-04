// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::Write;

use termera_domain::{TenantId, UserId, files::FileName};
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
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .unwrap()
        .unwrap();
    let mut stream = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    if let Some(length) = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
    {
        let mut body = vec![0; length.parse().unwrap()];
        stream.read_exact(&mut body).await.unwrap();
    }
    (stream.into_inner(), headers)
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
