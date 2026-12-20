//! Real-binary tests for the stable launcher, the launcher-owned
//! installation journal, pointer activation/rollback, garbage collection,
//! launcher-owned recovery, and the `self install` command.
//!
//! Helper images come from the Cargo-built test-helper binary target (compiled
//! during the build phase, never by the test). Every child on Windows is
//! started with CREATE_NO_WINDOW and piped or null stdio.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use siralos_adapters::self_activate::{
    ActivateRequest, HostSeam, InstallRequest, RollbackRequest,
    SELF_ACTIVATE_INSTALLATION_UNMANAGED,
    SELF_ROLLBACK_INSTALLATION_UNMANAGED, activate, install_launcher,
    rollback,
};
use siralos_core::identity::sha256_hex;

const VERSION: &str = "0.1.0";

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "siralos-launcher-it-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn child_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn home_env(command: &mut Command, home: &Path) {
    command.env("USERPROFILE", home).env("HOME", home);
}

fn state_dir(home: &Path) -> PathBuf {
    home.join(".siralos")
}

fn entry_key(entry: &Path) -> String {
    siralos_adapters::self_activate::entry_key(entry).expect("entry key")
}

fn installation_root(state: &Path, entry: &Path) -> PathBuf {
    state.join("self").join("installations").join(entry_key(entry))
}

fn journal_path(state: &Path, entry: &Path) -> PathBuf {
    installation_root(state, entry).join("journal.json")
}

fn image_file_name(digest: &str) -> String {
    format!("{digest}{}", std::env::consts::EXE_SUFFIX)
}

fn image_path(state: &Path, entry: &Path, digest: &str) -> PathBuf {
    installation_root(state, entry)
        .join("images")
        .join(image_file_name(digest))
}

fn read_journal(state: &Path, entry: &Path) -> Value {
    let bytes =
        std::fs::read(journal_path(state, entry)).expect("journal bytes");
    serde_json::from_slice(&bytes).expect("journal json")
}

/// Helper image bytes for one variant: the build-phase test helper plus a
/// distinct trailing marker so each image has its own digest.
fn helper_bytes(marker: &[u8]) -> Vec<u8> {
    let mut bytes = std::fs::read(env!("CARGO_BIN_EXE_siralos-test-helper"))
        .expect("built test helper");
    bytes.extend_from_slice(marker);
    bytes
}

fn launcher_source() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siralos-launcher"))
}

fn link_or_copy(source: &Path, destination: &Path) {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).expect("destination dir");
    }
    if std::fs::hard_link(source, destination).is_err() {
        std::fs::copy(source, destination).expect("copy fallback");
    }
}

fn setup(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = scratch(label);
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let entry = root
        .join("bin")
        .join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    link_or_copy(&launcher_source(), &entry);
    (root, home, entry)
}

fn write_stage(
    root: &Path,
    name: &str,
    candidate: &[u8],
    run_id: &str,
) -> PathBuf {
    let stage = root.join(name);
    let candidate_path = stage
        .join("build")
        .join("release")
        .join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(candidate_path.parent().expect("parent"))
        .expect("stage dirs");
    std::fs::write(&candidate_path, candidate).expect("candidate");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": run_id,
        "status": "ok",
        "candidate_digest": sha256_hex(candidate),
        "version": VERSION,
        "candidate_bytes": candidate.len(),
    });
    std::fs::write(
        stage.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    stage
}

fn init_installation(
    root: &Path,
    home: &Path,
    entry: &Path,
    helper: &[u8],
    run_id: &str,
) -> String {
    let stage =
        write_stage(root, &format!("init-stage-{run_id}"), helper, run_id);
    let launcher = launcher_source();
    // install_launcher refuses an entry that already holds the launcher
    // without a journal; start from the legacy helper bytes. setup() linked
    // the entry to the launcher target, so unlink it before writing instead
    // of mutating the shared inode.
    std::fs::remove_file(entry).expect("unlink launcher entry");
    std::fs::write(entry, helper).expect("legacy entry");
    let state = state_dir(home);
    let request = InstallRequest::new(entry, &launcher, &state)
        .with_stage(&stage)
        .with_run_id(run_id);
    install_launcher(&request, &HostSeam).expect("initialized");
    sha256_hex(helper)
}

