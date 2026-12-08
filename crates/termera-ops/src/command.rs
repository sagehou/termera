// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io::{self, Read},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use termera_domain::Error;

/// Default deadline for one local system command.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum bytes retained from each command stream.
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READER_WAIT: Duration = Duration::from_secs(2);

/// The observable result of one bounded command invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub status: Option<i32>,
    pub output_truncated: bool,
}

impl CommandOutput {
    pub fn succeeded(&self) -> bool {
        self.status == Some(0)
    }

    /// Whether stderr or the exit status reports an authorization failure.
    pub fn permission_denied(&self) -> bool {
        if matches!(self.status, Some(77) | Some(126)) {
            return true;
        }
        let text = self.stderr.to_ascii_lowercase();
        [
            "permission denied",
            "operation not permitted",
            "must be root",
            "are you root",
            "not authorized",
            "access denied",
        ]
        .iter()
        .any(|needle| text.contains(needle))
    }
}

/// Runs a fixed argument vector without a shell.
///
/// Implementations must not interpret the program or arguments through a shell,
/// must honor `cancelled` while waiting, and must kill the child at `timeout`.
pub trait CommandRunner: Send + Sync {
    fn run(
        &self,
        program: &str,
        arguments: &[&str],
        timeout: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CommandOutput, Error>;
}

/// The production runner used by host monitoring and firewall adapters.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(
        &self,
        program: &str,
        arguments: &[&str],
        timeout: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CommandOutput, Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let timeout = timeout.max(POLL_INTERVAL);
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(spawn_error)?;
        let stdout = child.stdout.take().ok_or(Error::Internal)?;
        let stderr = child.stderr.take().ok_or(Error::Internal)?;

        let (stdout_sender, stdout_receiver) = mpsc::channel();
        let stdout_reader = thread::spawn(move || {
            let _ = stdout_sender.send(read_bounded(stdout));
        });
        let (stderr_sender, stderr_receiver) = mpsc::channel();
        let stderr_reader = thread::spawn(move || {
            let _ = stderr_sender.send(read_bounded(stderr));
        });

        let started = Instant::now();
        let status = loop {
            if cancelled() {
                stop(&mut child, &stdout_reader, &stderr_reader);
                return Err(Error::Cancelled);
            }
            if started.elapsed() >= timeout {
                stop(&mut child, &stdout_reader, &stderr_reader);
                return Err(Error::DeadlineExceeded);
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(POLL_INTERVAL),
                Err(_) => {
                    stop(&mut child, &stdout_reader, &stderr_reader);
                    return Err(Error::Unavailable);
                }
            }
        };

        let stdout = stdout_receiver
            .recv_timeout(READER_WAIT)
            .unwrap_or_default();
        let stderr = stderr_receiver
            .recv_timeout(READER_WAIT)
            .unwrap_or_default();
        let _ = stdout_reader.join();
        let _ = stderr_reader.join();

        Ok(CommandOutput {
            output_truncated: stdout.truncated || stderr.truncated,
            stdout: stdout.text,
            stderr: stderr.text,
            status: status.code(),
        })
    }
}

fn spawn_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::NotFound => Error::Unsupported,
        io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    }
}

fn stop(
    child: &mut Child,
    stdout_reader: &thread::JoinHandle<()>,
    stderr_reader: &thread::JoinHandle<()>,
) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = stdout_reader.join();
    let _ = stderr_reader.join();
}

#[derive(Default)]
struct BoundedText {
    text: String,
    truncated: bool,
}

fn read_bounded(mut reader: impl Read) -> BoundedText {
    let mut result = BoundedText::default();
    let mut buffer = [0u8; 8 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let remaining = MAX_COMMAND_OUTPUT_BYTES.saturating_sub(result.text.len());
                if remaining == 0 {
                    result.truncated = true;
                    continue;
                }
                let keep = read.min(remaining);
                result
                    .text
                    .push_str(&String::from_utf8_lossy(&buffer[..keep]));
                if keep < read {
                    result.truncated = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn bounded_reads_report_truncation() {
        let input = vec![b'a'; MAX_COMMAND_OUTPUT_BYTES + 8];
        let output = read_bounded(Cursor::new(input));
        assert!(output.truncated);
        assert_eq!(output.text.len(), MAX_COMMAND_OUTPUT_BYTES);
        assert_eq!(output.text.as_bytes()[0], b'a');
    }

    #[test]
    fn permission_failures_are_recognized() {
        let denied = CommandOutput {
            stdout: String::new(),
            stderr: "ERROR: You must be root to run this command.".to_string(),
            status: Some(1),
            output_truncated: false,
        };
        assert!(denied.permission_denied());
        assert!(!denied.succeeded());

        let missing = CommandOutput {
            stdout: String::new(),
            stderr: "ERROR: not found".to_string(),
            status: Some(1),
            output_truncated: false,
        };
        assert!(!missing.permission_denied());
    }

    #[cfg(unix)]
    #[test]
    fn the_system_runner_captures_output_and_honors_cancellation() {
        let runner = SystemRunner;
        let never = || false;
        let output = runner
            .run("sh", &["-c", "printf ok"], Duration::from_secs(2), &never)
            .unwrap();
        assert!(output.succeeded());
        assert_eq!(output.stdout, "ok");

        let cancel = || true;
        assert_eq!(
            runner.run("sh", &["-c", "printf no"], Duration::from_secs(2), &cancel),
            Err(Error::Cancelled)
        );

        let timed = || false;
        assert_eq!(
            runner.run("sh", &["-c", "sleep 5"], Duration::from_millis(50), &timed),
            Err(Error::DeadlineExceeded)
        );
    }
}
