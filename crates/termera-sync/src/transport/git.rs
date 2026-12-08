// SPDX-License-Identifier: GPL-3.0-only

use std::{path::PathBuf, process::Stdio, time::Instant};

use termera_domain::{CapabilityFuture, Error, RequestContext};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_util::sync::CancellationToken;

use super::{RevisionStore, checked_revisions, io_error};
use crate::revision::{MAX_REVISION_BYTES, MAX_REVISIONS, RevisionId};

const MAX_GIT_OUTPUT: usize = 64 * 1024;

/// Append-only revisions committed to a Git checkout and pushed to its upstream.
///
/// The checkout must belong to Termera and have the configured remote and
/// branch. Git credentials stay in the user's normal Git configuration; the
/// adapter never puts secrets on the command line and disables interactive
/// prompts. Repository hooks are skipped with `--no-verify`.
pub struct GitRevisionStore {
    checkout: PathBuf,
    directory: String,
    remote: String,
    branch: String,
    cancel: CancellationToken,
}

impl GitRevisionStore {
    pub fn new(
        checkout: impl Into<PathBuf>,
        directory: &str,
        remote: &str,
        branch: &str,
        cancel: CancellationToken,
    ) -> Result<Self, Error> {
        validate_directory(directory)?;
        validate_remote(remote)?;
        validate_branch(branch)?;
        Ok(Self {
            checkout: checkout.into(),
            directory: directory.to_owned(),
            remote: remote.to_owned(),
            branch: branch.to_owned(),
            cancel,
        })
    }

    fn directory_path(&self) -> PathBuf {
        self.checkout.join(&self.directory)
    }

    fn revision_path(&self, revision: RevisionId) -> PathBuf {
        self.directory_path().join(revision.file_name())
    }

    fn relative(&self, revision: RevisionId) -> String {
        format!("{}/{}", self.directory, revision.file_name())
    }

    async fn pull(&self, request: RequestContext<'_>) -> Result<(), Error> {
        let branch = self.branch.clone();
        let remote = self.remote.clone();
        self.run(
            request,
            &[
                "pull",
                "--ff-only",
                "--quiet",
                remote.as_str(),
                branch.as_str(),
            ],
            false,
        )
        .await
        .map(|_| ())
    }

    async fn push(&self, request: RequestContext<'_>) -> Result<(), Error> {
        let target = format!("HEAD:refs/heads/{}", self.branch);
        let remote = self.remote.clone();
        self.run(
            request,
            &[
                "push",
                "--no-verify",
                "--quiet",
                remote.as_str(),
                target.as_str(),
            ],
            false,
        )
        .await
        .map(|_| ())
    }

    async fn run(
        &self,
        request: RequestContext<'_>,
        args: &[&str],
        capture_stdout: bool,
    ) -> Result<Vec<u8>, Error> {
        request.check()?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.checkout)
            .arg("--no-pager")
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .stdin(Stdio::null())
            .stdout(if capture_stdout {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Error::Unsupported,
            std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
            _ => Error::Unavailable,
        })?;
        let budget = request.deadline().saturating_duration_since(Instant::now());
        let output = tokio::select! {
            _ = self.cancel.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout(budget, child.wait_with_output()) => match result {
                Ok(Ok(output)) => output,
                Ok(Err(error)) => return Err(io_error(error)),
                Err(_) => return Err(Error::DeadlineExceeded),
            },
        };
        if output.stdout.len() > MAX_GIT_OUTPUT || output.stderr.len() > MAX_GIT_OUTPUT {
            return Err(Error::ResourceExhausted);
        }
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(git_error(&String::from_utf8_lossy(&output.stderr)))
    }
}

