//! Append-only approval audit records under the trusted user state
//! directory (decision 183, slice a2).
//!
//! The Host writes exactly one bounded record per prepared approval
//! decision and its terminal execution status. Records live in
//! STATE_DIR/approval-audit/records.jsonl: JSON Lines, one record per
//! line, appended with no rewrite of earlier lines. The file is bounded,
//! and a record that cannot be appended returns an error the application
//! reports through its bounded failure ledger; the record is never
//! silently dropped.
//!
//! Records carry a tool name, two SHA-256 digests, the task revision, the
//! closed verdict vocabulary, and the terminal status. They carry no
//! environment value, no credential, and no host path.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use siralos_core::tool::audit::{ApprovalAudit, ApprovalAuditRecord};

/// Directory beneath the trusted state directory.
pub const APPROVAL_AUDIT_DIR: &str = "approval-audit";

/// Append-only record file name.
pub const APPROVAL_AUDIT_FILE: &str = "records.jsonl";

/// Maximum bytes of one encoded record line.
pub const MAX_APPROVAL_AUDIT_RECORD_BYTES: usize = 512;

/// Maximum bytes the append-only file may reach before a write is
/// refused loudly.
pub const MAX_APPROVAL_AUDIT_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// The file-backed approval audit store.
#[derive(Debug, Clone)]
pub struct ApprovalAuditLog {
    state_root: Option<PathBuf>,
}

impl ApprovalAuditLog {
    /// Resolve the trusted user state directory at construction.
    ///
    /// A missing directory is not an error here: the first write reports
    /// the bounded reason instead, and the application reports that.
    #[must_use]
    pub fn from_state_dir() -> Self {
        Self { state_root: crate::paths::state_dir().ok() }
    }

    /// Open the store beneath one explicit state directory.
    ///
    /// Tests inject a temporary root; production resolves the trusted
    /// user state directory.
    #[must_use]
    pub fn at(state_dir: &Path) -> Self {
        Self { state_root: Some(state_dir.to_path_buf()) }
    }

    /// The file this store appends to, when the root is known.
    #[must_use]
    pub fn path(&self) -> Option<PathBuf> {
        self.state_root.as_ref().map(|root| {
            root.join(APPROVAL_AUDIT_DIR).join(APPROVAL_AUDIT_FILE)
        })
    }

    /// Append one encoded line, refusing special files and the size
    /// bound.
    fn append(&self, line: &[u8]) -> Result<(), String> {
        let root = self.state_root.as_ref().ok_or_else(|| {
            "the trusted user state directory could not be resolved".to_owned()
        })?;
        let directory = root.join(APPROVAL_AUDIT_DIR);
        std::fs::create_dir_all(&directory).map_err(|_| {
            "the approval audit directory could not be created".to_owned()
        })?;
        let path = directory.join(APPROVAL_AUDIT_FILE);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(
                    "the approval audit log could not be inspected".to_owned()
                );
            }
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file() =>
            {
                return Err(
                    "the approval audit log is not a regular file".to_owned()
                );
            }
            Ok(metadata) => {
                let needed = metadata.len().saturating_add(line.len() as u64);
                if needed > MAX_APPROVAL_AUDIT_LOG_BYTES {
                    return Err(
                        "the approval audit log reached its size bound"
                            .to_owned(),
                    );
                }
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|_| {
            "the approval audit log could not be opened".to_owned()
        })?;
        file.write_all(line).map_err(|_| {
            "the approval audit record could not be written".to_owned()
        })
    }
}

