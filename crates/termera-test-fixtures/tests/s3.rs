// SPDX-License-Identifier: GPL-3.0-only

//! Linux interoperability test for conditional S3 writes over loopback TLS.
//! See docs/FILES.md for the fixture environment.

#![cfg(target_os = "linux")]

use std::{
    num::NonZeroU32,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use termera_domain::{
    Error, Owner, RequestContext, TenantId, UserId,
    files::{FileKind, FileName, FilePath, FileProvider, MAX_READ_BYTES},
};
use termera_files::LocalFiles;
use termera_protocols::s3::{S3Config, S3Credentials, S3Files};
use termera_security::SecretBytes;
use tokio::{io::AsyncWriteExt, process::Command, runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

const REGION: &str = "us-east-1";
const UPLOAD_BYTES: usize = 2 * MAX_READ_BYTES as usize + 7;

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + Duration::from_secs(10), &|| false)
}

fn path(name: &str) -> FilePath {
    FilePath::default().join(FileName::new(name).unwrap())
}

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

fn credential(name: &str) -> String {
    let value = variable(name);
    assert!(
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric()),
        "fixture credentials must be alphanumeric"
    );
    value
}

struct Fixture {
    endpoint: String,
    bucket: String,
    ca: PathBuf,
}

impl Fixture {
    fn from_env() -> Self {
        let endpoint = variable("TERMERA_S3_URL");
        endpoint
            .strip_prefix("https://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .expect("TERMERA_S3_URL must name an HTTPS loopback port");
        Self {
            endpoint,
            bucket: variable("TERMERA_S3_BUCKET"),
            ca: PathBuf::from(variable("TERMERA_S3_CA_CERT")),
        }
    }

    fn provider(&self, prefix: &str, stop: &CancellationToken) -> S3Files {
        let ca = std::fs::read(&self.ca).unwrap();
        let config = S3Config::new(&self.endpoint, REGION, &self.bucket, prefix)
            .unwrap()
            .with_root_certificate(&ca)
            .unwrap()
            .with_verified_conditional_put();
        let credentials = S3Credentials::new(
            owner(),
            SecretBytes::new(credential("TERMERA_S3_ACCESS_KEY_ID").into_bytes()).unwrap(),
            SecretBytes::new(credential("TERMERA_S3_SECRET_ACCESS_KEY").into_bytes()).unwrap(),
            None,
        )
        .unwrap();
        S3Files::new(config, credentials, stop).unwrap()
    }

    // Check server behavior independently of Termera's snapshot comparison.
    async fn signed_request(&self, key: &str, args: &[&str], status: &str) -> String {
        let mut child = Command::new("curl")
            .args([
                "--disable",
                "--silent",
                "--http1.1",
                "--noproxy",
                "*",
                "--max-time",
                "5",
                "--aws-sigv4",
                "aws:amz:us-east-1:s3",
                "--config",
                "-",
                "--dump-header",
                "-",
                "--output",
                "/dev/null",
            ])
            .arg("--cacert")
            .arg(&self.ca)
            .args(args)
            .arg("--url")
            .arg(format!("{}/{}/{key}", self.endpoint, self.bucket))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("curl with SigV4 support is required");
        let config = format!(
            "user = \"{}:{}\"\n",
            credential("TERMERA_S3_ACCESS_KEY_ID"),
            credential("TERMERA_S3_SECRET_ACCESS_KEY")
        );
        child
            .stdin
            .take()
            .unwrap()
            .write_all(config.as_bytes())
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "curl exited with {}",
            output.status
        );
        let headers = String::from_utf8(output.stdout).unwrap();
        let received_status = headers
            .lines()
            .next()
            .and_then(|line| line.split(' ').nth(1));
        assert_eq!(
            received_status,
            Some(status),
            "unexpected S3 response status"
        );
        headers
    }
}

fn header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

async fn read_all(files: &S3Files, file: &FilePath) -> Vec<u8> {
    let limit = NonZeroU32::new(MAX_READ_BYTES).unwrap();
    let mut bytes = Vec::new();
    loop {
        let chunk = files
            .read_range(request(), file, bytes.len() as u64, limit)
            .await
            .unwrap();
        if chunk.is_empty() {
            return bytes;
        }
        bytes.extend_from_slice(&chunk);
        assert!(bytes.len() <= UPLOAD_BYTES);
    }
}

