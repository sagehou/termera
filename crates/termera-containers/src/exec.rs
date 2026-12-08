// SPDX-License-Identifier: GPL-3.0-only

//! Bounded interactive exec sessions.

use std::fmt;

use termera_domain::Error;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::validate::valid_dns_label;

use crate::stream::{CANCEL_POLL_INTERVAL, StreamActivity, StreamControl};

/// Maximum arguments in one exec command.
pub const MAX_EXEC_ARGS: usize = 64;
/// Maximum bytes in one exec argument.
pub const MAX_EXEC_ARG_BYTES: usize = 4096;
/// Maximum bytes across all exec arguments.
pub const MAX_EXEC_TOTAL_BYTES: usize = 32 * 1024;
/// Maximum bytes in one stdin write.
pub const MAX_EXEC_CHUNK_BYTES: usize = 64 * 1024;
/// Queued stdin chunks before a writer receives backpressure.
pub const EXEC_INPUT_QUEUE: usize = 8;
/// Queued output chunks before a reader receives backpressure.
pub const EXEC_OUTPUT_QUEUE: usize = 8;

/// The command and terminal settings of an exec session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecRequest {
    command: Vec<String>,
    tty: bool,
    stdin: bool,
    container: Option<String>,
}

impl ExecRequest {
    /// Validate a command. Arguments are sent verbatim and never shell-split.
    pub fn new(command: impl IntoIterator<Item = String>) -> Result<Self, Error> {
        let command: Vec<String> = command.into_iter().collect();
        if command.is_empty() || command.len() > MAX_EXEC_ARGS {
            return Err(Error::InvalidInput);
        }
        let mut total = 0_usize;
        for argument in &command {
            if argument.len() > MAX_EXEC_ARG_BYTES || argument.contains('\0') {
                return Err(Error::InvalidInput);
            }
            total = total.saturating_add(argument.len());
        }
        if total > MAX_EXEC_TOTAL_BYTES {
            return Err(Error::ResourceExhausted);
        }
        Ok(Self {
            command,
            tty: false,
            stdin: false,
            container: None,
        })
    }

    pub fn with_tty(mut self, tty: bool) -> Self {
        self.tty = tty;
        self
    }

    pub fn with_stdin(mut self, stdin: bool) -> Self {
        self.stdin = stdin;
        self
    }

    pub fn command(&self) -> &[String] {
        &self.command
    }

    pub const fn tty(&self) -> bool {
        self.tty
    }

    pub const fn stdin(&self) -> bool {
        self.stdin
    }

    /// Select one container of a multi-container pod. A runtime connection
    /// refuses it because a container is already the target.
    pub fn with_container(mut self, container: impl Into<String>) -> Result<Self, Error> {
        let container = container.into();
        if !valid_dns_label(&container) {
            return Err(Error::InvalidInput);
        }
        self.container = Some(container);
        Ok(self)
    }

    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }
}

/// Which output stream an exec chunk came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecStreamKind {
    Stdout,
    Stderr,
}

impl ExecStreamKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// Deliver one bounded output chunk with backpressure and cancellation.
pub(crate) async fn send_chunk(
    output: &mpsc::Sender<Result<ExecChunk, Error>>,
    stream: ExecStreamKind,
    bytes: Vec<u8>,
    activity: &StreamActivity,
) -> Result<(), Error> {
    let mut item = Ok(ExecChunk { stream, bytes });
    loop {
        activity.check()?;
        match output.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(returned)) => {
                item = returned;
                tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Cancelled),
        }
    }
}

/// One bounded chunk of exec output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecChunk {
    pub stream: ExecStreamKind,
    pub bytes: Vec<u8>,
}

impl ExecChunk {
    pub fn text(&self) -> Result<&str, Error> {
        std::str::from_utf8(&self.bytes).map_err(|_| Error::InvalidInput)
    }
}

/// A live interactive session.
///
/// Input is queued behind a bounded channel, output is delivered in bounded
/// chunks, and every wait re-checks the caller's cancellation token and
/// deadline. Dropping the session aborts its worker and closes the transport.
pub struct ExecSession {
    activity: StreamActivity,
    input: mpsc::Sender<Vec<u8>>,
    output: mpsc::Receiver<Result<ExecChunk, Error>>,
    exit: Option<oneshot::Receiver<Result<i32, Error>>>,
    task: JoinHandle<()>,
}