impl ApprovalAudit for ApprovalAuditLog {
    fn record(&self, record: &ApprovalAuditRecord) -> Result<(), String> {
        let value = serde_json::json!({
            "tool": record.tool_name(),
            "plan_digest": record.plan_digest(),
            "approval_digest": record.approval_digest(),
            "task_revision": record.task_revision(),
            "verdict": record.verdict().as_str(),
            "terminal_status": record.terminal_status(),
        });
        let mut line = serde_json::to_string(&value).map_err(|_| {
            "the approval audit record could not be encoded".to_owned()
        })?;
        if line.len() > MAX_APPROVAL_AUDIT_RECORD_BYTES {
            return Err(
                "the approval audit record exceeds its bound".to_owned()
            );
        }
        // The newline joins the record in the same buffer before the single
        // write, so a record is never split across two append writes.
        line.push('\n');
        self.append(line.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APPROVAL_AUDIT_DIR, APPROVAL_AUDIT_FILE, ApprovalAuditLog,
        MAX_APPROVAL_AUDIT_LOG_BYTES,
    };
    use siralos_core::tool::{
        ApprovalAudit, ApprovalAuditRecord, ApprovalAuditVerdict,
    };
    use std::path::{Path, PathBuf};

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "siralos-audit-{label}-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch root");
        path
    }

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn record(
        verdict: ApprovalAuditVerdict,
        terminal_status: &'static str,
    ) -> ApprovalAuditRecord {
        let plan = digest('a');
        let approval = digest('b');
        ApprovalAuditRecord::new(
            "bash",
            Some(&plan),
            &approval,
            Some(9),
            verdict,
            terminal_status,
        )
        .expect("valid record")
    }

    fn read_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .expect("audit file readable")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn records_append_under_the_explicit_state_root() {
        let root = scratch("append");
        let log = ApprovalAuditLog::at(&root);
        let expected = root.join(APPROVAL_AUDIT_DIR).join(APPROVAL_AUDIT_FILE);
        assert_eq!(log.path(), Some(expected.clone()));
        log.record(&record(ApprovalAuditVerdict::Approved, "success"))
            .expect("first record");
        log.record(&record(ApprovalAuditVerdict::Denied, "denied"))
            .expect("second record");
        log.record(&record(ApprovalAuditVerdict::Cancelled, "cancelled"))
            .expect("third record");
        let lines = read_lines(&expected);
        assert_eq!(lines.len(), 3, "append-only, one line per record");
        let first: serde_json::Value =
            serde_json::from_str(&lines[0]).expect("json record");
        assert_eq!(first["tool"], "bash");
        assert_eq!(first["plan_digest"], digest('a'));
        assert_eq!(first["approval_digest"], digest('b'));
        assert_eq!(first["task_revision"], 9);
        assert_eq!(first["verdict"], "approved");
        assert_eq!(first["terminal_status"], "success");
        let third: serde_json::Value =
            serde_json::from_str(&lines[2]).expect("json record");
        assert_eq!(third["verdict"], "cancelled");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_default_store_lives_under_the_trusted_state_directory() {
        let Some(state) = crate::paths::state_dir().ok() else {
            return;
        };
        let expected =
            state.join(APPROVAL_AUDIT_DIR).join(APPROVAL_AUDIT_FILE);
        assert_eq!(
            ApprovalAuditLog::from_state_dir().path(),
            Some(expected),
            "the production store appends under the trusted state directory"
        );
    }

    #[test]
    fn records_carry_no_secret_and_no_host_path() {
        let root = scratch("shape");
        let log = ApprovalAuditLog::at(&root);
        log.record(&record(ApprovalAuditVerdict::RecheckDenied, "denied"))
            .expect("record");
        let path = log.path().expect("path");
        let text = std::fs::read_to_string(&path).expect("audit file");
        assert!(!text.contains('/'), "{text}");
        assert!(!text.contains('\\'), "{text}");
        assert!(!text.contains("API_KEY"), "{text}");
        assert!(!text.contains("TOKEN"), "{text}");
        let value: serde_json::Value =
            serde_json::from_str(text.trim_end()).expect("json record");
        assert_eq!(
            value
                .as_object()
                .expect("object")
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            [
                "approval_digest",
                "plan_digest",
                "task_revision",
                "terminal_status",
                "tool",
                "verdict",
            ],
            "the record shape is the closed six-field vocabulary"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_special_file_is_refused_loudly() {
        let root = scratch("special");
        let directory = root.join(APPROVAL_AUDIT_DIR);
        std::fs::create_dir_all(directory.join(APPROVAL_AUDIT_FILE))
            .expect("fixture directory named like the log");
        let error = ApprovalAuditLog::at(&root)
            .record(&record(ApprovalAuditVerdict::Denied, "denied"))
            .expect_err("a directory is not a log");
        assert!(error.contains("not a regular file"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_size_bound_is_reported_not_silently_dropped() {
        let root = scratch("bound");
        let directory = root.join(APPROVAL_AUDIT_DIR);
        std::fs::create_dir_all(&directory).expect("fixture directory");
        let path = directory.join(APPROVAL_AUDIT_FILE);
        let file = std::fs::File::create(&path).expect("fixture file");
        file.set_len(MAX_APPROVAL_AUDIT_LOG_BYTES).expect("reach the bound");
        let error = ApprovalAuditLog::at(&root)
            .record(&record(ApprovalAuditVerdict::Denied, "denied"))
            .expect_err("the bound refuses the write");
        assert!(error.contains("reached its size bound"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_record_is_written_as_one_complete_newline_terminated_line() {
        let root = scratch("complete-line");
        let log = ApprovalAuditLog::at(&root);
        log.record(&record(ApprovalAuditVerdict::Approved, "success"))
            .expect("record");
        let path = log.path().expect("path");
        let bytes = std::fs::read(&path).expect("audit file");
        assert_eq!(bytes.last(), Some(&b'\n'), "records end in a newline");
        assert_eq!(
            bytes.iter().filter(|byte| **byte == b'\n').count(),
            1,
            "the record and its newline are one line"
        );
        let text = std::str::from_utf8(&bytes).expect("UTF-8 record");
        let value: serde_json::Value =
            serde_json::from_str(text).expect("complete JSON record");
        assert_eq!(value["terminal_status"], "success");
        assert_eq!(value["verdict"], "approved");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_log_size_bound_counts_the_newline_and_admits_an_exact_fit() {
        let root = scratch("exact-bound");
        let directory = root.join(APPROVAL_AUDIT_DIR);
        std::fs::create_dir_all(&directory).expect("fixture directory");
        let path = directory.join(APPROVAL_AUDIT_FILE);
        let log = ApprovalAuditLog::at(&root);
        log.record(&record(ApprovalAuditVerdict::Approved, "success"))
            .expect("measure one record");
        let line_len =
            std::fs::metadata(&path).expect("written record metadata").len();
        std::fs::remove_file(&path).expect("reset the measured file");
        let file = std::fs::File::create(&path).expect("fixture file");
        file.set_len(MAX_APPROVAL_AUDIT_LOG_BYTES - line_len)
            .expect("prefix at the bound");
        drop(file);
        log.record(&record(ApprovalAuditVerdict::Approved, "success"))
            .expect("the line that exactly fills the bound is admitted");
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").len(),
            MAX_APPROVAL_AUDIT_LOG_BYTES
        );
        let error = log
            .record(&record(ApprovalAuditVerdict::Denied, "denied"))
            .expect_err("one more record exceeds the bound");
        assert!(error.contains("reached its size bound"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unresolved_state_root_is_reported() {
        let store = ApprovalAuditLog { state_root: None };
        assert_eq!(store.path(), None);
        let error = store
            .record(&record(ApprovalAuditVerdict::Cancelled, "cancelled"))
            .expect_err("no root");
        assert!(error.contains("could not be resolved"), "{error}");
    }
}