impl RevisionStore for GitRevisionStore {
    fn list<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<RevisionId>> {
        Box::pin(async move {
            request.check()?;
            match self.pull(request).await {
                Ok(()) | Err(Error::Conflict) => {}
                Err(error) => return Err(error),
            }
            let mut entries = match tokio::fs::read_dir(self.directory_path()).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Vec::new());
                }
                Err(error) => return Err(io_error(error)),
            };
            let mut revisions = Vec::new();
            while let Some(entry) = entries.next_entry().await.map_err(io_error)? {
                request.check()?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if let Ok(revision) = RevisionId::parse_name(name) {
                    revisions.push(revision);
                }
                if revisions.len() > MAX_REVISIONS {
                    return Err(Error::ResourceExhausted);
                }
            }
            checked_revisions(revisions)
        })
    }

    fn read<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: &'a RevisionId,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            let file = tokio::fs::File::open(self.revision_path(*revision))
                .await
                .map_err(io_error)?;
            let mut bytes = Vec::new();
            file.take((MAX_REVISION_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(io_error)?;
            if bytes.len() > MAX_REVISION_BYTES {
                return Err(Error::ResourceExhausted);
            }
            Ok(bytes)
        })
    }

    fn create<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: RevisionId,
        bytes: Vec<u8>,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            if bytes.is_empty() || bytes.len() > MAX_REVISION_BYTES {
                return Err(Error::ResourceExhausted);
            }
            tokio::fs::create_dir_all(self.directory_path())
                .await
                .map_err(io_error)?;
            let path = self.revision_path(revision);
            match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await
            {
                Ok(mut file) => {
                    let result = async {
                        tokio::io::AsyncWriteExt::write_all(&mut file, &bytes)
                            .await
                            .map_err(io_error)?;
                        file.sync_all().await.map_err(io_error)?;
                        Ok(())
                    }
                    .await;
                    drop(file);
                    if let Err(error) = result {
                        let _ = tokio::fs::remove_file(&path).await;
                        return Err(error);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing = tokio::fs::read(&path).await.map_err(io_error)?;
                    if existing != bytes {
                        return Err(Error::Conflict);
                    }
                }
                Err(error) => return Err(io_error(error)),
            }

            let relative = self.relative(revision);
            self.run(request, &["add", "--", relative.as_str()], false)
                .await?;
            let status = self
                .run(
                    request,
                    &["status", "--porcelain", "--", relative.as_str()],
                    true,
                )
                .await?;
            if !status.is_empty() {
                let message = format!("sync revision {}", revision.file_name());
                self.run(
                    request,
                    &[
                        "-c",
                        "user.name=Termera",
                        "-c",
                        "user.email=termera@localhost",
                        "-c",
                        "commit.gpgsign=false",
                        "commit",
                        "--no-verify",
                        "--quiet",
                        "-m",
                        message.as_str(),
                        "--",
                        relative.as_str(),
                    ],
                    false,
                )
                .await?;
            }
            match self.push(request).await {
                Ok(()) => Ok(()),
                Err(Error::Conflict) => {
                    self.run(
                        request,
                        &[
                            "pull",
                            "--rebase",
                            "--quiet",
                            "--autostash",
                            self.remote.as_str(),
                            self.branch.as_str(),
                        ],
                        false,
                    )
                    .await?;
                    self.push(request).await
                }
                Err(error) => Err(error),
            }
        })
    }
}

fn validate_directory(directory: &str) -> Result<(), Error> {
    if directory.is_empty()
        || directory.len() > 64
        || !directory
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || directory == "."
        || directory == ".."
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn validate_remote(remote: &str) -> Result<(), Error> {
    if remote.is_empty()
        || remote.len() > 64
        || remote.starts_with('-')
        || !remote
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn validate_branch(branch: &str) -> Result<(), Error> {
    let valid = !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with('-')
        && !branch.starts_with('.')
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.ends_with(".lock")
        && !branch.contains('\\')
        && branch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'));
    valid.then_some(()).ok_or(Error::InvalidInput)
}

fn git_error(stderr: &str) -> Error {
    let stderr = stderr.to_ascii_lowercase();
    if stderr.contains("authentication failed")
        || stderr.contains("could not read username")
        || stderr.contains("permission denied (publickey")
        || stderr.contains("terminal prompts disabled")
    {
        Error::AuthenticationFailed
    } else if stderr.contains("non-fast-forward")
        || stderr.contains("rejected")
        || stderr.contains("failed to push")
    {
        Error::Conflict
    } else if stderr.contains("not a git repository")
        || stderr.contains("no such remote")
        || stderr.contains("not a valid branch")
    {
        Error::InvalidInput
    } else {
        Error::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_repository_arguments() {
        assert!(validate_directory("termera-sync").is_ok());
        for invalid in ["", "..", ".", "a/b", "a\\b", "-dir", "a b"] {
            assert_eq!(validate_directory(invalid), Err(Error::InvalidInput));
        }
        for invalid in ["", "-origin", "a b", "a/b"] {
            assert_eq!(validate_remote(invalid), Err(Error::InvalidInput));
        }
        assert!(validate_branch("task/sync").is_ok());
        for invalid in [
            "", "-branch", ".branch", "/branch", "branch/", "a..b", "a//b", "a.lock", "a\\b", "a b",
        ] {
            assert_eq!(
                validate_branch(invalid),
                Err(Error::InvalidInput),
                "{invalid}"
            );
        }
    }

    #[test]
    fn classifies_git_failures_without_leaking_output() {
        assert_eq!(
            git_error("fatal: Authentication failed for 'https://example'"),
            Error::AuthenticationFailed
        );
        assert_eq!(
            git_error(" ! [rejected] main -> main (non-fast-forward)"),
            Error::Conflict
        );
        assert_eq!(
            git_error("fatal: not a git repository"),
            Error::InvalidInput
        );
        assert_eq!(git_error("fatal: unable to access"), Error::Unavailable);
    }
}
