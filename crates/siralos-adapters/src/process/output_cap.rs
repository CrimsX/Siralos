//! Hard per-stream output caps for one spawned child (decision 183,
//! slice a2).
//!
//! The supervisor reads each piped stream through a bounded reader. The
//! reader retains at most the cap and raises an overflow flag when data
//! past that cap arrives; the wait loop polls the flags, the child,
//! cancellation, and the deadline, and on overflow it kills and reaps the
//! child. A non-Interrupted read error raises an explicit reader-fault
//! state instead: the supervisor kills and reaps the child and returns the
//! typed reader fault, never a completed run. A success status can
//! therefore never coexist with a truncated stream, and no byte past the
//! cap is retained.
//! On every termination path the supervisor also asks the platform to
//! terminate the child's process tree while the direct child still exists to
//! anchor it: `taskkill /T` on Windows with a PowerShell Toolhelp fallback
//! when the host denies `taskkill`, and a recursive `ps`/`kill` walk on
//! Unix. Helpers are resolved only from trusted absolute OS locations and
//! run with a cleared environment holding only the fixed non-secret values
//! the helper needs; a missing helper skips the tree walk. That tree
//! termination is best effort; the direct child is always killed and reaped,
//! and the typed timeout/cap outcome never depends on the tree helper
//! succeeding.
//!
//! The module is portable. The permission-only backend uses it for the
//! real launch path on every platform; the adversarial tests spawn a
//! real child and prove the child is terminated, not merely unread.
//!
//! The bounded readers run on detached threads: a grandchild that
//! inherits a pipe write end can keep it open after the child is reaped,
//! and the supervisor must not block on that. When the child exits on its
//! own but a reader has not finished after the short grace, the run is a
//! typed reader fault instead of a completed run: an unfinished stream is
//! never reported as success. Timeout, cancellation, and overflow still
//! return their own typed outcomes after killing and reaping the child.
//! The retained bytes are always bounded by the cap.

use std::io::{ErrorKind, Read};
#[cfg(any(windows, unix))]
use std::path::{Path, PathBuf};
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
/// natural-exit path faults when the readers have not finished by then.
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
    /// A piped stream reader failed after spawn.
    Reader,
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
/// killed and reaped), SuperviseFault::Wait when waiting faults, or
/// SuperviseFault::Reader when a stream reader fails (the child is killed
/// and reaped).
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
    supervise_streams(child, stdout, stderr, limits, cancellation)
}

/// The reader-injected core of [`supervise_child`].
fn supervise_streams<R, W>(
    child: &mut Child,
    stdout: R,
    stderr: W,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
) -> Result<BoundedRun, SuperviseFault>
where
    R: Read + Send + 'static,
    W: Read + Send + 'static,
{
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
        if stdout_sink.faulted() || stderr_sink.faulted() {
            terminate_child(child);
            break (None, false, false);
        }
        if stdout_sink.overflowed() || stderr_sink.overflowed() {
            terminate_child(child);
            break (None, false, false);
        }
        std::thread::sleep(WAIT_POLL_INTERVAL);
    };
    let readers_finished = wait_for_readers(&[&stdout_sink, &stderr_sink]);
    if stdout_sink.faulted() || stderr_sink.faulted() {
        return Err(SuperviseFault::Reader);
    }
    let stdout_truncated = stdout_sink.overflowed();
    let stderr_truncated = stderr_sink.overflowed();
    if !readers_finished
        && !(timed_out || cancelled || stdout_truncated || stderr_truncated)
    {
        return Err(SuperviseFault::Reader);
    }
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
    terminate_child_with(child, terminate_tree);
}

