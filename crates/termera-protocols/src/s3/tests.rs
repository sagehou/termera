// SPDX-License-Identifier: GPL-3.0-only

use termera_domain::{TenantId, UserId, files::FileReader};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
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
    let config = S3Config::loopback(&endpoint, "us-east-1", "fixture-bucket", "/team/")
        .unwrap()
        .with_verified_conditional_put();
    let credentials = S3Credentials::new(
        owner(1),
        SecretBytes::new(b"fixture-key-id".to_vec()).unwrap(),
        SecretBytes::new(b"fixture-key".to_vec()).unwrap(),
        None,
    )
    .unwrap();
    S3Files::new(config, credentials, stop).unwrap()
}

async fn accept(server: &TcpListener) -> (BufReader<TcpStream>, String, Vec<String>) {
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
        (stream, request, headers)
    })
    .await
    .unwrap()
}

async fn respond(stream: &mut BufReader<TcpStream>, status: &str, headers: &str, body: &str) {
    let response = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n{body}");
    stream
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
    stream.get_mut().shutdown().await.unwrap();
}

async fn list_response(stream: &mut BufReader<TcpStream>, body: &str) {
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

fn path(name: &str) -> FilePath {
    FilePath::default().join(FileName::new(name).unwrap())
}

struct Source {
    size: Option<u64>,
    chunk: Option<usize>,
}

impl FileReader for Source {
    fn size(&self) -> Option<u64> {
        self.size
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            assert!(limit.get() <= MAX_READ_BYTES);
            assert!(u64::from(limit.get()) <= self.size.unwrap() - offset);
            Ok(vec![b'x'; self.chunk.unwrap_or(limit.get() as usize)])
        })
    }
}

#[tokio::test]
async fn puts_only_the_exact_marker_or_file_key_with_a_signed_create_condition() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cancel = CancellationToken::new();
    let files = provider(&server, &cancel);
    let directory = path("folder #1");
    let file = directory.join(FileName::new("name%2F.txt").unwrap());
    let size = u64::from(MAX_READ_BYTES) + 7;
    let fixture = tokio::spawn(async move {
        for (key, length, status) in [
            ("folder%20%231/", 0, "200 OK"),
            ("folder%20%231/", 0, "412 Precondition Failed"),
            ("folder%20%231/name%252F.txt", size, "200 OK"),
            ("folder%20%231/name%252F.txt", size, "409 Conflict"),
        ] {
            let (mut stream, request, headers) = accept(&server).await;
            assert_eq!(
                request,
                format!("PUT /fixture-bucket/team/{key} HTTP/1.1\r\n")
            );
            assert!(headers.iter().any(|line| line == "if-none-match: *"));
            assert!(headers.iter().any(|line| {
                line.starts_with("authorization: aws4-hmac-sha256 ")
                    && line.contains("if-none-match;")
            }));
            assert!(headers.contains(&format!("content-length: {length}")));
            let mut body = vec![0; length as usize];
            stream.read_exact(&mut body).await.unwrap();
            assert!(body.iter().all(|&byte| byte == b'x'));
            respond(&mut stream, status, "Content-Length: 0\r\n", "").await;
        }
        assert!(
            timeout(Duration::from_millis(100), server.accept())
                .await
                .is_err()
        );
    });

    files
        .create_directory(request(1), &directory)
        .await
        .unwrap();
    assert_eq!(
        files.create_directory(request(1), &directory).await,
        Err(Error::Conflict)
    );
    let mut source = Source {
        size: Some(size),
        chunk: None,
    };
    let (progress, received) = watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(request(1), &file, &mut source, &cancel, progress)
            .await,
        Ok(size)
    );
    assert_eq!(*received.borrow(), size);
    assert_eq!(
        files
            .upload_new_file(request(1), &file, &mut source, &cancel, watch::channel(0).0)
            .await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn deletes_one_exact_key_only_after_a_successful_head() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        for (method, status) in [
            ("HEAD", "404 Not Found"),
            ("HEAD", "200 OK"),
            ("DELETE", "204 No Content"),
        ] {
            let (mut stream, request, _) = accept(&server).await;
            assert_eq!(
                request,
                format!("{method} /fixture-bucket/team/report%20%231.txt HTTP/1.1\r\n")
            );
            respond(&mut stream, status, "Content-Length: 0\r\n", "").await;
        }
    });
    let file = path("report #1.txt");
    assert_eq!(
        files.remove_file(request(1), &file).await,
        Err(Error::NotFound)
    );
    assert_eq!(files.remove_file(request(1), &file).await, Ok(()));
    fixture.await.unwrap();
}

