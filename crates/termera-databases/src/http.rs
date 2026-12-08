// SPDX-License-Identifier: GPL-3.0-only

//! Bounded HTTP transport for the rqlite and Elasticsearch adapters.

use std::{path::Path, time::Duration};

use reqwest::{
    Client, Method, Response, StatusCode, Url,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE},
    redirect::Policy,
};
use termera_domain::Error;

use crate::{CANCEL_POLL_INTERVAL, DatabaseTls, QueryActivity};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_BYTES: usize = 1024 * 1024;

pub(crate) struct HttpClient {
    client: Client,
    scheme: &'static str,
}

impl HttpClient {
    pub(crate) fn new(tls: DatabaseTls, root: Option<&Path>) -> Result<Self, Error> {
        if tls == DatabaseTls::Disabled && root.is_some() {
            return Err(Error::InvalidInput);
        }
        let config = crate::tls::client_config(root)?;
        let client = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .tls_backend_preconfigured(config)
            .build()
            .map_err(|_| Error::Internal)?;
        Ok(Self {
            client,
            scheme: match tls {
                DatabaseTls::Disabled => "http",
                DatabaseTls::Required => "https",
            },
        })
    }

    pub(crate) fn url(&self, host: &str, port: u16, path: &str) -> Result<Url, Error> {
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        Url::parse(&format!("{}://{}:{}{}", self.scheme, host, port, path))
            .map_err(|_| Error::InvalidInput)
    }

    pub(crate) async fn request(
        &self,
        method: Method,
        url: Url,
        body: Option<String>,
        content_type: &'static str,
        auth: Option<(&str, &str)>,
        activity: &QueryActivity,
    ) -> Result<Response, Error> {
        let mut request = self
            .client
            .request(method, url)
            .header(ACCEPT_ENCODING, "identity");
        if let Some((username, secret)) = auth {
            request = request.basic_auth(username, Some(secret));
        }
        if let Some(body) = body {
            request = request.header(CONTENT_TYPE, content_type).body(body);
        }
        let mut future = Box::pin(request.send());
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                result = &mut future => return result.map_err(http_error),
                _ = tick.tick() => activity.check()?,
            }
        }
    }
}

pub(crate) async fn read_body(
    mut response: Response,
    limit: usize,
    activity: &QueryActivity,
) -> Result<Vec<u8>, Error> {
    if response
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|encoding| !encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(Error::Unsupported);
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Error::ResourceExhausted);
    }
    let mut bytes = Vec::new();
    let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
    loop {
        let next = response.chunk();
        tokio::pin!(next);
        let chunk = tokio::select! {
            result = &mut next => result.map_err(http_error)?,
            _ = tick.tick() => {
                activity.check()?;
                continue;
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        activity.check()?;
        if chunk.len() > limit - bytes.len() {
            return Err(Error::ResourceExhausted);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn read_error_body(
    response: Response,
    activity: &QueryActivity,
) -> Result<Vec<u8>, Error> {
    read_body(response, MAX_ERROR_BYTES, activity).await
}

pub(crate) fn http_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::DeadlineExceeded
    } else {
        Error::Unavailable
    }
}

pub(crate) fn status_error(status: StatusCode) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::AuthenticationFailed,
        StatusCode::FORBIDDEN => Error::PermissionDenied,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED | StatusCode::LOCKED => {
            Error::Conflict
        }
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => Error::Unsupported,
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::INSUFFICIENT_STORAGE => {
            Error::ResourceExhausted
        }
        StatusCode::TOO_MANY_REQUESTS => Error::ResourceExhausted,
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => Error::DeadlineExceeded,
        _ if status.is_server_error() => Error::Unavailable,
        _ => Error::InvalidInput,
    }
}