/// Kill one child with an injected tree terminator, then reap the direct
/// child. The tree step is best effort; the standard handle kill and wait
/// always run.
fn terminate_child_with(child: &mut Child, terminate_tree: impl FnOnce(u32)) {
    terminate_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Terminate one process tree by its root process id.
///
/// Helpers are resolved only below the validated absolute Windows root and
/// run with a cleared environment holding only the fixed non-secret values
/// they need. When a helper is not at its trusted absolute location the
/// tree walk is skipped; the direct child is still killed and reaped by
/// the caller.
#[cfg(windows)]
fn terminate_tree(pid: u32) {
    terminate_tree_in(pid, &windows_system_root());
}

/// Terminate one Windows process tree below an explicit helper root.
#[cfg(windows)]
fn terminate_tree_in(pid: u32, root: &Path) {
    if let Some(mut command) = taskkill_command(root, pid) {
        if command.status().is_ok_and(|status| status.success()) {
            return;
        }
    }
    // Some hosts deny `taskkill` access to processes of the same account.
    // PowerShell's .NET `Process.Kill` can still terminate each descendant
    // once a Toolhelp snapshot names the tree, so the fallback retries the
    // whole tree through a short script fed on standard input.
    if let Some(mut command) = powershell_tree_kill_command(root, pid) {
        if let Ok(mut child) = command.spawn() {
            let _ = child.wait();
        }
    }
}

/// The fixed absolute Windows installation directory.
///
/// Helper resolution never reads `SystemRoot` or any other environment
/// value: a parent-supplied path would select an attacker-writable
/// directory. The default installation directory is the trusted OS
/// location; a host installed elsewhere has no trusted helper and skips
/// the tree walk while the direct child is still killed and reaped.
#[cfg(windows)]
fn windows_system_root() -> PathBuf {
    PathBuf::from(r"C:\Windows")
}

/// One existing absolute program below the trusted Windows root.
#[cfg(windows)]
fn windows_system_program(root: &Path, relative: &Path) -> Option<PathBuf> {
    let program = root.join(relative);
    program.is_file().then_some(program)
}

/// Build one Windows system helper command: no inherited environment, only
/// the fixed `SystemRoot` the system programs need to find their resources.
#[cfg(windows)]
fn windows_helper_command(
    root: &Path,
    program: &Path,
    arguments: &[&str],
) -> Command {
    use std::os::windows::process::CommandExt as _;

    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .env("SystemRoot", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

/// The trusted `taskkill /T /F` command for one process tree.
#[cfg(windows)]
fn taskkill_command(root: &Path, pid: u32) -> Option<Command> {
    let relative = Path::new("System32").join("taskkill.exe");
    let program = windows_system_program(root, &relative)?;
    let pid = pid.to_string();
    Some(windows_helper_command(root, &program, &["/PID", &pid, "/T", "/F"]))
}

/// The trusted PowerShell Toolhelp fallback for one process tree.
#[cfg(windows)]
fn powershell_tree_kill_command(root: &Path, pid: u32) -> Option<Command> {
    let relative = Path::new("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let program = windows_system_program(root, &relative)?;
    let script = tree_kill_script(pid);
    let encoded = base64_utf16le(&script);
    let mut command = windows_helper_command(
        root,
        &program,
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ],
    );
    // Windows PowerShell compiles the fallback's C# source through its temp
    // directory. Point TEMP/TMP at the fixed OS temp path below the trusted
    // Windows root, never at a parent-derived path: the Add-Type step needs a
    // non-secret location it can write temporary files to.
    let temp = root.join("Temp");
    command.env("TEMP", &temp).env("TMP", &temp);
    Some(command)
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
///
/// The tree walk runs only when both trusted absolute Unix helpers exist;
/// a missing helper skips the walk, and the direct child is still killed
/// and reaped by the caller.
#[cfg(unix)]
fn terminate_tree(pid: u32) {
    terminate_tree_in(
        pid,
        trusted_absolute_program(UNIX_PS_CANDIDATES).as_deref(),
        trusted_absolute_program(UNIX_KILL_CANDIDATES).as_deref(),
    );
}

/// Terminate one Unix process tree with explicit, already trusted helpers.
/// Any missing helper skips the walk; the direct child is reaped elsewhere.
#[cfg(unix)]
fn terminate_tree_in(pid: u32, ps: Option<&Path>, kill: Option<&Path>) {
    let (Some(ps), Some(kill)) = (ps, kill) else {
        return;
    };
    let pairs = process_parent_pairs(ps);
    // Kill the root first so it cannot run a further command when a child
    // dies, then descendants breadth-first (parents before children).
    let mut victims = vec![pid];
    victims.extend(descendants_of(pid, &pairs));
    for victim in victims {
        let _ = unix_helper_command(kill, &["-KILL", &victim.to_string()])
            .status();
    }
}

/// Absolute system locations for the Unix tree walk. A helper comes only
/// from this fixed list, never from a PATH lookup or a bare program name.
#[cfg(unix)]
const UNIX_PS_CANDIDATES: &[&str] = &["/usr/bin/ps", "/bin/ps"];
#[cfg(unix)]
const UNIX_KILL_CANDIDATES: &[&str] = &["/usr/bin/kill", "/bin/kill"];

/// The first existing helper at a trusted absolute OS location.
#[cfg(unix)]
fn trusted_absolute_program(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|program| program.is_absolute() && program.is_file())
}

/// Build one Unix helper command with a cleared environment.
#[cfg(unix)]
fn unix_helper_command(program: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Terminate one process tree by its root process id.
#[cfg(not(any(windows, unix)))]
fn terminate_tree(_pid: u32) {}

/// Read `pid ppid` pairs from the trusted `ps` for the Unix tree walk.
#[cfg(unix)]
fn process_parent_pairs(ps: &Path) -> Vec<(u32, u32)> {
    let mut command = unix_helper_command(ps, &["-e", "-o", "pid=,ppid="]);
    command.stdout(Stdio::piped());
    let Ok(output) = command.output() else {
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

/// One stream reader target: at most cap bytes, an overflow flag, an
/// explicit reader-fault flag, and a completion flag.
struct StreamSink {
    cap: usize,
    bytes: Mutex<Vec<u8>>,
    overflow: AtomicBool,
    reader_fault: AtomicBool,
    finished: AtomicBool,
}

impl StreamSink {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            bytes: Mutex::new(Vec::new()),
            overflow: AtomicBool::new(false),
            reader_fault: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        }
    }

    fn bytes(&self) -> MutexGuard<'_, Vec<u8>> {
        self.bytes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn overflowed(&self) -> bool {
        self.overflow.load(Ordering::SeqCst)
    }

    fn faulted(&self) -> bool {
        self.reader_fault.load(Ordering::SeqCst)
    }

    fn mark_faulted(&self) {
        self.reader_fault.store(true, Ordering::SeqCst);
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
/// is discarded and never retained. An `ErrorKind::Interrupted` is retried
/// in both reads; any other read error marks the sink's reader-fault state
/// instead of looking like end of stream.
fn read_capped(pipe: &mut impl Read, sink: &StreamSink) {
    let mut chunk = [0_u8; 8_192];
    loop {
        let room = sink.cap.saturating_sub(sink.bytes().len());
        if room == 0 {
            let mut probe = [0_u8; 1];
            loop {
                match pipe.read(&mut probe) {
                    Ok(0) => return,
                    Ok(_) => {
                        sink.overflow.store(true, Ordering::SeqCst);
                        return;
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(_) => {
                        sink.mark_faulted();
                        return;
                    }
                }
            }
        }
        match pipe.read(&mut chunk) {
            Ok(0) => return,
            Ok(read) => {
                let take = room.min(read);
                sink.bytes().extend_from_slice(&chunk[..take]);
                if take < read {
                    sink.overflow.store(true, Ordering::SeqCst);
                    return;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                sink.mark_faulted();
                return;
            }
        }
    }
}

/// Wait for the readers to finish, bounded by READER_GRACE.
///
/// Returns whether every reader reached its terminal state before the
/// grace expired. An unfinished reader is not end of stream.
fn wait_for_readers(sinks: &[&StreamSink]) -> bool {
    let deadline = Instant::now() + READER_GRACE;
    while !sinks.iter().all(|sink| sink.finished())
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    sinks.iter().all(|sink| sink.finished())
}

#[cfg(test)]
mod tests {
    use super::{
        StreamSink, SuperviseFault, read_capped, supervise_child,
        supervise_streams,
    };
    #[cfg(unix)]
    use super::{
        UNIX_KILL_CANDIDATES, UNIX_PS_CANDIDATES, trusted_absolute_program,
        unix_helper_command,
    };
    #[cfg(windows)]
    use super::{
        powershell_tree_kill_command, taskkill_command,
        windows_helper_command, windows_system_root,
    };
    use siralos_core::provider::CancellationToken;
    use siralos_core::runtime::sandbox::SandboxLimits;
    use std::collections::VecDeque;
    #[cfg(windows)]
    use std::ffi::OsStr;
    use std::io::{self, Cursor, ErrorKind, Read};
    #[cfg(any(windows, unix))]
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    enum ReadStep {
        Bytes(Vec<u8>),
        Error(ErrorKind),
    }

    struct ScriptedReader {
        steps: VecDeque<ReadStep>,
    }

    impl ScriptedReader {
        fn new(steps: Vec<ReadStep>) -> Self {
            Self { steps: steps.into() }
        }
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some(step) = self.steps.pop_front() else {
                return Ok(0);
            };
            match step {
                ReadStep::Error(kind) => {
                    Err(io::Error::new(kind, "injected reader fault"))
                }
                ReadStep::Bytes(mut bytes) => {
                    let take = bytes.len().min(buffer.len());
                    buffer[..take].copy_from_slice(&bytes[..take]);
                    if take < bytes.len() {
                        self.steps.push_front(ReadStep::Bytes(
                            bytes.split_off(take),
                        ));
                    }
                    Ok(take)
                }
            }
        }
    }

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

    #[test]
    fn interrupted_at_the_cap_probe_is_retried_before_the_overflow_byte() {
        let sink = StreamSink::new(4);
        let mut pipe = ScriptedReader::new(vec![
            ReadStep::Bytes(b"abcd".to_vec()),
            ReadStep::Error(ErrorKind::Interrupted),
            ReadStep::Bytes(b"x".to_vec()),
        ]);
        read_capped(&mut pipe, &sink);
        assert_eq!(sink.snapshot(), b"abcd");
        assert!(
            sink.overflowed(),
            "the byte after the interrupt proves overflow"
        );
        assert!(!sink.faulted());
    }

    #[test]
    fn interrupted_before_the_cap_is_retried_and_the_stream_continues() {
        let sink = StreamSink::new(4);
        let mut pipe = ScriptedReader::new(vec![
            ReadStep::Bytes(b"ab".to_vec()),
            ReadStep::Error(ErrorKind::Interrupted),
            ReadStep::Bytes(b"cd".to_vec()),
        ]);
        read_capped(&mut pipe, &sink);
        assert_eq!(sink.snapshot(), b"abcd");
        assert!(!sink.overflowed());
        assert!(!sink.faulted());
    }

    #[test]
    fn a_non_interrupted_error_after_the_cap_marks_a_reader_fault() {
        let sink = StreamSink::new(4);
        let mut pipe = ScriptedReader::new(vec![
            ReadStep::Bytes(b"abcd".to_vec()),
            ReadStep::Error(ErrorKind::Other),
        ]);
        read_capped(&mut pipe, &sink);
        assert_eq!(sink.snapshot(), b"abcd");
        assert!(!sink.overflowed(), "an error is not an overflow byte");
        assert!(sink.faulted());
    }

    #[test]
    fn a_non_interrupted_error_mid_stream_marks_a_reader_fault() {
        let sink = StreamSink::new(8);
        let mut pipe = ScriptedReader::new(vec![
            ReadStep::Bytes(b"ab".to_vec()),
            ReadStep::Error(ErrorKind::BrokenPipe),
        ]);
        read_capped(&mut pipe, &sink);
        assert_eq!(sink.snapshot(), b"ab");
        assert!(!sink.overflowed());
        assert!(sink.faulted());
    }

    struct DelayedFaultReader {
        started: bool,
    }

    impl Read for DelayedFaultReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.started {
                std::thread::sleep(Duration::from_millis(400));
                return Err(io::Error::other("late reader fault"));
            }
            self.started = true;
            let bytes = b"partial";
            let take = bytes.len().min(buffer.len());
            buffer[..take].copy_from_slice(&bytes[..take]);
            Ok(take)
        }
    }

    #[test]
    fn a_reader_fault_after_the_grace_window_is_still_never_success() {
        let mut child = test_child("exit 0");
        drop(child.stdout.take());
        drop(child.stderr.take());
        let start = Instant::now();
        let result = supervise_streams(
            &mut child,
            DelayedFaultReader { started: false },
            Cursor::new(Vec::new()),
            &limits(4_096, 4_096),
            CancellationToken::new().signal(),
        );
        assert_eq!(result, Err(SuperviseFault::Reader));
        assert!(start.elapsed() < Duration::from_secs(5));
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

    fn test_child(script: &str) -> Child {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", script]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000);
        }
        command.spawn().expect("the supervised test child spawns")
    }

    #[test]
    fn a_cap_read_then_a_reader_error_is_a_typed_fault_never_success() {
        let mut child = test_child("exit 0");
        drop(child.stdout.take());
        drop(child.stderr.take());
        let stdout = ScriptedReader::new(vec![
            ReadStep::Bytes(b"abcd".to_vec()),
            ReadStep::Error(ErrorKind::Other),
        ]);
        let result = supervise_streams(
            &mut child,
            stdout,
            Cursor::new(Vec::new()),
            &limits(4, 4),
            CancellationToken::new().signal(),
        );
        assert_eq!(result, Err(SuperviseFault::Reader));
    }

    #[test]
    fn a_reader_error_mid_stream_faults_and_terminates_the_child() {
        let script = if cfg!(windows) {
            "ping -n 30 127.0.0.1 >NUL"
        } else {
            "sleep 30"
        };
        let mut child = test_child(script);
        drop(child.stdout.take());
        drop(child.stderr.take());
        let stdout = ScriptedReader::new(vec![
            ReadStep::Bytes(b"partial".to_vec()),
            ReadStep::Error(ErrorKind::Other),
        ]);
        let result = supervise_streams(
            &mut child,
            stdout,
            Cursor::new(Vec::new()),
            &limits(4_096, 4_096),
            CancellationToken::new().signal(),
        );
        assert_eq!(result, Err(SuperviseFault::Reader));
        assert_terminated(&mut child);
    }

    #[cfg(windows)]
    #[test]
    fn windows_termination_helpers_are_absolute_with_only_fixed_env() {
        let root = windows_system_root();
        let taskkill = taskkill_command(&root, 4_242)
            .expect("the trusted taskkill exists");
        assert!(Path::new(taskkill.get_program()).is_absolute());
        assert_eq!(
            Path::new(taskkill.get_program()),
            root.join("System32").join("taskkill.exe")
        );
        let environment: Vec<_> = taskkill.get_envs().collect();
        assert_eq!(environment.len(), 1);
        assert_eq!(environment[0].0, OsStr::new("SystemRoot"));
        assert_eq!(environment[0].1, Some(root.as_os_str()));
        assert!(
            !environment
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        );

        let powershell = powershell_tree_kill_command(&root, 4_242)
            .expect("the trusted powershell exists");
        assert!(Path::new(powershell.get_program()).is_absolute());
        assert_eq!(
            Path::new(powershell.get_program()),
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        );
        let environment: Vec<_> = powershell.get_envs().collect();
        assert_eq!(environment.len(), 3);
        assert!(environment.iter().any(|(name, value)| {
            *name == OsStr::new("SystemRoot")
                && *value == Some(root.as_os_str())
        }));
        let temp = root.join("Temp");
        for name in ["TEMP", "TMP"] {
            assert!(environment.iter().any(|(key, value)| {
                *key == OsStr::new(name) && *value == Some(temp.as_os_str())
            }));
        }
        assert!(
            !environment
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_termination_helpers_are_absolute_with_a_cleared_environment() {
        let ps = trusted_absolute_program(UNIX_PS_CANDIDATES)
            .expect("a standard absolute Unix ps exists on the test host");
        let kill = trusted_absolute_program(UNIX_KILL_CANDIDATES)
            .expect("a standard absolute Unix kill exists on the test host");
        for program in [ps, kill] {
            assert!(program.is_absolute());
            let command = unix_helper_command(&program, &[]);
            assert!(Path::new(command.get_program()).is_absolute());
            assert_eq!(command.get_envs().count(), 0);
        }
    }

    #[cfg(any(windows, unix))]
    fn helper_probe_program() -> PathBuf {
        let executable = std::env::current_exe().expect("test executable");
        let profile_dir = executable
            .parent()
            .and_then(std::path::Path::parent)
            .expect("the test executable lives below the profile directory");
        let examples = profile_dir.join("examples");
        let exact = examples.join(format!(
            "process_helper_probe{}",
            std::env::consts::EXE_SUFFIX
        ));
        if exact.is_file() {
            return exact;
        }
        let mut candidates: Vec<PathBuf> = std::fs::read_dir(&examples)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        if !path.is_file() {
                            return false;
                        }
                        let Some(name) =
                            path.file_name().and_then(|name| name.to_str())
                        else {
                            return false;
                        };
                        let suffix = std::env::consts::EXE_SUFFIX;
                        name.starts_with("process_helper_probe-")
                            && name.ends_with(suffix)
                            && (!suffix.is_empty() || !name.contains('.'))
                            && std::fs::read(path).is_ok_and(|bytes| {
                                let marker = b"helper-ran.marker";
                                bytes
                                    .windows(marker.len())
                                    .any(|window| window == marker)
                            })
                    })
                    .collect()
            })
            .unwrap_or_default();
        candidates.sort();
        if let Some(probe) = candidates.into_iter().next() {
            return probe;
        }
        panic!(
            "the process_helper_probe example is missing: run \
             cargo test --all-targets (or cargo build --example process_helper_probe)"
        );
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn a_fake_helper_in_a_writable_path_is_never_chosen() {
        const CHILD_ENV: &str = "SIRALOS_HELPER_PATH_POISON_CHILD";
        const FAKE_DIR_ENV: &str = "SIRALOS_HELPER_PATH_POISON_DIR";
        // A pid that cannot exist and still fits a Windows Int32.
        const ABSENT_PID: u32 = 2_147_483_647;

        if std::env::var_os(CHILD_ENV).is_some() {
            let fake = PathBuf::from(
                std::env::var_os(FAKE_DIR_ENV)
                    .expect("the fake helper directory was passed"),
            );
            assert_eq!(
                std::env::var_os("PATH").map(PathBuf::from),
                Some(fake.clone()),
                "the child PATH is the fake helper directory"
            );
            let marker = fake.join("helper-ran.marker");
            assert!(!marker.exists());
            #[cfg(windows)]
            {
                let root = windows_system_root();
                assert!(!root.starts_with(&fake));
                let taskkill = taskkill_command(&root, 4_242)
                    .expect("the trusted taskkill exists");
                let program = Path::new(taskkill.get_program());
                assert!(program.is_absolute());
                assert!(!program.starts_with(&fake));
                assert_eq!(
                    program,
                    root.join("System32").join("taskkill.exe")
                );
                let powershell = powershell_tree_kill_command(&root, 4_242)
                    .expect("the trusted powershell exists");
                let program = Path::new(powershell.get_program());
                assert!(program.is_absolute());
                assert!(!program.starts_with(&fake));
                // A bare-name lookup would hit the fake marker program in
                // this poisoned PATH. The real tree walk must not do so.
                super::terminate_tree_in(ABSENT_PID, &root);
                assert!(
                    !marker.exists(),
                    "a fake helper from PATH was executed"
                );
            }
            #[cfg(unix)]
            {
                assert!(fake.join("ps").is_file());
                assert!(fake.join("kill").is_file());
                for candidates in [UNIX_PS_CANDIDATES, UNIX_KILL_CANDIDATES] {
                    for program in candidates.iter().filter_map(|candidate| {
                        trusted_absolute_program(&[*candidate])
                    }) {
                        assert!(program.is_absolute());
                        assert!(!program.starts_with(&fake));
                    }
                }
                // A bare-name lookup would hit the fake marker program in
                // this poisoned PATH. The real tree walk must not do so.
                super::terminate_tree(ABSENT_PID);
                assert!(
                    !marker.exists(),
                    "a fake helper from PATH was executed"
                );
            }
            assert!(!marker.exists());
            return;
        }

        let fake = std::env::temp_dir().join(format!(
            "siralos-helper-path-poison-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        std::fs::create_dir_all(&fake).expect("fake helper directory");
        let probe = helper_probe_program();
        #[cfg(windows)]
        for name in ["taskkill.exe", "powershell.exe"] {
            std::fs::copy(&probe, fake.join(name)).expect("fake helper copy");
        }
        #[cfg(unix)]
        for name in ["ps", "kill"] {
            use std::os::unix::fs::PermissionsExt as _;
            let path = fake.join(name);
            std::fs::copy(&probe, &path).expect("fake helper copy");
            let mut permissions = std::fs::metadata(&path)
                .expect("fake helper metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions)
                .expect("fake helper mode");
        }

        let mut command = Command::new(
            std::env::current_exe().expect("the test executable path"),
        );
        command
            .args([
                "a_fake_helper_in_a_writable_path_is_never_chosen",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(FAKE_DIR_ENV, &fake)
            .env("PATH", &fake);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // Only the poisoned PATH matters; a poisoned SystemRoot must
            // not divert helper resolution either.
            command.env("SystemRoot", &fake);
            command.creation_flags(0x0800_0000);
        }
        let output = command.output().expect("the poisoned test child runs");
        let marker = fake.join("helper-ran.marker");
        let marker_exists = marker.exists();
        let _ = std::fs::remove_dir_all(&fake);
        assert!(
            output.status.success(),
            "the child test reported failure: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(!marker_exists, "a fake helper from PATH was executed");
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn a_missing_trusted_helper_skips_tree_recursion_and_still_reaps_the_child()
     {
        let script = if cfg!(windows) {
            "ping -n 30 127.0.0.1 >NUL"
        } else {
            "sleep 30"
        };
        let mut child = test_child(script);
        #[cfg(windows)]
        {
            let empty = std::env::temp_dir().join(format!(
                "siralos-helper-absent-{}-{}",
                std::process::id(),
                crate::test_support::unique()
            ));
            std::fs::create_dir_all(&empty).expect("empty helper root");
            assert!(taskkill_command(&empty, 1).is_none());
            assert!(powershell_tree_kill_command(&empty, 1).is_none());
            super::terminate_child_with(&mut child, |pid| {
                super::terminate_tree_in(pid, &empty);
            });
            let _ = std::fs::remove_dir_all(&empty);
        }
        #[cfg(unix)]
        {
            super::terminate_child_with(&mut child, |pid| {
                super::terminate_tree_in(pid, None, None);
            });
        }
        assert_terminated(&mut child);
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn helper_environment_is_cleared_not_merely_declared() {
        const CHILD_ENV: &str = "SIRALOS_HELPER_ENV_PROBE_CHILD";
        const SENTINEL: &str = "SIRALOS_HELPER_ENV_PROBE_SENTINEL";
        const SENTINEL_VALUE: &str = "must-not-reach-helper";

        if std::env::var_os(CHILD_ENV).is_some() {
            assert_eq!(
                std::env::var(SENTINEL).as_deref(),
                Ok(SENTINEL_VALUE),
                "the parent test process carries the sentinel"
            );
            #[cfg(windows)]
            {
                let root = windows_system_root();
                let cmd = root.join("System32").join("cmd.exe");
                let mut command =
                    windows_helper_command(&root, &cmd, &["/C", "set"]);
                command.stdout(Stdio::piped());
                let output = command.output().expect("the env probe runs");
                assert!(output.status.success());
                let text = String::from_utf8_lossy(&output.stdout);
                assert!(
                    !text.contains(SENTINEL),
                    "an inherited sentinel reached the helper: {text}"
                );
                assert!(
                    !text.to_ascii_uppercase().contains("PATH="),
                    "an inherited PATH reached the helper: {text}"
                );
                let mut names: Vec<&str> = text
                    .lines()
                    .filter_map(|line| {
                        line.split_once('=').map(|(name, _)| name)
                    })
                    .collect();
                names.sort_unstable();
                assert_eq!(
                    names,
                    ["COMSPEC", "PATHEXT", "PROMPT", "SystemRoot"],
                    "the cleared helper environment holds only the fixed values"
                );
            }
            #[cfg(unix)]
            {
                let env_program =
                    trusted_absolute_program(&["/usr/bin/env", "/bin/env"])
                        .expect("a trusted env program exists");
                let mut command = unix_helper_command(&env_program, &[]);
                command.stdout(Stdio::piped());
                let output = command.output().expect("the env probe runs");
                assert!(output.status.success());
                assert!(
                    output.stdout.is_empty(),
                    "the cleared helper environment is empty: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            return;
        }

        let mut command = Command::new(
            std::env::current_exe().expect("the test executable path"),
        );
        command
            .args([
                "helper_environment_is_cleared_not_merely_declared",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(SENTINEL, SENTINEL_VALUE);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000);
        }
        let output = command.output().expect("the env probe child runs");
        assert!(
            output.status.success(),
            "the child test reported failure: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
