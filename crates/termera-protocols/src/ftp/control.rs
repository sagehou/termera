// SPDX-License-Identifier: GPL-3.0-only

//! Bounded FTP control and data connections with explicit FTPS.

use std::{
    fmt, io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName},
};
use termera_domain::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{
    FtpEndpoint, FtpSecurity,
    util::{CONNECT_TIMEOUT, IO_TIMEOUT, bounded},
};

const MAX_CONTROL_LINE: usize = 8 * 1024;
const MAX_CONTROL_REPLY: usize = 64 * 1024;
const MAX_REPLY_LINES: usize = 64;
const CONTROL_BUFFER: usize = 8 * 1024;

/// TLS settings for explicit FTPS. The default verifies the server certificate
/// and hostname against the bundled WebPKI roots.
#[derive(Clone)]
pub struct FtpTls {
    config: Arc<ClientConfig>,
}

impl FtpTls {
    pub fn webpki() -> Self {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self {
            config: Arc::new(
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            ),
        }
    }

    /// Use DER-encoded trust anchors. Supplying a private CA does not disable
    /// certificate-chain or hostname verification.
    pub fn with_der_roots(certificates: impl IntoIterator<Item = Vec<u8>>) -> Result<Self, Error> {
        let mut roots = RootCertStore::empty();
        let mut count = 0;
        for certificate in certificates {
            roots
                .add(CertificateDer::from(certificate))
                .map_err(|_| Error::InvalidInput)?;
            count += 1;
        }
        if count == 0 {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            config: Arc::new(
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            ),
        })
    }
}

impl Default for FtpTls {
    fn default() -> Self {
        Self::webpki()
    }
}

impl fmt::Debug for FtpTls {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FtpTls(..)")
    }
}

enum ControlStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ControlStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for ControlStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(context, bytes),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, bytes),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}

pub(super) enum DataStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for DataStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for DataStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(context, bytes),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, bytes),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}

struct Reply {
    code: u16,
    line: Vec<u8>,
}

pub(super) struct Control {
    reader: Option<BufReader<ControlStream>>,
    peer: IpAddr,
    secure: bool,
    config: Arc<ClientConfig>,
    server_name: Option<ServerName<'static>>,
}

impl Control {
    pub(super) async fn open(
        endpoint: &FtpEndpoint,
        security: FtpSecurity,
        tls: &FtpTls,
        stop: &CancellationToken,
    ) -> Result<Self, Error> {
        let host = endpoint.host().to_owned();
        let tcp = bounded(stop, CONNECT_TIMEOUT, async {
            let stream = TcpStream::connect((host.as_str(), endpoint.port()))
                .await
                .map_err(|_| Error::Unavailable)?;
            stream.set_nodelay(true).map_err(|_| Error::Unavailable)?;
            Ok(stream)
        })
        .await?;
        let peer = tcp.peer_addr().map_err(|_| Error::Unavailable)?.ip();
        let server_name = if security == FtpSecurity::ExplicitTls {
            Some(
                ServerName::try_from(endpoint.host().to_owned())
                    .map_err(|_| Error::InvalidInput)?,
            )
        } else {
            None
        };
        let mut control = Self {
            reader: Some(BufReader::with_capacity(
                CONTROL_BUFFER,
                ControlStream::Plain(tcp),
            )),
            peer,
            secure: false,
            config: Arc::clone(&tls.config),
            server_name,
        };
        let greeting = control.read_reply(stop).await?;
        if greeting.code != 220 {
            return Err(reply_error(greeting.code));
        }
        if security == FtpSecurity::ExplicitTls {
            let reply = control.command(b"AUTH TLS", stop).await?;
            if reply.code != 234 {
                return Err(reply_error(reply.code));
            }
            control.start_control_tls(stop).await?;
            control.expect(b"PBSZ 0", &[200], stop).await?;
            control.expect(b"PROT P", &[200], stop).await?;
        }
        Ok(control)
    }

    pub(super) async fn login(
        &mut self,
        user: &[u8],
        password: &[u8],
        stop: &CancellationToken,
    ) -> Result<(), Error> {
        let mut line = b"USER ".to_vec();
        line.extend_from_slice(user);
        let reply = self.command(&line, stop).await?;
        match reply.code {
            230 => Ok(()),
            331 => {
                // The password is never formatted, logged or stored in the control
                // structure; the command buffer is zeroed when it leaves this scope.
                let mut line = Zeroizing::new(b"PASS ".to_vec());
                line.extend_from_slice(password);
                let reply = self.command(line.as_slice(), stop).await?;
                match reply.code {
                    230 => Ok(()),
                    530 => Err(Error::AuthenticationFailed),
                    332 | 503 => Err(Error::Unsupported),
                    code => Err(reply_error(code)),
                }
            }
            530 => Err(Error::AuthenticationFailed),
            332 => Err(Error::Unsupported),
            code => Err(reply_error(code)),
        }
    }