#[tokio::test]
#[ignore = "requires the TERMERA_S3_* HTTPS loopback fixture environment"]
async fn mutates_a_real_s3_prefix() {
    tokio::time::timeout(Duration::from_secs(60), scenario())
        .await
        .expect("the S3 fixture timed out");
}

async fn scenario() {
    let fixture = Fixture::from_env();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let prefix = format!("termera-{}-{unique}", std::process::id());
    let stop = CancellationToken::new();
    let files = fixture.provider(&prefix, &stop);
    let directory = path("reports");

    files.create_directory(request(), &directory).await.unwrap();
    assert_eq!(
        files.create_directory(request(), &directory).await,
        Err(Error::Conflict)
    );
    let marker = format!("{prefix}/reports/");
    let headers = fixture.signed_request(&marker, &["--head"], "200").await;
    assert_eq!(header(&headers, "content-length"), Some("0"));
    let mut listing = files
        .open_directory(request(), &FilePath::default())
        .await
        .unwrap();
    let page = listing.next_page(request()).await.unwrap();
    assert!(
        page.entries.iter().any(|entry| {
            entry.name.as_os_str() == "reports" && entry.kind == FileKind::Directory
        })
    );

    let local = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..UPLOAD_BYTES).map(|index| (index % 251) as u8).collect();
    std::fs::write(local.path().join("source"), &data).unwrap();
    std::fs::write(local.path().join("duplicate"), b"different contents").unwrap();
    let local_files = LocalFiles::open(local.path(), owner(), Handle::current()).unwrap();
    let mut source = local_files
        .open_read(request(), &path("source"))
        .await
        .unwrap();
    let uploaded = directory.join(FileName::new("uploaded.bin").unwrap());
    let (progress, received) = watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(request(), &uploaded, &mut source, &stop, progress)
            .await,
        Ok(UPLOAD_BYTES as u64)
    );
    assert_eq!(*received.borrow(), UPLOAD_BYTES as u64);
    let mut duplicate = local_files
        .open_read(request(), &path("duplicate"))
        .await
        .unwrap();
    assert_eq!(
        files
            .upload_new_file(
                request(),
                &uploaded,
                &mut duplicate,
                &stop,
                watch::channel(0).0
            )
            .await,
        Err(Error::Conflict)
    );
    assert!(
        read_all(&files, &uploaded).await == data,
        "duplicate upload changed the object"
    );

    let notes = directory.join(FileName::new("notes.txt").unwrap());
    let notes_key = format!("{marker}notes.txt");
    let media_type = "text/markdown; charset=utf-8";
    let content_type = format!("Content-Type: {media_type}");
    let headers = fixture
        .signed_request(
            &notes_key,
            &[
                "--request",
                "PUT",
                "--header",
                &content_type,
                "--data-binary",
                "old",
            ],
            "200",
        )
        .await;
    let original_tag = header(&headers, "etag").expect("the seed PUT returns an ETag");
    files
        .replace_small_file(request(), &notes, b"old", b"new", &stop)
        .await
        .unwrap();
    let stale = format!("If-Match: {original_tag}");
    fixture
        .signed_request(
            &notes_key,
            &[
                "--request",
                "PUT",
                "--header",
                &stale,
                "--data-binary",
                "stale overwrite",
            ],
            "412",
        )
        .await;
    let headers = fixture.signed_request(&notes_key, &["--head"], "200").await;
    assert_ne!(header(&headers, "etag"), Some(original_tag));
    assert_eq!(header(&headers, "content-type"), Some(media_type));
    assert!(
        read_all(&files, &notes).await == b"new",
        "stale If-Match changed the object"
    );

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let absent = directory.join(FileName::new("cancelled.bin").unwrap());
    assert_eq!(
        files
            .upload_new_file(
                request(),
                &absent,
                &mut duplicate,
                &cancelled,
                watch::channel(0).0
            )
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(
        files.remove_file(request(), &absent).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        files.rename_new(request(), &uploaded, &notes).await,
        Err(Error::Unsupported)
    );
    for file in [&notes, &uploaded] {
        files.remove_file(request(), file).await.unwrap();
        assert_eq!(
            files.remove_file(request(), file).await,
            Err(Error::NotFound)
        );
    }
    fixture
        .signed_request(&marker, &["--request", "DELETE"], "204")
        .await;

    println!("MinIO refused duplicate marker and object PUTs with If-None-Match: *.");
    println!(
        "MinIO accepted the current If-Match, refused the stale tag with HTTP 412, and kept the media type."
    );
}