fn run_launcher(
    entry: &Path,
    home: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    input: Option<&str>,
) -> (Option<i32>, String, String) {
    let mut command = child_command(entry);
    home_env(&mut command, home);
    for (name, value) in envs {
        command.env(name, value);
    }
    command.args(args);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().expect("launcher spawn");
    if let Some(input) = input {
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("stdin write");
    }
    let output = child.wait_with_output().expect("launcher output");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn launcher_forwards_arguments_environment_stdio_and_exit_codes_without_mutating_the_journal()
 {
    let root = scratch("forward");
    let (inner, home, entry) = setup("forward-inner");
    let helper = helper_bytes(b"current");
    let digest =
        init_installation(&inner, &home, &entry, &helper, "run-initial");
    let state = state_dir(&home);
    let before = std::fs::read(journal_path(&state, &entry)).expect("journal");
    let (code, stdout, stderr) = run_launcher(
        &entry,
        &home,
        &["--report", "a b", "q\"uote", "uni-使用者", "tab\targ"],
        &[("SIRALOS_TEST_ENV", "value with spaces")],
        Some("in-put\n"),
    );
    assert_eq!(code, Some(0), "stderr: {stderr}");
    for expected in [
        "ARG:0:--report",
        "ARG:1:a b",
        "ARG:2:q\"uote",
        "ARG:3:uni-使用者",
        "ARG:4:tab\targ",
        "ENV:value with spaces",
        "STDIN:in-put",
        "SELF:",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout:?}"
        );
    }
    let self_line = format!("SELF:{}", image_file_name(&digest));
    assert!(
        stdout.contains(&self_line),
        "missing {self_line:?} in {stdout:?}"
    );
    assert!(stderr.contains("STDERR:helper"), "stderr: {stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        before
    );
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--exit", "7"], &[], None);
    assert_eq!(code, Some(7), "stdout: {stdout} stderr: {stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        before
    );
    assert_eq!(
        std::fs::metadata(&entry).expect("entry").len(),
        std::fs::metadata(launcher_source()).expect("launcher").len()
    );
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn self_activate_and_rollback_refuse_a_plain_entry_with_migration_instruction()
{
    let root = scratch("unmanaged-cli");
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let entry = bin.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    let entry_bytes = b"plain legacy entry bytes";
    std::fs::write(&entry, entry_bytes).expect("plain entry");
    let state = state_dir(&home);
    let key = entry_key(&entry);
    let retired = state.join("self").join(format!("installation-{key}.json"));
    std::fs::create_dir_all(retired.parent().expect("retired parent"))
        .expect("state self dir");
    let retired_bytes = b"retired installation record sentinel";
    std::fs::write(&retired, retired_bytes).expect("retired record");
    let stale_rollback = entry.with_file_name(format!(
        "siralos{}.rollback-run-old",
        std::env::consts::EXE_SUFFIX
    ));
    let stale_bytes = b"old rename-aside rollback bytes";
    std::fs::write(&stale_rollback, stale_bytes).expect("stale rollback file");
    let siralos = PathBuf::from(env!("CARGO_BIN_EXE_siralos"));
    for (subcommand, expected_code) in [
        ("activate", SELF_ACTIVATE_INSTALLATION_UNMANAGED),
        ("rollback", SELF_ROLLBACK_INSTALLATION_UNMANAGED),
    ] {
        let mut command = child_command(&siralos);
        home_env(&mut command, &home);
        let output = command
            .arg("self")
            .arg(subcommand)
            .arg("--installation")
            .arg(&entry)
            .output()
            .expect("run self command");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.code(),
            Some(1),
            "stdout: {stdout} stderr: {stderr}"
        );
        assert!(stdout.contains(expected_code), "{stdout}");
        assert!(
            stdout.contains("the entry is not launcher-managed; migrate it once with `siralos self install --entry <path>`"),
            "{stdout}"
        );
        let trimmed = stdout.trim_end_matches(['\r', '\n']);
        assert_eq!(trimmed.lines().count(), 1, "{stdout}");
        assert!(trimmed.len() <= 1024, "{}", trimmed.len());
        for path in [&root, &entry] {
            let text = path.to_string_lossy();
            assert!(!stdout.contains(text.as_ref()), "{stdout}");
            assert!(!stderr.contains(text.as_ref()), "{stderr}");
        }
        assert!(!stdout.contains("rename-aside"), "{stdout}");
        assert_eq!(std::fs::read(&entry).expect("entry"), entry_bytes);
        assert_eq!(std::fs::read(&retired).expect("retired"), retired_bytes);
        assert_eq!(
            std::fs::read(&stale_rollback).expect("stale rollback"),
            stale_bytes
        );
        assert!(!state.join("self").join("installations").exists());
        let mut names: Vec<String> = std::fs::read_dir(&bin)
            .expect("bin")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        let mut expected = vec![
            entry
                .file_name()
                .expect("entry name")
                .to_string_lossy()
                .into_owned(),
            stale_rollback
                .file_name()
                .expect("stale name")
                .to_string_lossy()
                .into_owned(),
        ];
        expected.sort();
        assert_eq!(
            names, expected,
            "only the entry and pre-existing old rollback file remain"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn launcher_selects_current_then_rollback_and_fails_closed_without_paths() {
    let root = scratch("select");
    let (inner, home, entry) = setup("select-inner");
    let old = helper_bytes(b"old");
    let candidate = helper_bytes(b"candidate");
    let old_digest = init_installation(&inner, &home, &entry, &old, "run-old");
    let candidate_digest = {
        let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
        let state = state_dir(&home);
        activate(
            &ActivateRequest::new(&entry, &state)
                .with_stage(&stage)
                .with_run_id("run-activate"),
            &HostSeam,
        )
        .expect("activated");
        let digest = sha256_hex(&candidate);
        assert_eq!(
            read_journal(&state, &entry)["current"]["digest"],
            json!(digest)
        );
        digest
    };
    let state = state_dir(&home);
    let journal_before =
        std::fs::read(journal_path(&state, &entry)).expect("journal");
    let candidate_self =
        format!("SELF:{}", image_file_name(&candidate_digest));
    let old_self = format!("SELF:{}", image_file_name(&old_digest));
    let (code, stdout, stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(&candidate_self), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before
    );
    let (code, _stdout, stderr) =
        run_launcher(&entry, &home, &["--exit", "5"], &[], None);
    assert_eq!(code, Some(5), "non-zero child exit is forwarded: {stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before,
        "a non-zero child exit never rolls back"
    );
    std::fs::write(
        image_path(&state, &entry, &candidate_digest),
        b"corrupt-current",
    )
    .expect("corrupt current");
    let (code, stdout, stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(&old_self), "auto rollback spawns old: {stdout}");
    let notice = format!(
        "siralos: automatic rollback: restored version {VERSION} (sha256 {old_digest}) because the current image could not be started"
    );
    assert!(stderr.contains(&notice), "notice: {stderr}");
    assert!(
        !stdout.contains("automatic rollback"),
        "notice never pollutes stdout: {stdout}"
    );
    let journal_after_rollback =
        std::fs::read(journal_path(&state, &entry)).expect("journal");
    let journal_json: Value =
        serde_json::from_slice(&journal_after_rollback).expect("json");
    assert_eq!(journal_json["generation"], json!(3));
    assert_eq!(journal_json["current"]["digest"], json!(old_digest));
    assert!(journal_json["rollback"].is_null());
    let inner_text = inner.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    assert!(!stderr.contains(&inner_text), "{stderr}");
    assert!(!stderr.contains(&home_text), "{stderr}");
    std::fs::write(image_path(&state, &entry, &old_digest), b"corrupt-old")
        .expect("corrupt old");
    let unreferenced = helper_bytes(b"unreferenced");
    std::fs::write(
        image_path(&state, &entry, &sha256_hex(&unreferenced)),
        &unreferenced,
    )
    .expect("unreferenced image");
    let (code, stdout, stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_ne!(code, Some(0));
    assert!(stdout.is_empty(), "nothing spawned: {stdout}");
    assert!(stderr.contains("SELF_LAUNCH_ROLLBACK_MISSING"), "{stderr}");
    assert!(!stderr.contains(&inner_text), "{stderr}");
    assert!(!stderr.contains(&home_text), "{stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_after_rollback
    );
    // With both recorded images invalid (rollback slot still present), the
    // automatic rollback refuses with the typed image-invalid code and
    // commits nothing.
    let (inner2, home2, entry2) = setup("select-both-invalid-inner");
    let old = helper_bytes(b"old-both");
    let candidate = helper_bytes(b"candidate-both");
    let old_digest =
        init_installation(&inner2, &home2, &entry2, &old, "run-old");
    let stage = write_stage(&inner2, "stage", &candidate, "build-run-cand");
    let state2 = state_dir(&home2);
    activate(
        &ActivateRequest::new(&entry2, &state2)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activated");
    let candidate_digest = sha256_hex(&candidate);
    std::fs::write(
        image_path(&state2, &entry2, &candidate_digest),
        b"corrupt-current",
    )
    .expect("corrupt current");
    std::fs::write(image_path(&state2, &entry2, &old_digest), b"corrupt-old")
        .expect("corrupt old");
    let journal_both =
        std::fs::read(journal_path(&state2, &entry2)).expect("journal");
    let (code, stdout, stderr) = run_launcher(&entry2, &home2, &[], &[], None);
    assert_ne!(code, Some(0));
    assert!(stdout.is_empty(), "nothing spawned: {stdout}");
    assert!(stderr.contains("SELF_LAUNCH_IMAGE_INVALID"), "{stderr}");
    let inner2_text = inner2.to_string_lossy().into_owned();
    let home2_text = home2.to_string_lossy().into_owned();
    assert!(!stderr.contains(&inner2_text), "{stderr}");
    assert!(!stderr.contains(&home2_text), "{stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state2, &entry2)).expect("journal"),
        journal_both
    );
    let _ = std::fs::remove_dir_all(&inner2);
    let no_journal_entry = inner
        .join("nojournal")
        .join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    link_or_copy(&launcher_source(), &no_journal_entry);
    let (code, stdout, stderr) =
        run_launcher(&no_journal_entry, &home, &[], &[], None);
    assert_ne!(code, Some(0));
    assert!(stdout.is_empty());
    assert!(stderr.contains("SELF_LAUNCH_JOURNAL_INVALID"), "{stderr}");
    assert!(!stderr.contains(&inner_text), "{stderr}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&inner);
}

#[test]
fn launcher_owned_recovery_rolls_back_without_current_and_reports_health_failure()
 {
    let root = scratch("recovery");
    let (inner, home, entry) = setup("recovery-inner");
    let old = helper_bytes(b"old");
    let candidate = helper_bytes(b"candidate");
    let old_digest = init_installation(&inner, &home, &entry, &old, "run-old");
    let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
    let state = state_dir(&home);
    activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activated");
    let candidate_digest = sha256_hex(&candidate);
    std::fs::write(
        image_path(&state, &entry, &candidate_digest),
        b"broken-current",
    )
    .expect("corrupt current");
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["self", "rollback"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("self rollback ok"), "{stdout}");
    assert!(stdout.contains(&old_digest), "{stdout}");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(3));
    assert_eq!(journal["current"]["digest"], json!(old_digest));
    assert!(journal["rollback"].is_null());
    let old_self = format!("SELF:{}", image_file_name(&old_digest));
    let (code, stdout, _stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(&old_self), "{stdout}");
    let journal_before =
        std::fs::read(journal_path(&state, &entry)).expect("journal");
    let (code, stdout, _stderr) = run_launcher(
        &entry,
        &home,
        &["self", "rollback", "--installation", "ignored"],
        &[],
        None,
    );
    assert_eq!(code, Some(0), "not intercepted: {stdout}");
    assert!(stdout.contains("ARG:self"), "forwarded: {stdout}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&inner);

    let (inner, home, entry) = setup("recovery-health-inner");
    let comspec = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows\\System32\\cmd.exe"));
    let unhealthy = std::fs::read(&comspec).expect("system cmd.exe");
    let state = state_dir(&home);
    let unhealthy_digest = sha256_hex(&unhealthy);
    let root_dir = installation_root(&state, &entry);
    std::fs::create_dir_all(root_dir.join("images")).expect("images dir");
    std::fs::write(
        root_dir.join("images").join(image_file_name(&unhealthy_digest)),
        &unhealthy,
    )
    .expect("unhealthy image");
    let key = entry_key(&entry);
    let broken_digest = "0".repeat(64);
    let journal = json!({
        "schema": 1,
        "kind": "self-installation-journal",
        "installation_key": key,
        "generation": 1,
        "current": {
            "digest": broken_digest,
            "bytes": 10,
            "version": VERSION,
            "run_id": "run-broken",
        },
        "rollback": {
            "digest": unhealthy_digest,
            "bytes": unhealthy.len(),
            "version": VERSION,
            "run_id": "run-unhealthy",
        },
    });
    std::fs::write(
        journal_path(&state, &entry),
        serde_json::to_vec(&journal).expect("journal json"),
    )
    .expect("journal");
    let journal_before =
        std::fs::read(journal_path(&state, &entry)).expect("journal");
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["self", "rollback"], &[], None);
    assert_ne!(code, Some(0));
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("SELF_LAUNCH_HEALTH_FAILED"), "{stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before
    );
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["/c", "echo", "FALLBACK"], &[], None);
    assert_ne!(code, Some(0));
    assert!(
        stdout.is_empty(),
        "unhealthy rollback is never spawned: {stdout}"
    );
    assert!(stderr.contains("SELF_LAUNCH_HEALTH_FAILED"), "{stderr}");
    assert!(!stderr.contains("FALLBACK"), "{stderr}");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&inner);
}

#[test]
fn real_temp_installation_survives_activation_while_old_image_runs_and_rolls_back()
 {
    let root = scratch("real");
    let (inner, home, entry) = setup("real-inner");
    let old = helper_bytes(b"old");
    let candidate = helper_bytes(b"candidate");
    let old_digest = init_installation(&inner, &home, &entry, &old, "run-old");
    let state = state_dir(&home);
    let journal_before =
        std::fs::read(journal_path(&state, &entry)).expect("journal");
    let bad_receipt_stage = {
        let stage =
            write_stage(&inner, "bad-stage", &candidate, "build-run-bad");
        let receipt = json!({
            "schema": 1,
            "kind": "self-build",
            "run_id": "build-run-bad",
            "status": "ok",
            "candidate_digest": sha256_hex(b"not-the-candidate"),
            "version": VERSION,
            "candidate_bytes": candidate.len(),
        });
        std::fs::write(
            stage.join("self-build.json"),
            serde_json::to_vec(&receipt).expect("receipt"),
        )
        .expect("bad receipt");
        stage
    };
    let failure = activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&bad_receipt_stage)
            .with_run_id("run-bad"),
        &HostSeam,
    )
    .expect_err("digest mismatch refused");
    assert_eq!(failure.code(), "SELF_ACTIVATE_DIGEST_MISMATCH");
    assert_eq!(
        std::fs::read(journal_path(&state, &entry)).expect("journal"),
        journal_before,
        "pre-commit failure leaves the journal unchanged"
    );
    let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
    let mut command = child_command(&entry);
    home_env(&mut command, &home);
    command
        .arg("--hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut launcher = command.spawn().expect("launcher hold");
    let mut stdout = BufReader::new(launcher.stdout.take().expect("stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("ready line");
    assert!(line.contains("READY"), "{line}");
    assert!(launcher.try_wait().expect("status").is_none());
    let success = activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activation while old image runs");
    assert_eq!(success.previous_digest(), old_digest);
    assert!(
        launcher.try_wait().expect("status").is_none(),
        "old process keeps running"
    );
    let old_image = image_path(&state, &entry, &old_digest);
    assert!(old_image.exists(), "old image is kept as the rollback image");
    let candidate_digest = sha256_hex(&candidate);
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(2));
    assert_eq!(journal["current"]["digest"], json!(candidate_digest));
    assert_eq!(journal["rollback"]["digest"], json!(old_digest));
    launcher.stdin.take().expect("stdin").write_all(b"go\n").expect("release");
    let mut released = String::new();
    stdout.read_line(&mut released).expect("released line");
    assert!(released.contains("RELEASED"), "{released}");
    assert!(launcher.wait().expect("wait").success());
    let (code, stdout2, stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let candidate_self =
        format!("SELF:{}", image_file_name(&candidate_digest));
    assert!(stdout2.contains(&candidate_self), "{stdout2}");
    rollback(
        &RollbackRequest::new(&entry, &state).with_run_id("run-rollback"),
        &HostSeam,
    )
    .expect("rollback");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(3));
    assert_eq!(journal["current"]["digest"], json!(old_digest));
    assert!(journal["rollback"].is_null());
    let old_self = format!("SELF:{}", image_file_name(&old_digest));
    let (code, stdout3, _stderr) = run_launcher(&entry, &home, &[], &[], None);
    assert_eq!(code, Some(0));
    assert!(stdout3.contains(&old_self), "{stdout3}");
    assert_eq!(
        std::fs::metadata(&entry).expect("entry").len(),
        std::fs::metadata(launcher_source()).expect("launcher").len(),
        "the entry remains the launcher"
    );
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn self_install_installs_migrates_stage_images_and_refuses_the_running_entry()
{
    let root = scratch("install");
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let runtime = root.join("runtime");
    std::fs::create_dir_all(&runtime).expect("runtime");
    let siralos =
        runtime.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    link_or_copy(&PathBuf::from(env!("CARGO_BIN_EXE_siralos")), &siralos);
    let launcher_path = runtime
        .join(format!("siralos-launcher{}", std::env::consts::EXE_SUFFIX));
    let launcher_bytes = helper_bytes(b"standin-launcher");
    std::fs::write(&launcher_path, &launcher_bytes)
        .expect("stand-in launcher");
    let state = state_dir(&home);
    let legacy = helper_bytes(b"legacy");
    let entry = root
        .join("installed")
        .join(format!("entry{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(entry.parent().expect("parent"))
        .expect("installed dir");
    std::fs::write(&entry, &legacy).expect("legacy entry");
    let digest = sha256_hex(&legacy);
    let unreferenced_target =
        image_path(&state, &entry, &sha256_hex(b"unreferenced-install-image"));
    std::fs::create_dir_all(unreferenced_target.parent().expect("parent"))
        .expect("images dir");
    std::fs::write(&unreferenced_target, b"unreferenced-install-image")
        .expect("unreferenced");
    let mut command = child_command(&siralos);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("install"),
            OsString::from("--entry"),
            entry.as_os_str().to_owned(),
        ])
        .output()
        .expect("self install");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("self install ok"), "{stdout}");
    assert_eq!(std::fs::read(&entry).expect("entry"), launcher_bytes);
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(1));
    assert_eq!(journal["current"]["digest"], json!(digest));
    assert_eq!(journal["current"]["version"], json!(VERSION));
    assert!(journal["rollback"].is_null());
    assert!(image_path(&state, &entry, &digest).exists());
    assert!(
        !unreferenced_target.exists(),
        "install collects unreferenced images"
    );
    assert!(stdout.contains("1 unreferenced image(s) removed"), "{stdout}");
    let mut command = child_command(&siralos);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("install"),
            OsString::from("--entry"),
            entry.as_os_str().to_owned(),
        ])
        .output()
        .expect("self install again");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("already installed"), "{stdout}");
    let mut command = child_command(&siralos);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("install"),
            OsString::from("--entry"),
            siralos.as_os_str().to_owned(),
        ])
        .output()
        .expect("self install running");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(!output.status.success());
    assert!(stdout.contains("SELF_INSTALL_ENTRY_RUNNING"), "{stdout}");
    assert!(!journal_path(&state, &siralos).exists());
    let stage_entry = root
        .join("fresh")
        .join(format!("entry{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(stage_entry.parent().expect("parent"))
        .expect("fresh dir");
    let candidate = helper_bytes(b"candidate");
    let stage = write_stage(&root, "stage", &candidate, "build-run-stage");
    let mut command = child_command(&siralos);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("install"),
            OsString::from("--entry"),
            stage_entry.as_os_str().to_owned(),
            OsString::from("--stage"),
            stage.as_os_str().to_owned(),
        ])
        .output()
        .expect("self install stage");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stdout: {stdout} stderr: {stderr}");
    assert_eq!(std::fs::read(&stage_entry).expect("entry"), launcher_bytes);
    let journal = read_journal(&state, &stage_entry);
    assert_eq!(journal["current"]["digest"], json!(sha256_hex(&candidate)));
    assert_eq!(journal["current"]["run_id"], json!("build-run-stage"));
    assert!(journal["rollback"].is_null());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn self_install_without_entry_is_a_path_free_usage_error() {
    let root = scratch("install-no-entry");
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    for args in
        [vec!["self", "install"], vec!["self", "install", "--stage", "out"]]
    {
        let mut command =
            child_command(&PathBuf::from(env!("CARGO_BIN_EXE_siralos")));
        home_env(&mut command, &home);
        let output = command.args(args).output().expect("self install");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.code(),
            Some(2),
            "stdout: {stdout} stderr: {stderr}"
        );
        assert!(stdout.is_empty(), "{stdout}");
        assert!(
            stderr.contains("`self install` requires `--entry <path>`"),
            "{stderr}"
        );
        assert!(
            stderr.contains("Try `siralos --help` for usage."),
            "{stderr}"
        );
        assert!(!state_dir(&home).exists(), "missing --entry wrote state");
    }
    let mut command =
        child_command(&PathBuf::from(env!("CARGO_BIN_EXE_siralos")));
    home_env(&mut command, &home);
    let output = command.arg("--help").output().expect("help");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("siralos self install --entry <path> [--stage <dir>]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("--entry <path>, required; there is no default entry"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "A plain entry without an installation journal is refused"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "migrate once using `siralos self install --entry <path>`"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("rename-aside"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn windows_gc_skips_a_running_image_and_removes_it_on_a_later_activation() {
    let root = scratch("gc-running");
    let (inner, home, entry) = setup("gc-running-inner");
    let old = helper_bytes(b"old");
    let extra = helper_bytes(b"extra");
    let candidate = helper_bytes(b"candidate");
    let next = helper_bytes(b"next");
    init_installation(&inner, &home, &entry, &old, "run-old");
    let state = state_dir(&home);
    let extra_digest = sha256_hex(&extra);
    let extra_path = image_path(&state, &entry, &extra_digest);
    std::fs::write(&extra_path, &extra).expect("extra image");
    let mut extra_command = child_command(&extra_path);
    extra_command
        .arg("--hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut extra_child = extra_command.spawn().expect("extra running");
    let mut extra_stdout =
        BufReader::new(extra_child.stdout.take().expect("extra stdout"));
    let mut line = String::new();
    extra_stdout.read_line(&mut line).expect("extra ready");
    assert!(line.contains("READY"), "{line}");
    let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
    let success = activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activated with running unreferenced image");
    let cleanup = success.cleanup();
    assert_eq!(cleanup.failed(), 1, "running image delete refused on Windows");
    assert!(extra_path.exists());
    assert!(
        success
            .summary_line()
            .contains("cleanup incomplete: 1 image(s) not removed")
    );
    extra_child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"go\n")
        .expect("release");
    assert!(extra_child.wait().expect("wait extra").success());
    let stage = {
        let _ = std::fs::remove_dir_all(inner.join("stage"));
        write_stage(&inner, "stage", &next, "build-run-next")
    };
    let success = activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate-next"),
        &HostSeam,
    )
    .expect("next activation");
    let cleanup = success.cleanup();
    assert_eq!(cleanup.failed(), 0);
    assert!(
        !extra_path.exists(),
        "running image removed on a later activation"
    );
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}
fn wait_for_file(path: &Path) {
    for _ in 0..500 {
        if path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("marker not created: {}", path.display());
}

#[test]
fn killed_processes_at_journal_points_leave_a_complete_old_or_new_journal() {
    let root = scratch("kill-points");
    let (inner, home, entry) = setup("kill-points-inner");
    let old = helper_bytes(b"old");
    let old_digest = init_installation(&inner, &home, &entry, &old, "run-old");
    let state = state_dir(&home);
    let journal = journal_path(&state, &entry);
    let old_journal = std::fs::read(&journal).expect("old journal");
    let old_json: Value =
        serde_json::from_slice(&old_journal).expect("old json");
    let candidate = helper_bytes(b"candidate");
    let candidate_digest = sha256_hex(&candidate);
    let key = entry_key(&entry);
    let new_json = json!({
        "schema": 1,
        "kind": "self-installation-journal",
        "installation_key": key,
        "generation": 2,
        "current": {
            "digest": candidate_digest,
            "bytes": candidate.len(),
            "version": VERSION,
            "run_id": "build-run-kill",
        },
        "rollback": old_json["current"].clone(),
    });
    let new_journal = serde_json::to_vec(&new_json).expect("new json");
    let old_file = inner.join("old-journal.bin");
    let new_file = inner.join("new-journal.bin");
    std::fs::write(&old_file, &old_journal).expect("old file");
    std::fs::write(&new_file, &new_journal).expect("new file");
    let helper = PathBuf::from(env!("CARGO_BIN_EXE_siralos-test-helper"));
    let marker_stage = inner.join("marker-stage");
    let mut stage_child = child_command(&helper);
    stage_child
        .args([
            OsString::from("--stage-journal-hold"),
            journal.as_os_str().to_owned(),
            new_file.as_os_str().to_owned(),
            marker_stage.as_os_str().to_owned(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        stage_child.creation_flags(0x0800_0000);
    }
    let mut stage_child = stage_child.spawn().expect("stage child");
    wait_for_file(&marker_stage);
    let _ = stage_child.kill();
    let _ = stage_child.wait();
    let staged_old =
        std::fs::read(&journal).expect("journal after stage kill");
    assert_eq!(staged_old, old_journal, "staging never replaces the journal");
    let parsed: Value =
        serde_json::from_slice(&staged_old).expect("old complete");
    assert_eq!(parsed["generation"], json!(1));
    assert_eq!(parsed["current"]["digest"], json!(old_digest));
    let marker_commit = inner.join("marker-commit");
    let mut commit_child = child_command(&helper);
    commit_child
        .args([
            OsString::from("--commit-journal-hold"),
            journal.as_os_str().to_owned(),
            old_file.as_os_str().to_owned(),
            new_file.as_os_str().to_owned(),
            marker_commit.as_os_str().to_owned(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        commit_child.creation_flags(0x0800_0000);
    }
    let mut commit_child = commit_child.spawn().expect("commit child");
    wait_for_file(&marker_commit);
    let _ = commit_child.kill();
    let _ = commit_child.wait();
    let committed =
        std::fs::read(&journal).expect("journal after commit kill");
    assert_eq!(committed, new_journal, "committed journal is complete");
    let parsed: Value =
        serde_json::from_slice(&committed).expect("new complete");
    assert_eq!(parsed["generation"], json!(2));
    assert_eq!(parsed["current"]["digest"], json!(candidate_digest));
    assert_eq!(parsed["rollback"]["digest"], json!(old_digest));
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn real_cli_install_with_the_built_launcher_and_launch_through_the_entry() {
    let root = scratch("real-install");
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let runtime = root.join("runtime");
    std::fs::create_dir_all(&runtime).expect("runtime");
    let siralos =
        runtime.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    let launcher = runtime
        .join(format!("siralos-launcher{}", std::env::consts::EXE_SUFFIX));
    link_or_copy(&PathBuf::from(env!("CARGO_BIN_EXE_siralos")), &siralos);
    link_or_copy(
        &PathBuf::from(env!("CARGO_BIN_EXE_siralos-launcher")),
        &launcher,
    );
    let launcher_len = std::fs::metadata(&launcher).expect("launcher").len();
    let legacy = helper_bytes(b"legacy");
    let entry = root
        .join("installed")
        .join(format!("entry{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(entry.parent().expect("parent"))
        .expect("installed dir");
    std::fs::write(&entry, &legacy).expect("legacy entry");
    let mut command = child_command(&siralos);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("install"),
            OsString::from("--entry"),
            entry.as_os_str().to_owned(),
        ])
        .output()
        .expect("real self install");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("self install ok"), "{stdout}");
    let state = state_dir(&home);
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["current"]["digest"], json!(sha256_hex(&legacy)));
    assert_eq!(
        std::fs::metadata(&entry).expect("entry").len(),
        launcher_len,
        "the entry holds the real built launcher binary"
    );
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--version"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("siralos 0.1.0"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn real_cli_activate_and_rollback_from_an_image_path_target_the_journal() {
    let root = scratch("real-cli");
    let (inner, home, entry) = setup("real-cli-inner");
    let state = state_dir(&home);
    let product = PathBuf::from(env!("CARGO_BIN_EXE_siralos"));
    let old = helper_bytes(b"old");
    let old_digest = sha256_hex(&old);
    let old_image = image_path(&state, &entry, &old_digest);
    std::fs::create_dir_all(old_image.parent().expect("images dir"))
        .expect("images dir");
    std::fs::write(&old_image, &old).expect("old image");
    let consumer_digest = sha256_hex(b"debug-consumer-image-path");
    let consumer = image_path(&state, &entry, &consumer_digest);
    if std::fs::hard_link(&product, &consumer).is_err() {
        std::fs::copy(&product, &consumer).expect("copy product consumer");
    }
    let journal = json!({
        "schema": 1,
        "kind": "self-installation-journal",
        "installation_key": entry_key(&entry),
        "generation": 1,
        "current": {
            "digest": old_digest,
            "bytes": old.len(),
            "version": VERSION,
            "run_id": "run-old",
        },
        "rollback": null,
    });
    let path = journal_path(&state, &entry);
    std::fs::create_dir_all(path.parent().expect("root dir"))
        .expect("root dir");
    std::fs::write(&path, serde_json::to_vec(&journal).expect("journal json"))
        .expect("journal");
    let entry_before = std::fs::read(&entry).expect("entry");
    let candidate = helper_bytes(b"candidate");
    let candidate_digest = sha256_hex(&candidate);
    let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
    let stage_text = stage.to_string_lossy().into_owned();
    let mut command = child_command(&consumer);
    home_env(&mut command, &home);
    let output = command
        .args([
            OsString::from("self"),
            OsString::from("activate"),
            OsString::from("--stage"),
            OsString::from(&stage_text),
        ])
        .output()
        .expect("self activate from image path");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("self activate ok"), "{stdout}");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(2));
    assert_eq!(journal["current"]["digest"], json!(candidate_digest));
    assert_eq!(journal["rollback"]["digest"], json!(old_digest));
    let candidate_self =
        format!("SELF:{}", image_file_name(&candidate_digest));
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--report"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains(&candidate_self), "{stdout}");
    let consumer_rollback = image_path(
        &state,
        &entry,
        &sha256_hex(b"debug-consumer-rollback-image-path"),
    );
    if std::fs::hard_link(&product, &consumer_rollback).is_err() {
        std::fs::copy(&product, &consumer_rollback)
            .expect("copy product rollback consumer");
    }
    let mut command = child_command(&consumer_rollback);
    home_env(&mut command, &home);
    let output = command
        .args([OsString::from("self"), OsString::from("rollback")])
        .output()
        .expect("self rollback from image path");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("self rollback ok"), "{stdout}");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(3));
    assert_eq!(journal["current"]["digest"], json!(old_digest));
    assert!(journal["rollback"].is_null());
    let old_self = format!("SELF:{}", image_file_name(&old_digest));
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--report"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains(&old_self), "{stdout}");
    assert_eq!(std::fs::read(&entry).expect("entry"), entry_before);
    assert_eq!(
        std::fs::metadata(&entry).expect("entry").len(),
        std::fs::metadata(launcher_source()).expect("launcher").len()
    );
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn launcher_auto_rollback_keeps_stdout_clean_and_writes_path_free_stderr_notice()
 {
    let root = scratch("auto-notice");
    let (inner, home, entry) = setup("auto-notice-inner");
    let old = helper_bytes(b"old");
    let candidate = helper_bytes(b"candidate");
    let old_digest = init_installation(&inner, &home, &entry, &old, "run-old");
    let state = state_dir(&home);
    let stage = write_stage(&inner, "stage", &candidate, "build-run-cand");
    activate(
        &ActivateRequest::new(&entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activated");
    let candidate_digest = sha256_hex(&candidate);
    std::fs::write(
        image_path(&state, &entry, &candidate_digest),
        vec![b'X'; candidate.len()],
    )
    .expect("corrupt current with digest mismatch");
    let (code, stdout, stderr) = run_launcher(
        &entry,
        &home,
        &["--print", "hello", "--json"],
        &[],
        None,
    );
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    let record: Value =
        serde_json::from_str(stdout.trim()).expect("clean JSON stdout");
    assert_eq!(record["failure"], Value::Null);
    assert_eq!(record["cancelled"], json!(false));
    assert_eq!(record["answer"], json!("hello"));
    assert!(
        !stdout.contains("automatic rollback"),
        "notice never pollutes stdout: {stdout}"
    );
    let notice = format!(
        "siralos: automatic rollback: restored version {VERSION} (sha256 {old_digest}) because the current image could not be started\n"
    );
    assert_eq!(stderr, notice, "notice only on stderr");
    let inner_text = inner.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    assert!(!stderr.contains(&inner_text), "{stderr}");
    assert!(!stderr.contains(&home_text), "{stderr}");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(3));
    assert_eq!(journal["current"]["digest"], json!(old_digest));
    assert!(journal["rollback"].is_null());
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn launcher_auto_rolls_back_when_the_validated_current_image_fails_to_spawn() {
    let root = scratch("auto-spawn");
    let (inner, home, entry) = setup("auto-spawn-inner");
    let state = state_dir(&home);
    let old = helper_bytes(b"old");
    let old_digest = sha256_hex(&old);
    let old_image = image_path(&state, &entry, &old_digest);
    std::fs::create_dir_all(old_image.parent().expect("images"))
        .expect("images dir");
    std::fs::write(&old_image, &old).expect("old image");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &old_image,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("old image executable");
    }
    let junk = b"not-a-runnable-image".to_vec();
    let junk_digest = sha256_hex(&junk);
    let junk_image = image_path(&state, &entry, &junk_digest);
    std::fs::write(&junk_image, &junk).expect("junk current");
    let key = entry_key(&entry);
    let journal = json!({
        "schema": 1,
        "kind": "self-installation-journal",
        "installation_key": key,
        "generation": 1,
        "current": {
            "digest": junk_digest,
            "bytes": junk.len(),
            "version": VERSION,
            "run_id": "run-junk",
        },
        "rollback": {
            "digest": old_digest,
            "bytes": old.len(),
            "version": VERSION,
            "run_id": "run-old",
        },
    });
    let path = journal_path(&state, &entry);
    std::fs::create_dir_all(path.parent().expect("root")).expect("root dir");
    std::fs::write(&path, serde_json::to_vec(&journal).expect("json"))
        .expect("journal");
    let (code, stdout, stderr) = run_launcher(
        &entry,
        &home,
        &["--report"],
        &[("SIRALOS_TEST_ENV", "rollback-env")],
        Some("rollback-input\n"),
    );
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    let old_self = format!("SELF:{}", image_file_name(&old_digest));
    for expected in [
        "ARG:0:--report",
        "ENV:rollback-env",
        "STDIN:rollback-input",
        old_self.as_str(),
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout:?}"
        );
    }
    let notice = format!(
        "siralos: automatic rollback: restored version {VERSION} (sha256 {old_digest}) because the current image could not be started"
    );
    assert!(stderr.contains(&notice), "{stderr}");
    assert!(stderr.contains("STDERR:helper"), "{stderr}");
    assert!(
        !stdout.contains("automatic rollback"),
        "notice never pollutes stdout: {stdout}"
    );
    let inner_text = inner.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    assert!(!stderr.contains(&inner_text), "{stderr}");
    assert!(!stderr.contains(&home_text), "{stderr}");
    let journal = read_journal(&state, &entry);
    assert_eq!(journal["generation"], json!(2));
    assert_eq!(journal["current"]["digest"], json!(old_digest));
    assert!(journal["rollback"].is_null());
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}