#[tokio::test]
async fn replacement_sends_the_snapshots_strong_etag_and_media_type() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cancel = CancellationToken::new();
    let files = provider(&server, &cancel);
    let fixture = tokio::spawn(async move {
        let (mut stream, request, _) = accept(&server).await;
        assert_eq!(request, "GET /fixture-bucket/team/notes.txt HTTP/1.1\r\n");
        respond(
            &mut stream,
            "200 OK",
            "Content-Length: 3\r\nETag: \"v1\"\r\nContent-Type: text/markdown; charset=utf-8\r\n",
            "old",
        )
        .await;
        let (mut stream, request, headers) = accept(&server).await;
        assert_eq!(request, "PUT /fixture-bucket/team/notes.txt HTTP/1.1\r\n");
        assert!(headers.iter().any(|line| line == "if-match: \"v1\""));
        assert!(
            headers
                .iter()
                .any(|line| line == "content-type: text/markdown; charset=utf-8")
        );
        assert!(
            !headers
                .iter()
                .any(|line| line.starts_with("if-none-match:"))
        );
        let mut body = [0; 3];
        stream.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"new");
        respond(
            &mut stream,
            "412 Precondition Failed",
            "Content-Length: 0\r\n",
            "",
        )
        .await;
    });
    assert_eq!(
        files
            .replace_small_file(request(1), &path("notes.txt"), b"old", b"new", &cancel)
            .await,
        Err(Error::Conflict)
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_weak_tags_oversized_snapshots_and_changed_bytes_before_put() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cancel = CancellationToken::new();
    let files = provider(&server, &cancel);
    let fixture = tokio::spawn(async move {
        for (tag, length, body) in [
            ("W/\"v1\"", 3, "old"),
            ("\"v1\"", MAX_READ_BYTES + 1, ""),
            ("\"v1\"", 3, "new"),
        ] {
            let (mut stream, request, _) = accept(&server).await;
            assert_eq!(request, "GET /fixture-bucket/team/notes.txt HTTP/1.1\r\n");
            let headers = format!("Content-Length: {length}\r\nETag: {tag}\r\n");
            respond(&mut stream, "200 OK", &headers, body).await;
        }
        assert!(
            timeout(Duration::from_millis(100), server.accept())
                .await
                .is_err()
        );
    });
    for error in [Error::Unsupported, Error::Conflict, Error::Conflict] {
        assert_eq!(
            files
                .replace_small_file(request(1), &path("notes.txt"), b"old", b"try", &cancel)
                .await,
            Err(error)
        );
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_mutations_without_network_requests() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cancel = CancellationToken::new();
    let mut files = provider(&server, &cancel);
    let file = path("file");
    let root = FilePath::default();
    let oversized_marker = path(&"x".repeat(MAX_KEY_BYTES - "team/".len()));
    assert_eq!(
        files.create_directory(request(1), &oversized_marker).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(
        files.remove_file(request(1), &root).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(
        files.remove_file(request(2), &file).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        files
            .rename_new(request(1), &file, &path("destination"))
            .await,
        Err(Error::Unsupported)
    );
    assert_eq!(
        files
            .replace_small_file(
                request(1),
                &file,
                b"",
                &vec![0; MAX_READ_BYTES as usize + 1],
                &cancel
            )
            .await,
        Err(Error::InvalidInput)
    );

    for (size, chunk, error) in [
        (None, None, Error::Unsupported),
        (
            Some(changes::MAX_UPLOAD_BYTES + 1),
            None,
            Error::ResourceExhausted,
        ),
        (Some(1), Some(0), Error::Unavailable),
        (Some(1), Some(2), Error::Unavailable),
    ] {
        let mut source = Source { size, chunk };
        assert_eq!(
            files
                .upload_new_file(request(1), &file, &mut source, &cancel, watch::channel(0).0)
                .await,
            Err(error)
        );
    }
    files.config.conditional_put = false;
    assert_eq!(
        files
            .replace_small_file(request(1), &file, b"old", b"new", &cancel)
            .await,
        Err(Error::Unsupported)
    );
    assert_eq!(
        files.create_directory(request(1), &file).await,
        Err(Error::Unsupported)
    );
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
}

struct CancellingSource(CancellationToken);

impl FileReader for CancellingSource {
    fn size(&self) -> Option<u64> {
        Some(1)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        _: u64,
        _: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.0.cancel();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn cancelling_a_source_read_sends_no_put() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let cancel = CancellationToken::new();
    let mut source = CancellingSource(cancel.clone());
    let (progress, received) = watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(request(1), &path("file"), &mut source, &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(*received.borrow(), 0);
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reports_unknown_outcome_on_shutdown_during_delete() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stop = CancellationToken::new();
    let files = provider(&server, &stop);
    let file = path("file");
    let (result, _connection) = tokio::join!(files.remove_file(request(1), &file), async {
        let (mut stream, request, _) = accept(&server).await;
        assert!(request.starts_with("HEAD "));
        respond(&mut stream, "200 OK", "Content-Length: 0\r\n", "").await;
        let (stream, request, _) = accept(&server).await;
        assert!(request.starts_with("DELETE "));
        stop.cancel();
        stream
    },);
    assert_eq!(result, Err(Error::OutcomeUnknown));
}

#[tokio::test]
async fn waits_for_a_put_reply_after_caller_cancellation() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let cancel = CancellationToken::new();
    let file = path("file");
    let mut source = Source {
        size: Some(0),
        chunk: None,
    };
    let (result, ()) = tokio::join!(
        files.upload_new_file(request(1), &file, &mut source, &cancel, watch::channel(0).0),
        async {
            let (mut stream, request, _) = accept(&server).await;
            assert!(request.starts_with("PUT "));
            cancel.cancel();
            respond(&mut stream, "200 OK", "Content-Length: 0\r\n", "").await;
        }
    );
    assert_eq!(result, Ok(0));
}

#[tokio::test]
async fn a_lost_put_reply_is_unknown_and_never_retried() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let files = provider(&server, &CancellationToken::new());
    let fixture = tokio::spawn(async move {
        let (stream, request, _) = accept(&server).await;
        assert!(request.starts_with("PUT "));
        drop(stream);
        assert!(
            timeout(Duration::from_millis(200), server.accept())
                .await
                .is_err()
        );
    });
    assert_eq!(
        files.create_directory(request(1), &path("folder")).await,
        Err(Error::OutcomeUnknown)
    );
    fixture.await.unwrap();
}
