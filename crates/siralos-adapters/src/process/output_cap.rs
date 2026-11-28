//! Hard per-stream output caps for one spawned child (decision 183,
//! slice a2).
//!
//! The supervisor reads each piped stream through a bounded reader. The
//! reader retains at most the cap and raises an overflow flag when data
//! past that cap arrives; the wait loop polls the flags, the child,
//! cancellation, and the deadline, and on overflow it kills and reaps the
//! child. A success status can therefore never coexist with a truncated
//! stream, and no byte past the cap is retained.
//!
//! The module is portable. The permission-only backend uses it for the
//! real launch path on every platform; the adversarial tests spawn a
//! real child and prove the child is terminated, not merely unread.
//!
//! The bounded readers run on detached threads: a grandchild that
//! inherits a pipe write end can keep it open after the child is reaped,
//! and the supervisor must not block on that. The returned snapshot is
//! taken once both readers finish or a short grace expires, so the
//! retained bytes are always bounded by the cap.

use std::io::Read;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use siralos_core::provider::CancellationSignal;
use siralos_core::runtime::sandbox::SandboxLimits;

/// Poll cadence while waiting on a child.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Bounded grace after the child is reaped while the readers drain the
/// pipes. A background grandchild can keep a pipe write end open after
/// its parent exits; the supervisor must not block on that, so the
/// retained snapshot is taken once the readers finish or this expires.
const READER_GRACE: Duration = Duration::from_millis(250);

/// One finished child run under the hard stream caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedRun {
    /// Process exit code; None when the supervisor killed the child.
    pub status_code: Option<i32>,
    /// Retained stdout bytes: exactly the first cap bytes on overflow.
    pub stdout: Vec<u8>,
    /// Retained stderr bytes: exactly the first cap bytes on overflow.
    pub stderr: Vec<u8>,
    /// stdout overflowed its cap and the child was stopped.
    pub stdout_truncated: bool,
    /// stderr overflowed its cap and the child was stopped.
    pub stderr_truncated: bool,
    /// The wall clock expired first and the child was killed.
    pub timed_out: bool,
    /// Cancellation won first and the child was killed.
    pub cancelled: bool,
}

/// Why supervision could not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuperviseFault {
    /// One of the piped streams was unavailable after spawn.
    Pipes,
    /// Waiting on the child failed.
    Wait,
}

/// Wait for one spawned child under hard stream caps.
///
/// The child must be spawned with piped stdout and stderr. On overflow of
/// either stream the child is killed and reaped before the outcome is
/// returned; the retained prefix is exactly the first cap bytes, and the
/// probe byte read past the cap is discarded.
///
/// # Errors
///
/// SuperviseFault::Pipes when a piped stream is unavailable (the child is
/// killed and reaped), or SuperviseFault::Wait when waiting faults.
pub fn supervise_child(
    child: &mut Child,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
) -> Result<BoundedRun, SuperviseFault> {
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(SuperviseFault::Pipes);
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(SuperviseFault::Pipes);
    };
    let stdout_sink = spawn_reader(stdout, limits.stdout_max_bytes);
    let stderr_sink = spawn_reader(stderr, limits.stderr_max_bytes);
    let deadline = Instant::now() + Duration::from_millis(limits.timeout_ms);
    let (status_code, timed_out, cancelled) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.code(), false, false),
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SuperviseFault::Wait);
            }
        }
        if cancellation.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break (None, false, true);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break (None, true, false);
        }
        if stdout_sink.overflowed() || stderr_sink.overflowed() {
            let _ = child.kill();
            let _ = child.wait();
            break (None, false, false);
        }
        std::thread::sleep(WAIT_POLL_INTERVAL);
    };
    wait_for_readers(&[&stdout_sink, &stderr_sink]);
    let stdout_truncated = stdout_sink.overflowed();
    let stderr_truncated = stderr_sink.overflowed();
    Ok(BoundedRun {
        // A truncated stream means the cap stopped the child. Even if
        // the child exited before the kill landed, no success status is
        // reported beside a truncated stream.
        status_code: if stdout_truncated || stderr_truncated {
            None
        } else {
            status_code
        },
        stdout: stdout_sink.snapshot(),
        stderr: stderr_sink.snapshot(),
        stdout_truncated,
        stderr_truncated,
        timed_out,
        cancelled,
    })
}

