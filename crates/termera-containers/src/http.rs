// SPDX-License-Identifier: GPL-3.0-only

//! A bounded HTTP/1.1 transport for the container runtime and cluster APIs.
//!
//! The client is deliberately small: one request per connection, no redirects,
//! no proxies, and no content coding. It exposes streaming bodies so a log or a
//! hijacked exec stream is read with bounded buffers and cancellation instead
//! of being collected in memory.

use std::{
    io,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use rustls::ClientConfig;
use termera_domain::Error;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

use termera_domain::RequestContext;

use crate::stream::{CANCEL_POLL_INTERVAL, StreamActivity};

/// What an in-flight request observes between I/O operations: a caller's
/// request scope, or the shared activity of a stream that may outlive it.
#[derive(Clone, Copy)]
pub(crate) enum Watch<'a> {
    Request(RequestContext<'a>),
    Stream(&'a StreamActivity),
}

impl Watch<'_> {
    pub(crate) fn check(self) -> Result<(), Error> {
        match self {
            Self::Request(request) => request.check(),
            Self::Stream(activity) => activity.check(),
        }
    }
}

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MAX_HEADER_BYTES: usize = 16 * 1024;
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_PATH_BYTES: usize = 8 * 1024;
const READ_BUFFER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;

/// A connected transport. Every variant is `Unpin`, so the enum delegates the
/// async traits without pinning gymnastics.
pub(crate) enum Stream {
    Tcp(TcpStream),
    /// Named local sockets exist on Unix targets. On Windows the transport
    /// reports `unsupported` rather than pretending a path is a socket.
    #[cfg(unix)]
    Unix(UnixStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_read(context, buffer),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write(context, bytes),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write(context, bytes),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, bytes),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_flush(context),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_flush(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(context),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}

#[derive(Clone)]
enum Endpoint {
    Unix { path: PathBuf },
    Tcp { host: String, port: u16 },
}

/// One HTTP request.
pub(crate) struct Request<'a> {
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    pub(crate) headers: &'a [(&'a str, &'a str)],
    pub(crate) body: Option<&'a [u8]>,
}

impl<'a> Request<'a> {
    pub(crate) const fn get(path: &'a str) -> Self {
        Self {
            method: "GET",
            path,
            headers: &[],
            body: None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn post(path: &'a str, body: &'a [u8]) -> Self {
        Self {
            method: "POST",
            path,
            headers: &[],
            body: Some(body),
        }
    }

    #[cfg(test)]
    pub(crate) const fn with_headers(mut self, headers: &'a [(&'a str, &'a str)]) -> Self {
        self.headers = headers;
        self
    }
}

/// A client bound to one endpoint.
#[derive(Clone)]
pub(crate) struct Client {
    endpoint: Endpoint,
    host_header: String,
    tls: Option<Arc<ClientConfig>>,
    server_name: Option<String>,
}

impl Client {
    pub(crate) fn unix(path: impl Into<PathBuf>) -> Self {
        Self {
            endpoint: Endpoint::Unix { path: path.into() },
            host_header: "localhost".to_owned(),
            tls: None,
            server_name: None,
        }
    }

    pub(crate) fn plain_tcp(host: impl Into<String>, port: u16) -> Self {
        let host = host.into();
        let host_header = format!("{host}:{port}");
        Self {
            endpoint: Endpoint::Tcp { host, port },
            host_header,
            tls: None,
            server_name: None,
        }
    }

    pub(crate) fn tls_tcp(
        host: impl Into<String>,
        port: u16,
        config: Arc<ClientConfig>,
        server_name: impl Into<String>,
    ) -> Self {
        let host = host.into();
        let host_header = format!("{host}:{port}");
        Self {
            endpoint: Endpoint::Tcp { host, port },
            host_header,
            tls: Some(config),
            server_name: Some(server_name.into()),
        }
    }

    pub(crate) async fn send(
        &self,
        request: Request<'_>,
        watch: Watch<'_>,
    ) -> Result<Response, Error> {
        watch.check()?;
        let head = self.head(&request)?;
        let mut stream = self.connect(watch).await?;
        write_all(&mut stream, &head, watch).await?;
        Response::read(stream, watch).await
    }

    fn head(&self, request: &Request<'_>) -> Result<Vec<u8>, Error> {
        if !request.path.starts_with('/')
            || request.path.len() > MAX_PATH_BYTES
            || request.path.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(Error::InvalidInput);
        }
        if request
            .body
            .is_some_and(|body| body.len() > MAX_REQUEST_BODY_BYTES)
        {
            return Err(Error::ResourceExhausted);
        }
        let mut head = Vec::with_capacity(256 + request.body.map_or(0, |body| body.len()));
        head.extend_from_slice(request.method.as_bytes());
        head.push(b' ');
        head.extend_from_slice(request.path.as_bytes());
        head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
        head.extend_from_slice(self.host_header.as_bytes());
        head.extend_from_slice(b"\r\n");
        let upgrades = request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("connection"));
        if !upgrades {
            head.extend_from_slice(b"Connection: close\r\n");
        }
        head.extend_from_slice(b"Accept-Encoding: identity\r\n");
        for (name, value) in request.headers {
            if name.is_empty()
                || name
                    .bytes()
                    .any(|byte| !byte.is_ascii() || byte.is_ascii_control() || byte == b':')
                || value.bytes().any(|byte| byte == b'\r' || byte == b'\n')
            {
                return Err(Error::InvalidInput);
            }
            head.extend_from_slice(name.as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
        if let Some(body) = request.body {
            head.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        head.extend_from_slice(b"\r\n");
        if let Some(body) = request.body {
            head.extend_from_slice(body);
        }
        Ok(head)
    }

    async fn connect(&self, watch: Watch<'_>) -> Result<Stream, Error> {
        let connecting = async {
            match &self.endpoint {
                Endpoint::Unix { path } => {
                    #[cfg(unix)]
                    {
                        let stream = UnixStream::connect(path)
                            .await
                            .map_err(|_| Error::Unavailable)?;
                        Ok(Stream::Unix(stream))
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = path;
                        Err(Error::Unsupported)
                    }
                }
                Endpoint::Tcp { host, port } => {
                    let stream = TcpStream::connect((host.as_str(), *port))
                        .await
                        .map_err(|_| Error::Unavailable)?;
                    let _ = stream.set_nodelay(true);
                    match &self.tls {
                        None => Ok(Stream::Tcp(stream)),
                        Some(config) => {
                            let name = self.server_name.as_deref().ok_or(Error::Internal)?;
                            let name = crate::tls::server_name(name)?;
                            let connector = TlsConnector::from(config.clone());
                            let stream = connector
                                .connect(name, stream)
                                .await
                                .map_err(|_| Error::Unavailable)?;
                            Ok(Stream::Tls(Box::new(stream)))
                        }
                    }
                }
            }
        };
        watch.check()?;
        match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
            Ok(result) => result,
            Err(_) => Err(Error::DeadlineExceeded),
        }
    }
}

async fn write_all(stream: &mut Stream, bytes: &[u8], watch: Watch<'_>) -> Result<(), Error> {
    let mut written = 0_usize;
    let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
    while written < bytes.len() {
        watch.check()?;
        tokio::select! {
            result = stream.write(&bytes[written..]) => {
                let count = result.map_err(|_| Error::Unavailable)?;
                if count == 0 {
                    return Err(Error::Unavailable);
                }
                written += count;
            }
            _ = tick.tick() => {}
        }
    }
    loop {
        watch.check()?;
        if let Ok(result) = tokio::time::timeout(CANCEL_POLL_INTERVAL, stream.flush()).await {
            result.map_err(|_| Error::Unavailable)?;
            return Ok(());
        }
    }
}

async fn read_chunk(
    stream: &mut Stream,
    buffer: &mut Vec<u8>,
    watch: Watch<'_>,
) -> Result<usize, Error> {
    let mut chunk = [0_u8; READ_BUFFER_BYTES];
    let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
    loop {
        tokio::select! {
            result = stream.read(&mut chunk) => {
                let read = result.map_err(|_| Error::Unavailable)?;
                buffer.extend_from_slice(&chunk[..read]);
                return Ok(read);
            }
            _ = tick.tick() => watch.check()?,
        }
    }
}

/// A parsed response with a streaming body.
pub(crate) struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    reader: BodyReader,
}

impl Response {
    async fn read(mut stream: Stream, watch: Watch<'_>) -> Result<Self, Error> {
        let mut buffer = Vec::new();
        loop {
            if let Some(end) = head_end(&buffer) {
                let (status, headers) = parse_head(&buffer[..end])?;
                let rest = buffer.split_off(end);
                let mode = body_mode(status, &headers);
                return Ok(Self {
                    status,
                    headers,
                    reader: BodyReader {
                        stream,
                        buffer: rest,
                        mode,
                    },
                });
            }
            if buffer.len() >= MAX_HEADER_BYTES {
                return Err(Error::ResourceExhausted);
            }
            if read_chunk(&mut stream, &mut buffer, watch).await? == 0 {
                return Err(Error::Unavailable);
            }
        }
    }

    pub(crate) const fn status(&self) -> u16 {
        self.status
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) const fn is_upgrade(&self) -> bool {
        self.status == 101
    }

    /// Read up to `max` body bytes. `None` means the body ended.
    pub(crate) async fn read_up_to(
        &mut self,
        max: usize,
        watch: Watch<'_>,
    ) -> Result<Option<Vec<u8>>, Error> {
        self.reader.read_up_to(max.max(1), watch).await
    }

    /// Read the whole body with a hard byte limit.
    pub(crate) async fn read_body(
        &mut self,
        limit: usize,
        watch: Watch<'_>,
    ) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        while let Some(chunk) = self.reader.read_up_to(READ_BUFFER_BYTES, watch).await? {
            if chunk.len() > limit.saturating_sub(body.len()) {
                return Err(Error::ResourceExhausted);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Take the raw transport of an upgraded connection.
    pub(crate) fn into_parts(self) -> (Stream, Vec<u8>) {
        (self.reader.stream, self.reader.buffer)
    }
}

fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn parse_head(head: &[u8]) -> Result<(u16, Vec<(String, String)>), Error> {
    let mut buffer = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut buffer);
    match response.parse(head) {
        Ok(httparse::Status::Complete(_)) => {}
        _ => return Err(Error::Unavailable),
    }
    let status = response.code.ok_or(Error::Unavailable)?;
    let mut headers = Vec::with_capacity(response.headers.len());
    for header in response.headers {
        headers.push((
            header.name.to_owned(),
            String::from_utf8_lossy(header.value).into_owned(),
        ));
    }
    Ok((status, headers))
}

#[derive(Clone, Copy)]
enum BodyMode {
    Empty,
    Length(u64),
    Chunked(ChunkState),
    Close,
}

#[derive(Clone, Copy)]
enum ChunkState {
    Size,
    Data(u64),
    DataEnd,
    Trailer,
}

fn body_mode(status: u16, headers: &[(String, String)]) -> BodyMode {
    if matches!(status, 101 | 204 | 304) {
        return BodyMode::Empty;
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    if header("transfer-encoding").is_some_and(|value| {
        value
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
    }) {
        return BodyMode::Chunked(ChunkState::Size);
    }
    match header("content-length").and_then(|value| value.trim().parse::<u64>().ok()) {
        Some(0) => BodyMode::Empty,
        Some(length) => BodyMode::Length(length),
        None => BodyMode::Close,
    }
}

struct BodyReader {
    stream: Stream,
    buffer: Vec<u8>,
    mode: BodyMode,
}

impl BodyReader {
    async fn read_up_to(&mut self, max: usize, watch: Watch<'_>) -> Result<Option<Vec<u8>>, Error> {
        loop {
            let mode = std::mem::replace(&mut self.mode, BodyMode::Empty);
            match mode {
                BodyMode::Empty => return Ok(None),
                BodyMode::Length(remaining) => {
                    if remaining == 0 {
                        return Ok(None);
                    }
                    if self.buffer.is_empty() {
                        self.mode = BodyMode::Length(remaining);
                        if !self.fill(watch).await? {
                            return Err(Error::Unavailable);
                        }
                        continue;
                    }
                    let take = remaining.min(max as u64).min(self.buffer.len() as u64) as usize;
                    let bytes: Vec<u8> = self.buffer.drain(..take).collect();
                    self.mode = BodyMode::Length(remaining - take as u64);
                    return Ok(Some(bytes));
                }
                BodyMode::Close => {
                    if self.buffer.is_empty() && !self.fill(watch).await? {
                        return Ok(None);
                    }
                    let take = max.min(self.buffer.len());
                    let bytes: Vec<u8> = self.buffer.drain(..take).collect();
                    self.mode = BodyMode::Close;
                    return Ok(Some(bytes));
                }
                BodyMode::Chunked(ChunkState::Size) => {
                    let Some(line) = self.take_line(watch).await? else {
                        return Err(Error::Unavailable);
                    };
                    let line = std::str::from_utf8(&line).map_err(|_| Error::Unavailable)?;
                    let size = line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16).map_err(|_| Error::Unavailable)?;
                    if size > MAX_BODY_BYTES as u64 {
                        return Err(Error::ResourceExhausted);
                    }
                    self.mode = BodyMode::Chunked(if size == 0 {
                        ChunkState::Trailer
                    } else {
                        ChunkState::Data(size)
                    });
                }
                BodyMode::Chunked(ChunkState::Data(remaining)) => {
                    if self.buffer.is_empty() {
                        self.mode = BodyMode::Chunked(ChunkState::Data(remaining));
                        if !self.fill(watch).await? {
                            return Err(Error::Unavailable);
                        }
                        continue;
                    }
                    let take = remaining.min(max as u64).min(self.buffer.len() as u64) as usize;
                    let bytes: Vec<u8> = self.buffer.drain(..take).collect();
                    let left = remaining - take as u64;
                    self.mode = BodyMode::Chunked(if left == 0 {
                        ChunkState::DataEnd
                    } else {
                        ChunkState::Data(left)
                    });
                    return Ok(Some(bytes));
                }
                BodyMode::Chunked(ChunkState::DataEnd) => {
                    if self.buffer.len() < 2 && !self.fill(watch).await? {
                        return Err(Error::Unavailable);
                    }
                    if self.buffer.len() < 2 || &self.buffer[..2] != b"\r\n" {
                        return Err(Error::Unavailable);
                    }
                    self.buffer.drain(..2);
                    self.mode = BodyMode::Chunked(ChunkState::Size);
                }
                BodyMode::Chunked(ChunkState::Trailer) => {
                    let Some(line) = self.take_line(watch).await? else {
                        return Err(Error::Unavailable);
                    };
                    if line.is_empty() {
                        return Ok(None);
                    }
                    self.mode = BodyMode::Chunked(ChunkState::Trailer);
                }
            }
        }
    }

    async fn take_line(&mut self, watch: Watch<'_>) -> Result<Option<Vec<u8>>, Error> {
        loop {
            if let Some(index) = self.buffer.windows(2).position(|window| window == b"\r\n") {
                let mut line: Vec<u8> = self.buffer.drain(..index + 2).collect();
                line.truncate(index);
                return Ok(Some(line));
            }
            if self.buffer.len() > MAX_HEADER_BYTES {
                return Err(Error::ResourceExhausted);
            }
            if !self.fill(watch).await? {
                return Ok(None);
            }
        }
    }

    async fn fill(&mut self, watch: Watch<'_>) -> Result<bool, Error> {
        read_chunk(&mut self.stream, &mut self.buffer, watch)
            .await
            .map(|read| read > 0)
    }
}

/// Map a response status onto the stable error taxonomy.
pub(crate) fn status_error(status: u16) -> Error {
    match status {
        400 | 422 => Error::InvalidInput,
        401 => Error::AuthenticationFailed,
        403 => Error::PermissionDenied,
        404 | 410 => Error::NotFound,
        409 | 412 | 423 => Error::Conflict,
        405 | 501 => Error::Unsupported,
        408 | 504 => Error::DeadlineExceeded,
        413 | 429 | 507 => Error::ResourceExhausted,
        _ if status >= 500 => Error::Unavailable,
        _ => Error::InvalidInput,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::net::TcpListener;

    async fn serve(response: Vec<u8>) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = stream.write_all(&response).await;
            let _ = stream.flush().await;
            // Closing the connection is the response terminator. Waiting for the
            // client to close first would deadlock a test that awaits the server
            // while it still holds the response.
        });
        (port, handle)
    }

    fn activity() -> StreamActivity {
        StreamActivity::new(
            crate::StreamControl::new(),
            Instant::now() + Duration::from_secs(30),
            Arc::new(|| {}),
        )
    }

    #[tokio::test]
    async fn content_length_responses_are_parsed() {
        let (port, server) = serve(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"a\":true}\n"
                .to_vec(),
        )
        .await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        let mut response = client
            .send(Request::get("/version"), Watch::Stream(&activity))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.header("content-type"), Some("application/json"));
        let body = response
            .read_body(1024, Watch::Stream(&activity))
            .await
            .unwrap();
        assert_eq!(body, b"{\"a\":true}\n".to_vec());
        assert!(
            response
                .read_up_to(16, Watch::Stream(&activity))
                .await
                .unwrap()
                .is_none()
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn chunked_responses_stream_in_order() {
        let (port, server) = serve(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"
                .to_vec(),
        )
        .await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        let mut response = client
            .send(Request::get("/logs"), Watch::Stream(&activity))
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Some(chunk) = response
            .read_up_to(3, Watch::Stream(&activity))
            .await
            .unwrap()
        {
            assert!(chunk.len() <= 3);
            seen.extend_from_slice(&chunk);
        }
        assert_eq!(seen, b"hello world".to_vec());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn posting_a_body_and_following_the_length_happens_once() {
        let (port, server) =
            serve(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok".to_vec()).await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        let body = br#"{"id":"exec"}"#;
        let mut response = client
            .send(
                Request::post("/exec/start", body)
                    .with_headers(&[("Content-Type", "application/json")]),
                Watch::Stream(&activity),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        assert_eq!(
            response
                .read_body(16, Watch::Stream(&activity))
                .await
                .unwrap(),
            b"ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_upgrade_keeps_the_bytes_after_the_head() {
        let (port, server) =
            serve(b"HTTP/1.1 101 UPGRADED\r\nUpgrade: tcp\r\n\r\nstream-bytes".to_vec()).await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        let response = client
            .send(
                Request::post("/exec/start", b"{}").with_headers(&[
                    ("Content-Type", "application/vnd.docker.raw-stream"),
                    ("Upgrade", "tcp"),
                    ("Connection", "Upgrade"),
                ]),
                Watch::Stream(&activity),
            )
            .await
            .unwrap();
        assert!(response.is_upgrade());
        let (mut stream, buffered) = response.into_parts();
        assert_eq!(buffered, b"stream-bytes".to_vec());
        let mut rest = Vec::new();
        let mut chunk = [0_u8; 64];
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        rest.extend_from_slice(&chunk[..read]);
        assert!(rest.is_empty() || rest.len() <= 64);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_headers_and_bodies_are_bounded() {
        let (port, server) = serve({
            let mut response = b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n".to_vec();
            response.extend_from_slice(&vec![b'x'; 4096]);
            response
        })
        .await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        let mut response = client
            .send(Request::get("/"), Watch::Stream(&activity))
            .await
            .unwrap();
        assert_eq!(
            response.read_body(1024, Watch::Stream(&activity)).await,
            Err(Error::ResourceExhausted)
        );
        drop(response);
        let (port, server_huge) = serve({
            let fill = vec![b'a'; MAX_HEADER_BYTES + 1024];
            let mut response = b"HTTP/1.1 200 OK\r\nX-Fill: ".to_vec();
            response.extend_from_slice(&fill);
            response.extend_from_slice(b"\r\n\r\n");
            response
        })
        .await;
        let client = Client::plain_tcp("127.0.0.1", port);
        let error = client
            .send(Request::get("/"), Watch::Stream(&activity))
            .await
            .err();
        assert_eq!(error, Some(Error::ResourceExhausted));
        let _ = server.await;
        let _ = server_huge.await;
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_silent_server() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 1024];
            let _ = stream.read(&mut buffer).await;
            let _ = stream.read(&mut buffer).await;
        });
        let client = Client::plain_tcp("127.0.0.1", port);
        let control = crate::StreamControl::new();
        let activity = StreamActivity::new(
            control.clone(),
            Instant::now() + Duration::from_secs(30),
            Arc::new(|| {}),
        );
        let task = tokio::spawn(async move {
            client
                .send(Request::get("/"), Watch::Stream(&activity))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        control.cancel();
        let result = task.await.unwrap();
        assert_eq!(result.err(), Some(Error::Cancelled));
        let _ = server.await;
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_reports_unavailable() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let client = Client::plain_tcp("127.0.0.1", port);
        let activity = activity();
        assert_eq!(
            client
                .send(Request::get("/"), Watch::Stream(&activity))
                .await
                .err(),
            Some(Error::Unavailable)
        );
    }

    #[test]
    fn statuses_map_onto_the_stable_taxonomy() {
        assert_eq!(status_error(400), Error::InvalidInput);
        assert_eq!(status_error(401), Error::AuthenticationFailed);
        assert_eq!(status_error(403), Error::PermissionDenied);
        assert_eq!(status_error(404), Error::NotFound);
        assert_eq!(status_error(409), Error::Conflict);
        assert_eq!(status_error(500), Error::Unavailable);
        assert_eq!(status_error(429), Error::ResourceExhausted);
    }
}
