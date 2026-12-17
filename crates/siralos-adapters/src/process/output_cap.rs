//! Hard per-stream output caps for one spawned child (decision 183,
//! slice a2).
//!
//! The supervisor reads each piped stream through a bounded reader. The
//! reader retains at most the cap and raises an overflow flag when data
//! past that cap arrives; the wait loop polls the flags, the child,
//! cancellation, and the deadline, and on overflow it kills and reaps the
//! child. A success status can therefore never coexist with a truncated
//! stream, and no byte past the cap is retained.
//! On every termination path the supervisor also asks the platform to
//! terminate the child's process tree while the direct child still exists to
//! anchor it: `taskkill /T` on Windows with a PowerShell Toolhelp fallback
//! when the host denies `taskkill`, and a recursive `ps`/`kill` walk on
//! Unix. That tree termination is best effort; the direct child is always
//! killed and reaped, and the typed timeout/cap outcome never depends on the
//! tree helper succeeding.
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
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use siralos_core::provider::CancellationSignal;
use siralos_core::runtime::sandbox::SandboxLimits;

/// Windows `CREATE_NO_WINDOW` for the best-effort tree-termination helper.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
        terminate_child(child);
        return Err(SuperviseFault::Pipes);
    };
    let Some(stderr) = child.stderr.take() else {
        terminate_child(child);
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
                terminate_child(child);
                return Err(SuperviseFault::Wait);
            }
        }
        if cancellation.is_cancelled() {
            terminate_child(child);
            break (None, false, true);
        }
        if Instant::now() >= deadline {
            terminate_child(child);
            break (None, true, false);
        }
        if stdout_sink.overflowed() || stderr_sink.overflowed() {
            terminate_child(child);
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

/// Kill one child and its descendants, then reap the direct child.
///
/// The direct child is terminated by the platform tree helper first, while it
/// still exists for the helper to find its descendants, and then reaped by the
/// standard handle operation. The helper is best effort and its own failure
/// never hides the caller's typed timeout/cap outcome; the direct child is
/// still killed and reaped as before.
fn terminate_child(child: &mut Child) {
    terminate_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Terminate one process tree by its root process id.
#[cfg(windows)]
fn terminate_tree(pid: u32) {
    use std::os::windows::process::CommandExt as _;

    let taskkill = platform_program("System32", "taskkill.exe", "taskkill");
    let killed = Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success());
    if killed {
        return;
    }
    // Some hosts deny `taskkill` access to processes of the same account.
    // PowerShell's .NET `Process.Kill` can still terminate each descendant
    // once a Toolhelp snapshot names the tree, so the fallback retries the
    // whole tree through a short script fed on standard input.
    let script = tree_kill_script(pid);
    let encoded = base64_utf16le(&script);
    let powershell = platform_program(
        "System32\\WindowsPowerShell\\v1.0",
        "powershell.exe",
        "powershell",
    );
    let mut command = Command::new(powershell);
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if let Ok(mut child) = command.spawn() {
        let _ = child.wait();
    }
}

/// Resolve one Windows system program, falling back to the bare name.
#[cfg(windows)]
fn platform_program(
    directory: &str,
    file: &str,
    fallback: &str,
) -> std::ffi::OsString {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate =
            std::path::PathBuf::from(root).join(directory).join(file);
        if candidate.is_file() {
            return candidate.into_os_string();
        }
    }
    fallback.into()
}