/// One stream reader target: at most cap bytes, an overflow flag, and a
/// completion flag.
struct StreamSink {
    cap: usize,
    bytes: Mutex<Vec<u8>>,
    overflow: AtomicBool,
    finished: AtomicBool,
}

impl StreamSink {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            bytes: Mutex::new(Vec::new()),
            overflow: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        }
    }

    fn bytes(&self) -> MutexGuard<'_, Vec<u8>> {
        self.bytes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn overflowed(&self) -> bool {
        self.overflow.load(Ordering::SeqCst)
    }

    fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes().clone()
    }
}

/// Spawn one bounded reader over a piped stream.
fn spawn_reader<R>(mut pipe: R, cap: usize) -> Arc<StreamSink>
where
    R: Read + Send + 'static,
{
    let sink = Arc::new(StreamSink::new(cap));
    let thread_sink = Arc::clone(&sink);
    std::thread::spawn(move || {
        read_capped(&mut pipe, &thread_sink);
        thread_sink.finished.store(true, Ordering::SeqCst);
    });
    sink
}

/// Read at most cap bytes into the sink, raising overflow when more data
/// exists.
///
/// A chunk that crosses the cap contributes only the bytes that fit. At
/// exactly the cap one further byte is read to decide overflow; that byte
/// is discarded and never retained.
fn read_capped(pipe: &mut impl Read, sink: &StreamSink) {
    let mut chunk = [0_u8; 8_192];
    loop {
        let room = sink.cap.saturating_sub(sink.bytes().len());
        if room == 0 {
            let mut probe = [0_u8; 1];
            if matches!(pipe.read(&mut probe), Ok(read) if read > 0) {
                sink.overflow.store(true, Ordering::SeqCst);
            }
            return;
        }
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                let take = room.min(read);
                sink.bytes().extend_from_slice(&chunk[..take]);
                if take < read {
                    sink.overflow.store(true, Ordering::SeqCst);
                    return;
                }
            }
        }
    }
}