fn auto_rollback_journal_bytes(
    inner: &Path,
    home: &Path,
    entry: &Path,
) -> (PathBuf, Vec<u8>, Vec<u8>) {
    let old = helper_bytes(b"old");
    let candidate = helper_bytes(b"candidate");
    init_installation(inner, home, entry, &old, "run-old");
    let state = state_dir(home);
    let stage = write_stage(inner, "stage", &candidate, "build-run-cand");
    activate(
        &ActivateRequest::new(entry, &state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &HostSeam,
    )
    .expect("activated");
    let journal = journal_path(&state, entry);
    let old_journal = std::fs::read(&journal).expect("old journal");
    let old_json: Value =
        serde_json::from_slice(&old_journal).expect("old json");
    let new_json = json!({
        "schema": 1,
        "kind": "self-installation-journal",
        "installation_key": entry_key(entry),
        "generation": 3,
        "current": old_json["rollback"].clone(),
        "rollback": null,
    });
    let new_journal = serde_json::to_vec(&new_json).expect("new json");
    (journal, old_journal, new_journal)
}

#[test]
fn killed_processes_at_auto_rollback_journal_points_leave_complete_old_or_new_journal()
 {
    let root = scratch("auto-kill");
    let (inner, home, entry) = setup("auto-kill-stage-inner");
    let (journal, old_journal, new_journal) =
        auto_rollback_journal_bytes(&inner, &home, &entry);
    let old_file = inner.join("old-auto-journal.bin");
    let new_file = inner.join("new-auto-journal.bin");
    std::fs::write(&old_file, &old_journal).expect("old file");
    std::fs::write(&new_file, &new_journal).expect("new file");
    let helper = PathBuf::from(env!("CARGO_BIN_EXE_siralos-test-helper"));
    let marker_stage = inner.join("auto-marker-stage");
    let mut stage_child = child_command(&helper);
    stage_child
        .args([
            OsString::from("--stage-journal-hold"),
            journal.as_os_str().to_owned(),
            new_file.as_os_str().to_owned(),
            marker_stage.as_os_str().to_owned(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut stage_child = stage_child.spawn().expect("stage child");
    wait_for_file(&marker_stage);
    let _ = stage_child.kill();
    let _ = stage_child.wait();
    let staged = std::fs::read(&journal).expect("journal after stage kill");
    assert_eq!(staged, old_journal, "staging never replaces the journal");
    let parsed: Value = serde_json::from_slice(&staged).expect("old complete");
    assert_eq!(parsed["generation"], json!(2));
    assert!(parsed["rollback"].is_object());
    // The old journal is still the state the next launch sees; corrupting the
    // current image makes that next launch retry and commit the rollback.
    let state = state_dir(&home);
    let current_digest = sha256_hex(&helper_bytes(b"candidate"));
    std::fs::write(
        image_path(&state, &entry, &current_digest),
        b"corrupt-auto-kill",
    )
    .expect("corrupt current");
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--version"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("siralos 0.1.0"), "{stdout}");
    assert!(stderr.contains("automatic rollback"), "{stderr}");
    let committed_by_retry = std::fs::read(&journal).expect("journal");
    let retried: Value =
        serde_json::from_slice(&committed_by_retry).expect("json");
    assert_eq!(retried["generation"], json!(3));
    assert!(retried["rollback"].is_null());
    assert_eq!(
        retried["current"],
        serde_json::from_slice::<Value>(&new_journal).expect("new")["current"]
    );
    let _ = std::fs::remove_dir_all(&inner);

    let (inner, home, entry) = setup("auto-kill-commit-inner");
    let (journal, old_journal, new_journal) =
        auto_rollback_journal_bytes(&inner, &home, &entry);
    let old_file = inner.join("old-auto-journal.bin");
    let new_file = inner.join("new-auto-journal.bin");
    std::fs::write(&old_file, &old_journal).expect("old file");
    std::fs::write(&new_file, &new_journal).expect("new file");
    let marker_commit = inner.join("auto-marker-commit");
    let mut commit_child = child_command(&helper);
    commit_child
        .args([
            OsString::from("--commit-journal-hold"),
            journal.as_os_str().to_owned(),
            old_file.as_os_str().to_owned(),
            new_file.as_os_str().to_owned(),
            marker_commit.as_os_str().to_owned(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut commit_child = commit_child.spawn().expect("commit child");
    wait_for_file(&marker_commit);
    let _ = commit_child.kill();
    let _ = commit_child.wait();
    let committed =
        std::fs::read(&journal).expect("journal after commit kill");
    assert_eq!(committed, new_journal, "committed journal is complete");
    let parsed: Value =
        serde_json::from_slice(&committed).expect("new complete");
    assert_eq!(parsed["generation"], json!(3));
    assert!(parsed["rollback"].is_null());
    let (code, stdout, stderr) =
        run_launcher(&entry, &home, &["--version"], &[], None);
    assert_eq!(code, Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("siralos 0.1.0"), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        std::fs::read(&journal).expect("journal"),
        new_journal,
        "the next launch spawns the restored current without rewriting"
    );
    let _ = std::fs::remove_dir_all(&inner);
    let _ = std::fs::remove_dir_all(&root);
}