    pub(super) async fn binary(&mut self, stop: &CancellationToken) -> Result<(), Error> {
        self.expect(b"TYPE I", &[200], stop).await.map(|_| ())
    }

    pub(super) async fn size(
        &mut self,
        path: &[u8],
        stop: &CancellationToken,
    ) -> Result<Option<u64>, Error> {
        let mut line = b"SIZE ".to_vec();
        line.extend_from_slice(path);
        let reply = self.command(&line, stop).await?;
        match reply.code {
            213 => Ok(parse_size(&reply.line)),
            550 => Err(Error::NotFound),
            500 | 501 | 502 | 504 => Ok(None),
            code => Err(reply_error(code)),
        }
    }

    pub(super) async fn retr(
        &mut self,
        path: &[u8],
        offset: u64,
        stop: &CancellationToken,
    ) -> Result<Option<DataStream>, Error> {
        let mut command = b"RETR ".to_vec();
        command.extend_from_slice(path);
        self.data_command(&command, offset, false, stop).await
    }

    pub(super) async fn mlsd(
        &mut self,
        path: &[u8],
        stop: &CancellationToken,
    ) -> Result<Option<DataStream>, Error> {
        let mut command = b"MLSD".to_vec();
        if !path.is_empty() {
            command.push(b' ');
            command.extend_from_slice(path);
        }
        self.data_command(&command, 0, true, stop).await
    }

    async fn data_command(
        &mut self,
        command: &[u8],
        offset: u64,
        listing: bool,
        stop: &CancellationToken,
    ) -> Result<Option<DataStream>, Error> {
        let socket = self.passive_socket(stop).await?;
        if offset > 0 {
            let reply = self
                .command(format!("REST {offset}").as_bytes(), stop)
                .await?;
            if reply.code != 350 {
                return Err(match reply.code {
                    500 | 501 | 502 | 504 => Error::Unsupported,
                    code => reply_error(code),
                });
            }
        }
        let reply = self.command(command, stop).await?;
        match reply.code {
            125 | 150 => {
                let data = self.start_data_tls(socket, stop).await?;
                Ok(Some(data))
            }
            226 | 250 => Ok(None),
            550 if !listing => Err(Error::NotFound),
            500 | 501 | 502 | 504 => Err(Error::Unsupported),
            code => Err(reply_error(code)),
        }
    }

    async fn passive_socket(&mut self, stop: &CancellationToken) -> Result<TcpStream, Error> {
        let port = match self.peer {
            IpAddr::V4(_) => {
                let reply = self.command(b"PASV", stop).await?;
                if reply.code != 227 {
                    return Err(reply_error(reply.code));
                }
                parse_pasv(&reply.line)?
            }
            IpAddr::V6(_) => {
                let reply = self.command(b"EPSV", stop).await?;
                if reply.code != 229 {
                    return Err(reply_error(reply.code));
                }
                parse_epsv(&reply.line)?
            }
        };
        if port == 0 {
            return Err(Error::Unavailable);
        }
        // The address advertised by PASV is untrusted. Reuse the address that
        // owns the authenticated control connection and only take the port.
        let address = SocketAddr::new(self.peer, port);
        bounded(stop, CONNECT_TIMEOUT, async {
            let socket = TcpStream::connect(address)
                .await
                .map_err(|_| Error::Unavailable)?;
            socket.set_nodelay(true).map_err(|_| Error::Unavailable)?;
            Ok(socket)
        })
        .await
    }

    async fn start_control_tls(&mut self, stop: &CancellationToken) -> Result<(), Error> {
        let reader = self.reader.take().ok_or(Error::Internal)?;
        if !reader.buffer().is_empty() {
            return Err(Error::Unavailable);
        }
        let ControlStream::Plain(tcp) = reader.into_inner() else {
            return Err(Error::Internal);
        };
        let connector = TlsConnector::from(Arc::clone(&self.config));
        let name = self.server_name.clone().ok_or(Error::Internal)?;
        let stream = bounded(stop, IO_TIMEOUT, async move {
            connector
                .connect(name, tcp)
                .await
                .map_err(|_| Error::Unavailable)
        })
        .await?;
        self.reader = Some(BufReader::with_capacity(
            CONTROL_BUFFER,
            ControlStream::Tls(Box::new(stream)),
        ));
        self.secure = true;
        Ok(())
    }

    async fn start_data_tls(
        &self,
        tcp: TcpStream,
        stop: &CancellationToken,
    ) -> Result<DataStream, Error> {
        if !self.secure {
            return Ok(DataStream::Plain(tcp));
        }
        let connector = TlsConnector::from(Arc::clone(&self.config));
        let name = self.server_name.clone().ok_or(Error::Internal)?;
        let stream = bounded(stop, IO_TIMEOUT, async move {
            connector
                .connect(name, tcp)
                .await
                .map_err(|_| Error::Unavailable)
        })
        .await?;
        Ok(DataStream::Tls(Box::new(stream)))
    }

