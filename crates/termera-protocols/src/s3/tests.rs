// SPDX-License-Identifier: GPL-3.0-only

use termera_domain::{TenantId, UserId};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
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

fn provider(server: &TcpListener, stop: &CancellationToken) -> S3Files {
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let config = S3Config::loopback(&endpoint, "us-east-1", "fixture-bucket", "/team/").unwrap();
    let credentials = S3Credentials::new(
        owner(1),
        SecretBytes::new(b"fixture-key-id".to_vec()).unwrap(),
        SecretBytes::new(b"fixture-key".to_vec()).unwrap(),
        None,
    )
    .unwrap();
    S3Files::new(config, credentials, stop).unwrap()
}

async fn accept(server: &TcpListener) -> (TcpStream, String, Vec<String>) {
    timeout(Duration::from_secs(5), async {
        let (stream, _) = server.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push(line.trim_end().to_ascii_lowercase());
        }
        (stream.into_inner(), request, headers)
    })
    .await
    .unwrap()
}

async fn respond(stream: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let response = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n{body}");
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn list_response(stream: &mut TcpStream, body: &str) {
    let headers = format!(
        "Content-Type: application/xml\r\nContent-Length: {}\r\n",
        body.len()
    );
    respond(stream, "200 OK", &headers, body).await;
}

#[tokio::test]
async fn paginates_by_prefix_and_continuation_token() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, request, headers) = accept(&server).await;
        assert!(request.starts_with("GET /fixture-bucket?"));
        assert!(request.contains("prefix=team%2F"));
        assert!(request.contains("delimiter=%2F"));
        assert!(request.contains("max-keys=256"));
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("authorization: aws4-hmac-sha256 "))
        );
        list_response(
            &mut stream,
            r#"<ListBucketResult>
          <CommonPrefixes><Prefix>team/reports/</Prefix></CommonPrefixes>
          <NextContinuationToken>next-page</NextContinuationToken>
        </ListBucketResult>"#,
        )
        .await;

        let (mut stream, request, _) = accept(&server).await;
        assert!(request.contains("prefix=team%2F"));
        assert!(request.contains("continuation-token=next-page"));
        list_response(&mut stream, r#"<ListBucketResult><Contents>
          <Key>team/report #1.txt</Key><LastModified>2026-12-04T00:00:00Z</LastModified><Size>5</Size>
        </Contents></ListBucketResult>"#).await;
    });

    let mut reader = files
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    assert_eq!(reader.next_page(request(2)).await, Err(Error::NotFound));
    let first = reader.next_page(request(1)).await.unwrap();
    assert!(first.has_more);
    assert_eq!(first.entries[0].name.as_os_str(), "reports");
    assert_eq!(first.entries[0].kind, FileKind::Directory);
    let next = reader.next_page(request(1)).await.unwrap();
    assert!(!next.has_more);
    assert_eq!(next.entries[0].name.as_os_str(), "report #1.txt");
    assert_eq!(next.entries[0].size, Some(5));
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_keys_from_another_prefix() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, _, _) = accept(&server).await;
        list_response(
            &mut stream,
            r#"<ListBucketResult><Contents>
          <Key>team-other/file</Key><LastModified>2026-12-04T00:00:00Z</LastModified><Size>1</Size>
        </Contents></ListBucketResult>"#,
        )
        .await;
    });
    assert!(matches!(
        files.open_directory(request(1), &FilePath::default()).await,
        Err(Error::Unavailable)
    ));
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_a_listing_above_the_response_limit() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, _, _) = accept(&server).await;
        respond(&mut stream, "200 OK", "Content-Length: 3145728\r\n", "").await;
    });
    assert!(matches!(
        files.open_directory(request(1), &FilePath::default()).await,
        Err(Error::ResourceExhausted)
    ));
    fixture.await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_a_pending_listing() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stop = CancellationToken::new();
    let files = provider(&server, &stop);
    let (_, _connection) = tokio::join!(
        async {
            assert!(matches!(
                files.open_directory(request(1), &FilePath::default()).await,
                Err(Error::Cancelled)
            ));
        },
        async {
            let (stream, _, _) = accept(&server).await;
            stop.cancel();
            stream
        },
    );
}

#[tokio::test]
async fn reads_a_range_and_returns_eof_without_get() {
    const HEAD: &str = "Content-Length: 5\r\nLast-Modified: Fri, 04 Dec 2026 00:00:00 GMT\r\nETag: \"fixture\"\r\n";
    const RANGE: &str = "Content-Length: 3\r\nContent-Range: bytes 2-4/5\r\nLast-Modified: Fri, 04 Dec 2026 00:00:00 GMT\r\nETag: \"fixture\"\r\n";
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (mut stream, request, _) = accept(&server).await;
        assert_eq!(
            request,
            "HEAD /fixture-bucket/team/report%20%231.txt HTTP/1.1\r\n"
        );
        respond(&mut stream, "200 OK", HEAD, "").await;

        let (mut stream, request, headers) = accept(&server).await;
        assert_eq!(
            request,
            "GET /fixture-bucket/team/report%20%231.txt HTTP/1.1\r\n"
        );
        assert!(headers.iter().any(|line| line == "range: bytes=2-4"));
        respond(&mut stream, "206 Partial Content", RANGE, "cde").await;

        let (mut stream, request, _) = accept(&server).await;
        assert!(request.starts_with("HEAD "));
        respond(&mut stream, "200 OK", HEAD, "").await;
        assert!(
            timeout(Duration::from_millis(200), server.accept())
                .await
                .is_err()
        );
    });
    let path = FilePath::default().join(FileName::new("report #1.txt").unwrap());
    let limit = NonZeroU32::new(4).unwrap();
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
    fixture.await.unwrap();
}

#[test]
fn endpoints_require_an_https_origin_and_prefixes_stay_relative() {
    for endpoint in [
        "http://s3.example/",
        "https://user@s3.example/",
        "https://s3.example/nested/..",
        "https://s3.example/?region=local",
    ] {
        assert!(matches!(
            S3Config::new(endpoint, "us-east-1", "fixture-bucket", "team/"),
            Err(Error::InvalidInput)
        ));
    }
    assert!(matches!(
        S3Config::loopback("http://s3.example/", "us-east-1", "fixture-bucket", ""),
        Err(Error::InvalidInput)
    ));
    assert_eq!(
        normalize_prefix("/team/reports/"),
        Ok("team/reports".to_owned())
    );
    assert_eq!(normalize_prefix("team/../other"), Err(Error::InvalidInput));
}