impl ExecSession {
    pub(crate) fn new(
        activity: StreamActivity,
        input: mpsc::Sender<Vec<u8>>,
        output: mpsc::Receiver<Result<ExecChunk, Error>>,
        exit: oneshot::Receiver<Result<i32, Error>>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            activity,
            input,
            output,
            exit: Some(exit),
            task,
        }
    }

    pub fn control(&self) -> &StreamControl {
        self.activity.control()
    }

    pub fn cancel(&self) {
        self.activity.control().cancel();
    }

    /// Queue one chunk on stdin. The queued bytes are bounded and the write
    /// observes cancellation and the deadline.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > MAX_EXEC_CHUNK_BYTES {
            return Err(Error::ResourceExhausted);
        }
        self.activity.check()?;
        let mut item = bytes.to_vec();
        loop {
            self.activity.check()?;
            match self.input.try_send(item) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    item = returned;
                    tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Err(Error::Cancelled);
                }
            }
        }
    }

    /// End the stdin stream. Later writes fail because the session has no input.
    pub fn close_stdin(&mut self) {
        let (sender, _receiver) = mpsc::channel(1);
        let previous = std::mem::replace(&mut self.input, sender);
        drop(previous);
    }

    /// Wait for the next output chunk. `None` means the process ended.
    pub async fn next(&mut self) -> Result<Option<ExecChunk>, Error> {
        self.activity.check()?;
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                item = self.output.recv() => {
                    return match item {
                        None => Ok(None),
                        Some(Ok(chunk)) => Ok(Some(chunk)),
                        Some(Err(error)) => Err(self.activity.error(error)),
                    };
                }
                _ = tick.tick() => self.activity.check()?,
            }
        }
    }

    /// Release the session normally after its output ended.
    pub fn finish(&mut self) {
        self.activity.complete();
    }

    /// Wait for the process exit code.
    pub async fn wait(&mut self) -> Result<i32, Error> {
        let Some(exit) = self.exit.take() else {
            return Err(Error::Internal);
        };
        self.activity.check()?;
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        tokio::pin!(exit);
        loop {
            tokio::select! {
                result = &mut exit => {
                    return match result {
                        Ok(Ok(code)) => Ok(code),
                        Ok(Err(error)) => Err(self.activity.error(error)),
                        Err(_) => Err(self.activity.error(Error::Unavailable)),
                    };
                }
                _ = tick.tick() => self.activity.check()?,
            }
        }
    }
}

impl Drop for ExecSession {
    fn drop(&mut self) {
        if !self.activity.is_completed() {
            self.activity.abandon();
        }
        self.task.abort();
    }
}

impl fmt::Debug for ExecSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExecSession")
            .field("activity", &self.activity)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::CancelHandle;
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    fn activity() -> StreamActivity {
        let cancel: CancelHandle = Arc::new(|| {});
        StreamActivity::new(
            StreamControl::new(),
            Instant::now() + Duration::from_secs(30),
            cancel,
        )
    }

    fn echo_session() -> ExecSession {
        let activity = activity();
        let (input, mut input_rx) = mpsc::channel::<Vec<u8>>(EXEC_INPUT_QUEUE);
        let (output, output_rx) = mpsc::channel::<Result<ExecChunk, Error>>(EXEC_OUTPUT_QUEUE);
        let (exit, exit_rx) = oneshot::channel::<Result<i32, Error>>();
        let worker = activity.clone();
        let task = tokio::spawn(async move {
            while let Some(bytes) = input_rx.recv().await {
                if output
                    .send(Ok(ExecChunk {
                        stream: ExecStreamKind::Stdout,
                        bytes,
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let _ = exit.send(Ok(0));
            worker.complete();
        });
        ExecSession::new(activity, input, output_rx, exit_rx, task)
    }

    #[tokio::test]
    async fn commands_are_validated_before_a_session_opens() {
        let empty = ExecRequest::new(Vec::new());
        assert_eq!(empty.err(), Some(Error::InvalidInput));
        let nul = ExecRequest::new(vec!["sh".into(), "a\0b".into()]);
        assert_eq!(nul.err(), Some(Error::InvalidInput));
        let too_many = ExecRequest::new((0..=MAX_EXEC_ARGS).map(|index| index.to_string()));
        assert_eq!(too_many.err(), Some(Error::InvalidInput));
        let long = ExecRequest::new(vec!["x".repeat(MAX_EXEC_TOTAL_BYTES + 1)]);
        assert_eq!(long.err(), Some(Error::InvalidInput));

        let request = ExecRequest::new(vec!["sh".into(), "-c".into(), "id".into()])
            .unwrap()
            .with_tty(true)
            .with_stdin(true);
        assert_eq!(request.command().len(), 3);
        assert!(request.tty());
        assert!(request.stdin());
    }

    #[tokio::test]
    async fn input_is_echoed_in_bounded_chunks_and_the_exit_code_is_reported() {
        let mut session = echo_session();
        session.write(b"hello").await.unwrap();
        let chunk = session.next().await.unwrap().unwrap();
        assert_eq!(chunk.text().unwrap(), "hello");
        assert_eq!(chunk.stream, ExecStreamKind::Stdout);
        session.close_stdin();
        assert_eq!(session.next().await.unwrap(), None);
        assert_eq!(session.wait().await.unwrap(), 0);
        let oversized = vec![0_u8; MAX_EXEC_CHUNK_BYTES + 1];
        assert_eq!(
            session.write(&oversized).await,
            Err(Error::ResourceExhausted)
        );
        session.finish();
    }

    #[tokio::test]
    async fn cancellation_and_close_are_visible_to_the_writer() {
        let mut session = echo_session();
        session.close_stdin();
        assert_eq!(session.write(b"late").await, Err(Error::Cancelled));
        session.cancel();
        assert_eq!(session.next().await, Err(Error::Cancelled));
        assert!(format!("{session:?}").contains("ExecSession"));
    }

    #[tokio::test]
    async fn a_deadline_stops_the_wait() {
        let activity = StreamActivity::new(
            StreamControl::new(),
            Instant::now() - Duration::from_secs(1),
            Arc::new(|| {}),
        );
        let (input, _input_rx) = mpsc::channel(1);
        let (_output, output_rx) = mpsc::channel(1);
        let (_exit, exit_rx) = oneshot::channel();
        let task = tokio::spawn(async {});
        let mut session = ExecSession::new(activity, input, output_rx, exit_rx, task);
        assert_eq!(session.next().await, Err(Error::DeadlineExceeded));
        assert_eq!(session.wait().await, Err(Error::DeadlineExceeded));
    }
}
