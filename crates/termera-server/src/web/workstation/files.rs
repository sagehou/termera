// SPDX-License-Identifier: GPL-3.0-only

use super::{ApiError, Web, Workstation};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};
use termera_core::domain::{
    CapabilityFuture, Error, Owner, RequestContext, Store,
    files::{FileKind, FileName, FilePath, FileProvider, FileReader, MAX_READ_BYTES},
};
use termera_protocols::ssh::{SftpFiles, SshOptions};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const LIMIT: usize = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(60);

pub(super) fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/files/{profile}/{ticket}", post(transfer))
        .route("/transfers/{ticket}", delete(cancel))
}

struct Slot<'a>(&'a Workstation, Owner, CancellationToken);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.2.cancel();
        if let Ok(mut transfers) = self.0.transfers.lock() {
            transfers.remove(&self.1);
        }
    }
}

async fn cancel(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(ticket): Path<String>,
) -> Result<StatusCode, ApiError> {
    let owner = web.http_owner(&headers)?;
    let transfers = web
        .service()?
        .transfers
        .lock()
        .map_err(|_| Error::Internal)?;
    let (_, stop) = transfers
        .get(&owner)
        .filter(|(id, _)| *id == ticket)
        .ok_or(Error::NotFound)?;
    stop.cancel();
    Ok(StatusCode::NO_CONTENT)
}

async fn transfer(
    State(web): State<Arc<Web>>,
    Path((profile, ticket)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let owner = web.http_owner(request.headers())?;
    if ticket.len() != 32 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::InvalidInput.into());
    }
    let service = web.service()?;
    let stop = web.stop.child_token();
    {
        let mut transfers = service.transfers.lock().map_err(|_| Error::Internal)?;
        if transfers.len() >= 8 || transfers.contains_key(&owner) {
            return Err(Error::ResourceExhausted.into());
        }
        transfers.insert(owner, (ticket, stop.clone()));
    }
    let _slot = Slot(service, owner, stop.clone());
    service.access(owner)?;
    let cancelled = || stop.is_cancelled();
    let context = RequestContext::new(owner, Instant::now() + BUDGET, &cancelled);
    let work = async {
        let profile = service.store.connection(context, profile.parse()?).await?;
        let files = SftpFiles::new(
            service.ssh.clone(),
            owner,
            profile,
            SshOptions::default(),
            &stop,
        )?;
        let bytes = to_bytes(request.into_body(), LIMIT + 4096)
            .await
            .map_err(|_| Error::ResourceExhausted)?;
        let end = bytes
            .iter()
            .take(4096)
            .position(|b| *b == b'\n')
            .ok_or(Error::InvalidInput)?;
        let op = serde_json::from_slice(&bytes[..end]).map_err(|_| Error::InvalidInput)?;
        execute(&files, context, &stop, op, bytes.slice(end + 1..)).await
    };
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Error::Cancelled),
        _ = tokio::time::sleep(BUDGET) => Err(Error::DeadlineExceeded),
        result = Box::pin(work) => result,
    };
    web.audit(
        "files.operation",
        Some(owner),
        None,
        result.as_ref().err().map_or("ok", |e| e.code()),
    );
    Ok(result?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    action: String,
    path: Vec<String>,
    destination: Option<Vec<String>>,
    digest: Option<String>,
}

fn path(parts: Vec<String>) -> Result<FilePath, Error> {
    if parts.len() > 64 {
        return Err(Error::InvalidInput);
    }
    let mut path = FilePath::default();
    for part in parts {
        if part.len() > 255 || part.contains(['/', '\\', ':']) || part.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        path = path.join(FileName::new(part)?);
    }
    Ok(path)
}

struct Upload(Bytes);
impl FileReader for Upload {
    fn size(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }
    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            let offset = usize::try_from(offset).map_err(|_| Error::InvalidInput)?;
            let data = self.0.get(offset..).ok_or(Error::InvalidInput)?;
            Ok(data[..data.len().min(limit.get() as usize)].to_vec())
        })
    }
}

fn digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(encoded, "{byte:02x}").expect("writing into String");
    }
    encoded
}

async fn execute(
    files: &SftpFiles,
    request: RequestContext<'_>,
    stop: &CancellationToken,
    op: Operation,
    data: Bytes,
) -> Result<Response, Error> {
    let target = path(op.path)?;
    if data.len() > LIMIT {
        return Err(Error::ResourceExhausted);
    }
    if op.action != "upload" && !data.is_empty() {
        return Err(Error::InvalidInput);
    }
    match op.action.as_str() {
        "list" => {
            let mut reader = files.open_directory(request, &target).await?;
            let mut rows = Vec::new();
            for _ in 0..16 {
                let page = reader.next_page(request).await?;
                for item in page.entries {
                    let Some(name) = item.name.as_os_str().to_str() else {
                        continue;
                    };
                    rows.push(json!({
                        "name": name, "size": item.size,
                        "directory": item.kind == FileKind::Directory,
                        "regular": item.kind == FileKind::File,
                    }));
                }
                if !page.has_more {
                    return Ok(Json(rows).into_response());
                }
            }
            return Err(Error::ResourceExhausted);
        }
        "mkdir" => files.create_directory(request, &target).await?,
        "rename" => {
            files
                .rename_new(
                    request,
                    &target,
                    &path(op.destination.ok_or(Error::InvalidInput)?)?,
                )
                .await?
        }
        "remove" => files.remove_file(request, &target).await?,
        "rmdir" => files.remove_directory(request, &target).await?,
        "upload" => {
            let hash = digest(&data);
            if op.digest.as_ref() != Some(&hash) {
                return Err(Error::SourceChanged);
            }
            let mut source = Upload(data);
            files
                .upload_new_file(request, &target, &mut source, stop, watch::channel(0).0)
                .await?;
            return Ok(Json(json!({"digest":hash})).into_response());
        }
        "download" | "preview" => {
            let mut file = files.open_read(request, &target).await?;
            let size = file.size().ok_or(Error::Unsupported)?;
            let preview = op.action == "preview";
            let cap = if preview {
                MAX_READ_BYTES as usize
            } else {
                LIMIT
            };
            if size > cap as u64 {
                return Err(Error::ResourceExhausted);
            }
            let mut bytes = Vec::with_capacity(size as usize);
            while bytes.len() < size as usize {
                let limit = NonZeroU32::new((size as u32 - bytes.len() as u32).min(MAX_READ_BYTES))
                    .ok_or(Error::InvalidInput)?;
                let part = file.read_range(request, bytes.len() as u64, limit).await?;
                if part.is_empty() || part.len() > limit.get() as usize {
                    return Err(Error::SourceChanged);
                }
                bytes.extend(part);
            }
            // A growing file is not a complete preview, even at the exact cap.
            if preview
                && !file
                    .read_range(request, size, NonZeroU32::MIN)
                    .await?
                    .is_empty()
            {
                return Err(Error::SourceChanged);
            }
            return Ok(([("x-content-sha256", digest(&bytes))], bytes).into_response());
        }
        _ => return Err(Error::InvalidInput),
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_relative_components_are_accepted() {
        for invalid in ["", "..", ".", "a/b", "a\\b", "C:", "a\0b", "a\nb"] {
            assert_eq!(path(vec![invalid.into()]), Err(Error::InvalidInput));
        }
        assert!(path(vec!["資料".into(), "file.txt".into()]).is_ok());
        assert!(path(vec!["x".into(); 65]).is_err());
    }
}