    async fn expect(
        &mut self,
        command: &[u8],
        expected: &[u16],
        stop: &CancellationToken,
    ) -> Result<Reply, Error> {
        let reply = self.command(command, stop).await?;
        if expected.contains(&reply.code) {
            Ok(reply)
        } else {
            Err(reply_error(reply.code))
        }
    }

    async fn command(&mut self, command: &[u8], stop: &CancellationToken) -> Result<Reply, Error> {
        // FTP reserves IAC for Telnet control framing.
        if command
            .iter()
            .any(|byte| matches!(byte, 0 | b'\r' | b'\n' | 0xff))
        {
            return Err(Error::InvalidInput);
        }
        {
            let reader = self.reader.as_mut().ok_or(Error::Internal)?;
            let stream = reader.get_mut();
            bounded(stop, IO_TIMEOUT, async {
                stream
                    .write_all(command)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                stream
                    .write_all(b"\r\n")
                    .await
                    .map_err(|_| Error::Unavailable)?;
                stream.flush().await.map_err(|_| Error::Unavailable)
            })
            .await?;
        }
        self.read_reply(stop).await
    }

    async fn read_reply(&mut self, stop: &CancellationToken) -> Result<Reply, Error> {
        let mut total = 0;
        let line = self.read_line(&mut total, stop).await?;
        let code = reply_code(&line)?;
        if line.get(3) != Some(&b'-') {
            return Ok(Reply { code, line });
        }
        for _ in 0..MAX_REPLY_LINES {
            let next = self.read_line(&mut total, stop).await?;
            let terminal =
                next.len() >= 4 && next.starts_with(&code_digits(code)) && next[3] == b' ';
            if terminal {
                return Ok(Reply { code, line: next });
            }
        }
        Err(Error::ResourceExhausted)
    }

    async fn read_line(
        &mut self,
        total: &mut usize,
        stop: &CancellationToken,
    ) -> Result<Vec<u8>, Error> {
        let remaining = MAX_CONTROL_REPLY.saturating_sub(*total);
        if remaining == 0 {
            return Err(Error::ResourceExhausted);
        }
        let limit = remaining.min(MAX_CONTROL_LINE) as u64 + 1;
        let mut line = Vec::new();
        let reader = self.reader.as_mut().ok_or(Error::Internal)?;
        let read = bounded(stop, IO_TIMEOUT, async {
            (&mut *reader)
                .take(limit)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| Error::Unavailable)
        })
        .await?;
        if read == 0 {
            return Err(Error::Unavailable);
        }
        if line.len() > remaining || line.len() > MAX_CONTROL_LINE {
            return Err(Error::ResourceExhausted);
        }
        *total += line.len();
        if !line.ends_with(b"\n") {
            return Err(Error::Unavailable);
        }
        line.pop();
        if line.ends_with(b"\r") {
            line.pop();
        }
        Ok(line)
    }
}

pub(super) async fn close_data(
    control: &mut Control,
    mut data: DataStream,
    stop: &CancellationToken,
) -> Result<(), Error> {
    let _ = bounded(stop, IO_TIMEOUT, async {
        data.shutdown().await.map_err(|_| Error::Unavailable)
    })
    .await;
    drop(data);
    let reply = control.read_reply(stop).await?;
    match reply.code {
        226 | 250 => Ok(()),
        code => Err(reply_error(code)),
    }
}

fn code_digits(code: u16) -> [u8; 3] {
    [
        (code / 100) as u8 + b'0',
        ((code / 10) % 10) as u8 + b'0',
        (code % 10) as u8 + b'0',
    ]
}

fn reply_code(line: &[u8]) -> Result<u16, Error> {
    if line.len() < 3 || !line[..3].iter().all(u8::is_ascii_digit) {
        return Err(Error::Unavailable);
    }
    Ok((line[0] - b'0') as u16 * 100 + (line[1] - b'0') as u16 * 10 + (line[2] - b'0') as u16)
}

fn reply_error(code: u16) -> Error {
    match code {
        530 => Error::AuthenticationFailed,
        550 => Error::NotFound,
        553 => Error::PermissionDenied,
        500 | 501 | 502 | 504 => Error::Unsupported,
        421 | 425 | 426 | 450 | 451 | 452 | 503 => Error::Unavailable,
        _ => Error::Unavailable,
    }
}