/// The PowerShell tree-kill script with the root pid already substituted.
#[cfg(windows)]
fn tree_kill_script(pid: u32) -> String {
    const SOURCE: &str = r#"
$code = @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class SiralosTree {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct Entry {
        public uint Size;
        public uint Usage;
        public uint Pid;
        public IntPtr Heap;
        public uint Module;
        public uint Threads;
        public uint Parent;
        public int BasePriority;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string Name;
    }
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint pid);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool Process32FirstW(IntPtr snapshot, ref Entry entry);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool Process32NextW(IntPtr snapshot, ref Entry entry);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);
    public static void KillTree(int root) {
        var entries = new List<KeyValuePair<int, int>>();
        IntPtr snapshot = CreateToolhelp32Snapshot(2, 0);
        if (snapshot == IntPtr.Zero || snapshot == new IntPtr(-1)) return;
        var entry = new Entry();
        entry.Size = (uint)Marshal.SizeOf(typeof(Entry));
        if (Process32FirstW(snapshot, ref entry)) {
            do {
                entries.Add(new KeyValuePair<int, int>(
                    (int)entry.Pid, (int)entry.Parent));
            } while (Process32NextW(snapshot, ref entry));
        }
        CloseHandle(snapshot);
        var descendants = new List<int>();
        var frontier = new Queue<int>();
        frontier.Enqueue(root);
        while (frontier.Count > 0) {
            int parent = frontier.Dequeue();
            foreach (var pair in entries) {
                if (pair.Value == parent && pair.Key != root
                    && !descendants.Contains(pair.Key)) {
                    descendants.Add(pair.Key);
                    frontier.Enqueue(pair.Key);
                }
            }
        }
        // Kill the root first so it cannot run further commands while its
        // descendants are being terminated. Descendants are then killed in
        // breadth-first order, so a parent shell cannot run its next command
        // because a child process died first.
        Kill(root);
        foreach (int pid in descendants) Kill(pid);
    }
    static void Kill(int pid) {
        try { System.Diagnostics.Process.GetProcessById(pid).Kill(); }
        catch { }
    }
}
"@
Add-Type -TypeDefinition $code
[SiralosTree]::KillTree(__PID__)
"#;
    SOURCE.replace("__PID__", &pid.to_string())
}

/// Base64 of a UTF-16LE script for `powershell -EncodedCommand`.
#[cfg(windows)]
fn base64_utf16le(script: &str) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> =
        script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(chunk.get(1).copied().unwrap_or(0));
        let third = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (first << 16) | (second << 8) | third;
        encoded.push(char::from(TABLE[((triple >> 18) & 0x3f) as usize]));
        encoded.push(char::from(TABLE[((triple >> 12) & 0x3f) as usize]));
        if chunk.len() > 1 {
            encoded.push(char::from(TABLE[((triple >> 6) & 0x3f) as usize]));
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(char::from(TABLE[(triple & 0x3f) as usize]));
        } else {
            encoded.push('=');
        }
    }
    encoded
}
/// Terminate one process tree by its root process id.
#[cfg(unix)]
fn terminate_tree(pid: u32) {
    let pairs = process_parent_pairs();
    // Kill the root first so it cannot run a further command when a child
    // dies, then descendants breadth-first (parents before children).
    let mut victims = vec![pid];
    victims.extend(descendants_of(pid, &pairs));
    for victim in victims {
        let _ = Command::new("kill")
            .args(["-KILL", &victim.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Terminate one process tree by its root process id.
#[cfg(not(any(windows, unix)))]
fn terminate_tree(_pid: u32) {}

/// Read `pid ppid` pairs from `ps` for the Unix tree walk.
#[cfg(unix)]
fn process_parent_pairs() -> Vec<(u32, u32)> {
    let Ok(output) = Command::new("ps")
        .args(["-e", "-o", "pid=,ppid="])
        .stdin(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut pairs = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(child), Some(parent)) = (fields.next(), fields.next())
        else {
            continue;
        };
        if let (Ok(child), Ok(parent)) =
            (child.parse::<u32>(), parent.parse::<u32>())
        {
            pairs.push((child, parent));
        }
    }
    pairs
}

/// Every descendant of one root id in breadth-first order.
#[cfg(unix)]
fn descendants_of(root: u32, pairs: &[(u32, u32)]) -> Vec<u32> {
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for &(child, ppid) in pairs {
            if ppid == parent && child != root && !found.contains(&child) {
                found.push(child);
                frontier.push(child);
            }
        }
    }
    found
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