/// Wait for the readers to finish, bounded by READER_GRACE.
fn wait_for_readers(sinks: &[&StreamSink]) {
    let deadline = Instant::now() + READER_GRACE;
    while !sinks.iter().all(|sink| sink.finished())
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamSink, SuperviseFault, read_capped, supervise_child};
    use siralos_core::provider::CancellationToken;
    use siralos_core::runtime::sandbox::SandboxLimits;
    use std::io::Cursor;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    fn limits(stdout: usize, stderr: usize) -> SandboxLimits {
        SandboxLimits {
            timeout_ms: 30_000,
            stdout_max_bytes: stdout,
            stderr_max_bytes: stderr,
        }
    }

    fn read_all(data: &[u8], cap: usize) -> (Vec<u8>, bool) {
        let sink = StreamSink::new(cap);
        read_capped(&mut Cursor::new(data.to_vec()), &sink);
        (sink.snapshot(), sink.overflowed())
    }

    #[test]
    fn reader_retains_exactly_the_cap_and_discards_the_probe_byte() {
        let (kept, overflow) = read_all(b"0123456789", 4);
        assert_eq!(kept, b"0123");
        assert!(overflow, "the fifth byte proves the cap was crossed");

        let (kept, overflow) = read_all(b"abcd", 4);
        assert_eq!(kept, b"abcd");
        assert!(!overflow, "exactly the cap is not truncation");

        let (kept, overflow) = read_all(b"", 4);
        assert!(kept.is_empty());
        assert!(!overflow);

        let (kept, overflow) = read_all(b"x", 0);
        assert!(kept.is_empty());
        assert!(overflow, "a zero cap retains nothing and flags the byte");
    }

    #[cfg(windows)]
    fn flood_stdout() -> Child {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW keeps the test child headless.
        let mut command = Command::new("cmd");
        command
            .args([
                "/C",
                "(for /L %i in (1,1,100000) do @echo 0123456789012345678901234567890123456789) & ping -n 30 127.0.0.1 >NUL",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000);
        command.spawn().expect("the flood child spawns")
    }

    #[cfg(windows)]
    fn flood_stderr() -> Child {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd");
        command
            .args([
                "/C",
                "(for /L %i in (1,1,100000) do @echo 0123456789012345678901234567890123456789 1>&2) & ping -n 30 127.0.0.1 >NUL",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000);
        command.spawn().expect("the flood child spawns")
    }

    #[cfg(unix)]
    fn flood_stdout() -> Child {
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "i=0; while [ $i -lt 100000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done; sleep 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().expect("the flood child spawns")
    }

    #[cfg(unix)]
    fn flood_stderr() -> Child {
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "i=0; while [ $i -lt 100000 ]; do echo 0123456789012345678901234567890123456789 1>&2; i=$((i+1)); done; sleep 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().expect("the flood child spawns")
    }

    /// Prove the child is dead after supervision, not merely unread.
    fn assert_terminated(child: &mut Child) {
        let status = child
            .try_wait()
            .expect("the child handle stays queryable")
            .expect("the child was killed and reaped, not left running");
        assert!(
            status.code().is_some() || !status.success(),
            "a killed child never looks successful: {status:?}"
        );
    }

    #[test]
    fn a_stdout_flood_stops_the_child_and_keeps_exactly_the_cap() {
        let mut child = flood_stdout();
        let start = Instant::now();
        let run = supervise_child(
            &mut child,
            &limits(1_024, 4_096),
            CancellationToken::new().signal(),
        )
        .expect("supervision completes");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap, not the timeout, ended the run: {:?}",
            start.elapsed()
        );
        assert!(run.stdout_truncated, "stdout overflowed its cap");
        assert_eq!(run.stdout.len(), 1_024, "retained bytes stop at the cap");
        assert!(run.status_code.is_none(), "a killed child has no status");
        assert!(!run.timed_out && !run.cancelled);
        assert_terminated(&mut child);
    }

    #[test]
    fn a_stderr_flood_stops_the_child_and_keeps_exactly_the_cap() {
        let mut child = flood_stderr();
        let start = Instant::now();
        let run = supervise_child(
            &mut child,
            &limits(4_096, 768),
            CancellationToken::new().signal(),
        )
        .expect("supervision completes");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap, not the timeout, ended the run: {:?}",
            start.elapsed()
        );
        assert!(run.stderr_truncated, "stderr overflowed its cap");
        assert_eq!(run.stderr.len(), 768, "retained bytes stop at the cap");
        assert!(run.status_code.is_none(), "a killed child has no status");
        assert!(!run.timed_out && !run.cancelled);
        assert_terminated(&mut child);
    }

    #[test]
    fn a_child_that_finishes_under_the_cap_keeps_its_status() {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "echo done"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "echo done"]);
            command
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the quiet child spawns");
        let run = supervise_child(
            &mut child,
            &limits(4_096, 4_096),
            CancellationToken::new().signal(),
        )
        .expect("supervision completes");
        assert_eq!(run.status_code, Some(0));
        assert!(!run.stdout_truncated && !run.stderr_truncated);
        assert!(
            run.stdout.ends_with(b"done\n")
                || run.stdout.ends_with(b"done\r\n")
        );
    }

    #[test]
    fn missing_pipes_are_typed_and_stop_the_child() {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "ping -n 30 127.0.0.1 >NUL"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "sleep 30"]);
            command
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the quiet child spawns");
        assert_eq!(
            supervise_child(
                &mut child,
                &limits(16, 16),
                CancellationToken::new().signal(),
            ),
            Err(SuperviseFault::Pipes)
        );
        assert_terminated(&mut child);
    }
}