fn parse_size(line: &[u8]) -> Option<u64> {
    let text = line.get(4..)?;
    let digits = text
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .map_or(text, |end| &text[..end]);
    if digits.is_empty() {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn parse_pasv(line: &[u8]) -> Result<u16, Error> {
    let start = line
        .iter()
        .position(|byte| *byte == b'(')
        .ok_or(Error::Unavailable)?;
    let end = line
        .iter()
        .rposition(|byte| *byte == b')')
        .ok_or(Error::Unavailable)?;
    if end <= start + 1 {
        return Err(Error::Unavailable);
    }
    let mut numbers = [0u16; 6];
    let mut parts = line[start + 1..end].split(|byte| *byte == b',');
    for number in &mut numbers {
        let part = parts.next().ok_or(Error::Unavailable)?;
        if part.is_empty() || part.len() > 3 || !part.iter().all(u8::is_ascii_digit) {
            return Err(Error::Unavailable);
        }
        let value: u16 = std::str::from_utf8(part)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(Error::Unavailable)?;
        if value > 255 {
            return Err(Error::Unavailable);
        }
        *number = value;
    }
    if parts.next().is_some() {
        return Err(Error::Unavailable);
    }
    Ok(numbers[4] * 256 + numbers[5])
}

fn parse_epsv(line: &[u8]) -> Result<u16, Error> {
    let start = line
        .iter()
        .position(|byte| *byte == b'(')
        .ok_or(Error::Unavailable)?;
    let end = line
        .iter()
        .rposition(|byte| *byte == b')')
        .ok_or(Error::Unavailable)?;
    let inner = line.get(start + 1..end).ok_or(Error::Unavailable)?;
    let port = inner
        .strip_prefix(b"|||")
        .and_then(|value| value.strip_suffix(b"|"))
        .ok_or(Error::Unavailable)?;
    if port.is_empty() || port.len() > 5 || !port.iter().all(u8::is_ascii_digit) {
        return Err(Error::Unavailable);
    }
    let port: u16 = std::str::from_utf8(port)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(Error::Unavailable)?;
    if port == 0 {
        return Err(Error::Unavailable);
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_replies_keep_only_the_port() {
        assert_eq!(
            parse_pasv(b"227 Entering Passive Mode (203,0,113,7,200,10)"),
            Ok(200 * 256 + 10)
        );
        assert_eq!(
            parse_pasv(b"227 Entering Passive Mode (127,0,0,1,4,1)"),
            Ok(1025)
        );
        for line in [
            b"227 Entering Passive Mode".as_slice(),
            b"227 Entering Passive Mode ()".as_slice(),
            b"227 Entering Passive Mode (1,2,3,4,5)".as_slice(),
            b"227 Entering Passive Mode (1,2,3,4,5,6,7)".as_slice(),
            b"227 Entering Passive Mode (1,2,3,4,256,1)".as_slice(),
            b"227 Entering Passive Mode (1,2,3,4,x,1)".as_slice(),
        ] {
            assert_eq!(parse_pasv(line), Err(Error::Unavailable), "{line:?}");
        }
    }

    #[test]
    fn extended_passive_replies_are_parsed() {
        assert_eq!(
            parse_epsv(b"229 Entering Extended Passive Mode (|||6446|)"),
            Ok(6446)
        );
        for line in [
            b"229 Entering Extended Passive Mode".as_slice(),
            b"229 Entering Extended Passive Mode (|||0|)".as_slice(),
            b"229 Entering Extended Passive Mode (|||abc|)".as_slice(),
            b"229 Entering Extended Passive Mode (|||1|2|)".as_slice(),
        ] {
            assert_eq!(parse_epsv(line), Err(Error::Unavailable), "{line:?}");
        }
    }

    #[test]
    fn size_replies_are_parsed_without_remote_text() {
        assert_eq!(parse_size(b"213 12345"), Some(12345));
        assert_eq!(parse_size(b"213 12345\r"), Some(12345));
        assert_eq!(parse_size(b"213 "), None);
        assert_eq!(parse_size(b"213 nope"), None);
    }

    #[test]
    fn control_reply_codes_are_strict() {
        assert_eq!(reply_code(b"220 ready"), Ok(220));
        assert_eq!(reply_code(b"220"), Ok(220));
        assert_eq!(reply_code(b"22"), Err(Error::Unavailable));
        assert_eq!(reply_code(b"2x0 ready"), Err(Error::Unavailable));
    }

    #[test]
    fn status_mapping_never_keeps_remote_text() {
        for code in [421, 425, 426, 450, 451, 452, 503, 999] {
            assert_eq!(reply_error(code), Error::Unavailable);
        }
        assert_eq!(reply_error(530), Error::AuthenticationFailed);
        assert_eq!(reply_error(550), Error::NotFound);
        assert_eq!(reply_error(553), Error::PermissionDenied);
        for code in [500, 501, 502, 504] {
            assert_eq!(reply_error(code), Error::Unsupported);
        }
    }
}
