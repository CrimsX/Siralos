//! The append-only recovery ledger under a stage directory.
//!
//! The file lives at STAGE/recovery-ledger.jsonl and follows the approval
//! audit discipline: it is a regular file or it is refused, its size and its
//! line length are bounded, and every record it holds is validated by
//! siralos_core::recovery before it is returned or appended.
//!
//! Records carry no absolute path, no drive letter, no UNC prefix, and no
//! environment value: the core validation refuses each of those at parse time,
//! so a ledger cannot carry a host path into a report. The stage path itself is
//! never written into the file or into a refusal message.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use siralos_core::recovery::ledger::{
    AttemptEvidence, StepObservation, ValidatedLedger,
};
use siralos_core::recovery::report::MAX_RECOVERY_REPORT_BYTES;
use siralos_core::recovery::{
    MAX_RECOVERY_LINE_BYTES, MAX_RECOVERY_RECORDS, RecoveryRefusal,
    RefusalCode,
};

/// The append-only ledger file name inside a stage directory.
pub const RECOVERY_LEDGER_FILE: &str = "recovery-ledger.jsonl";

/// The Markdown report file name inside a stage directory.
pub const RECOVERY_REPORT_MARKDOWN_FILE: &str = "report.md";

/// The JSON report file name inside a stage directory.
pub const RECOVERY_REPORT_JSON_FILE: &str = "report.json";

/// Maximum bytes the ledger file may reach.
///
/// The bound is the record bound times one bounded line plus its separator, so
/// the line bound and the file bound cannot disagree.
pub const MAX_RECOVERY_LEDGER_BYTES: u64 =
    (MAX_RECOVERY_RECORDS as u64) * (MAX_RECOVERY_LINE_BYTES as u64 + 1);

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn absent() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerAbsent,
        "no recovery ledger exists under the stage directory",
    )
}

fn unreadable() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerUnreadable,
        "the recovery ledger could not be read",
    )
}

fn not_regular_file() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerNotRegularFile,
        "the recovery ledger is not a regular file",
    )
}

fn report_write_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerWriteFailed,
        "a recovery report could not be written",
    )
}

fn stage_not_directory() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerNotRegularFile,
        "the recovery stage is not a directory",
    )
}

fn report_not_regular_file() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerNotRegularFile,
        "a recovery report target is not a regular file",
    )
}

fn too_large() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerTooLarge,
        "the recovery ledger exceeds its byte bound",
    )
}

fn line_too_long() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerLineTooLong,
        "a ledger line exceeds the 1024-byte bound",
    )
}

fn record_limit() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerRecordLimit,
        "the recovery ledger exceeds its 64-record bound",
    )
}

/// The stage-directory recovery ledger.
#[derive(Debug, Clone)]
pub struct StageLedger {
    root: PathBuf,
}

impl StageLedger {
    /// Bind the ledger of one stage directory.
    ///
    /// Nothing is read, created, or validated here; every operation reports
    /// its own typed refusal.
    #[must_use]
    pub fn at(stage: &Path) -> Self {
        Self { root: stage.to_path_buf() }
    }

    /// The ledger file path this handle reads and appends.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(RECOVERY_LEDGER_FILE)
    }

    /// Read and validate the ledger in one pass.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_ABSENT when no ledger exists, LEDGER_NOT_REGULAR_FILE
    /// for a link or special file, LEDGER_TOO_LARGE above the file bound,
    /// LEDGER_LINE_TOO_LONG above the line bound, LEDGER_RECORD_LIMIT above
    /// the record bound, and every core validation refusal for the content.
    pub fn read(&self) -> Result<ValidatedLedger, RecoveryRefusal> {
        let path = self.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(absent());
            }
            Err(_) => return Err(unreadable()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(not_regular_file());
        }
        if metadata.len() > MAX_RECOVERY_LEDGER_BYTES {
            return Err(too_large());
        }
        let bytes = std::fs::read(&path).map_err(|_| unreadable())?;
        if bytes.len() as u64 > MAX_RECOVERY_LEDGER_BYTES {
            return Err(too_large());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            refusal(
                RefusalCode::LedgerLineMalformed,
                "the recovery ledger is not UTF-8 text",
            )
        })?;
        let mut lines: Vec<&str> = Vec::new();
        for line in text.lines() {
            if line.len() > MAX_RECOVERY_LINE_BYTES {
                return Err(line_too_long());
            }
            if lines.len() >= MAX_RECOVERY_RECORDS {
                return Err(record_limit());
            }
            lines.push(line);
        }
        ValidatedLedger::parse(&lines)
    }

    /// Validate and append one attempt, returning its attempt number.
    ///
    /// The existing ledger is read first, so the append is accepted only when
    /// the whole resulting series is valid: the attempt bound of three and the
    /// new-evidence rule both refuse before a byte is written.
    ///
    /// # Errors
    ///
    /// Returns every [StageLedger::read] refusal, RECOVERY_ATTEMPT_LIMIT for a
    /// fourth attempt, RECOVERY_NO_NEW_EVIDENCE for an attempt whose evidence
    /// repeats the previous attempt, and every
    /// [siralos_core::recovery::ledger::RecoveryRecord::new] refusal for the
    /// observations.
    pub fn append(
        &self,
        evidence: AttemptEvidence,
        observations: Vec<StepObservation>,
    ) -> Result<u32, RecoveryRefusal> {
        let series = match self.read() {
            Ok(ledger) => ledger.into_series(),
            Err(refusal) if refusal.code() == RefusalCode::LedgerAbsent => {
                siralos_core::recovery::ledger::AttemptSeries::new()
            }
            Err(refusal) => return Err(refusal),
        };
        let mut series = series;
        let attempt = series.record(evidence, observations)?;
        let line = series
            .records()
            .last()
            .expect("the record just accepted is the last record")
            .to_line();
        self.append_line(&line)?;
        Ok(attempt)
    }

    /// Append one step-journal snapshot of an attempt in progress.
    ///
    /// The existing ledger is read and decoded first, so the appended snapshot
    /// is accepted only when the whole resulting series is valid: the first
    /// snapshot opens the next attempt with exactly one observation, each
    /// later snapshot extends the open attempt by exactly one step and repeats
    /// its evidence, and the attempt bound and new-evidence rule are applied
    /// when an attempt opens. A refused snapshot writes no byte.
    ///
    /// # Errors
    ///
    /// Returns every [StageLedger::read] refusal, `RECOVERY_ATTEMPT_LIMIT` for
    /// a fourth attempt, `RECOVERY_NO_NEW_EVIDENCE` for an attempt whose
    /// evidence repeats an earlier attempt, `LEDGER_ATTEMPT_NUMBERING` for an
    /// attempt number that is not the open attempt or the next one,
    /// `LEDGER_ATTEMPT_OUT_OF_ORDER` for an attempt below the open one, and
    /// `LEDGER_DUPLICATE_ATTEMPT` for a snapshot that does not extend the open
    /// attempt.
    pub fn append_step(
        &self,
        attempt: u32,
        evidence: &AttemptEvidence,
        observations: Vec<StepObservation>,
    ) -> Result<(), RecoveryRefusal> {
        let mut series = match self.read() {
            Ok(ledger) => ledger.into_series(),
            Err(refusal) if refusal.code() == RefusalCode::LedgerAbsent => {
                siralos_core::recovery::ledger::AttemptSeries::new()
            }
            Err(refusal) => return Err(refusal),
        };
        series.observe(attempt, evidence.clone(), observations)?;
        let line = series
            .records()
            .last()
            .expect("the snapshot just accepted is the last record")
            .to_line();
        self.append_line(&line)
    }
    /// Append one already-encoded line, refusing a special file or the bound.
    ///
    /// An existing ledger must end with a newline; appending to a file whose
    /// last line is unterminated would fuse two records into one and is
    /// refused instead of repaired.
    fn append_line(&self, line: &str) -> Result<(), RecoveryRefusal> {
        if line.len() > MAX_RECOVERY_LINE_BYTES {
            return Err(line_too_long());
        }
        std::fs::create_dir_all(&self.root).map_err(|_| unreadable())?;
        let path = self.path();
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(unreadable()),
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file() =>
            {
                return Err(not_regular_file());
            }
            Ok(metadata) => {
                let needed = metadata
                    .len()
                    .saturating_add(line.len() as u64)
                    .saturating_add(1);
                if needed > MAX_RECOVERY_LEDGER_BYTES {
                    return Err(too_large());
                }
                if metadata.len() > 0 && !ends_with_newline(&path)? {
                    return Err(refusal(
                        RefusalCode::LedgerLineMalformed,
                        "the recovery ledger does not end with a newline",
                    ));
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
        let mut file = options.open(&path).map_err(|_| unreadable())?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .map_err(|_| unreadable())
    }

    /// Write the Markdown and JSON reports into the stage directory.
    ///
    /// Each file is replaced through the repository's audited atomic writer,
    /// so a link or special file at the target is refused instead of followed.
    /// Both targets are inspected before the first replacement, so an unusable
    /// target is refused with nothing written. The two replacements are still
    /// sequential rather than transactional: a failure after the first
    /// replacement leaves the first report freshly written and the second
    /// stale or absent. The refusal is the authoritative outcome, and a report
    /// file is never a success signal.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_NOT_REGULAR_FILE when the stage is not a directory or a
    /// report target is not a regular file, RECOVERY_OUTPUT_CAP when a report
    /// exceeds its byte bound, and LEDGER_WRITE_FAILED when a report could not
    /// be written.
    pub fn write_reports(
        &self,
        markdown: &str,
        json: &str,
    ) -> Result<(), RecoveryRefusal> {
        let metadata = std::fs::symlink_metadata(&self.root)
            .map_err(|_| report_write_failed())?;
        if !metadata.is_dir() {
            return Err(stage_not_directory());
        }
        for text in [markdown, json] {
            if text.len() > MAX_RECOVERY_REPORT_BYTES {
                return Err(refusal(
                    RefusalCode::OutputCap,
                    "a rendered report exceeds its byte bound",
                ));
            }
        }
        for file in [RECOVERY_REPORT_MARKDOWN_FILE, RECOVERY_REPORT_JSON_FILE]
        {
            match std::fs::symlink_metadata(self.root.join(file)) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || !metadata.is_file() =>
                {
                    return Err(report_not_regular_file());
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err(report_write_failed()),
            }
        }
        write_atomic(
            &self.root,
            RECOVERY_REPORT_MARKDOWN_FILE,
            "report-md",
            markdown.as_bytes(),
        )?;
        write_atomic(
            &self.root,
            RECOVERY_REPORT_JSON_FILE,
            "report-json",
            json.as_bytes(),
        )
    }
}

/// Whether the file ends with the record separator the writer always emits.
fn ends_with_newline(path: &Path) -> Result<bool, RecoveryRefusal> {
    use std::io::{Read as _, Seek as _};
    let mut file = std::fs::File::open(path).map_err(|_| unreadable())?;
    file.seek(std::io::SeekFrom::End(-1)).map_err(|_| unreadable())?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last).map_err(|_| unreadable())?;
    Ok(last[0] == b'\n')
}

fn write_atomic(
    directory: &Path,
    file_name: &str,
    stem: &str,
    bytes: &[u8],
) -> Result<(), RecoveryRefusal> {
    let staged = crate::atomic::stage_atomic(
        directory,
        file_name,
        stem,
        bytes,
        Some(0o600),
    )
    .map_err(|_| report_write_failed())?;
    staged.commit().map_err(|failure| match failure {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile {
            ..
        } => report_not_regular_file(),
        _ => report_write_failed(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_RECOVERY_LEDGER_BYTES, RECOVERY_LEDGER_FILE,
        RECOVERY_REPORT_JSON_FILE, RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
    };
    use siralos_core::recovery::ledger::{
        AttemptEvidence, DeclaredInput, RecoveryRecord, StepObservation,
    };
    use siralos_core::recovery::{
        MAX_RECOVERY_LINE_BYTES, RecoveryCode, RecoveryRefusal, RecoveryStep,
        RefusalCode,
    };
    use std::path::{Path, PathBuf};

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "siralos-recovery-{label}-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch stage");
        path
    }

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn evidence(probe: char) -> AttemptEvidence {
        AttemptEvidence::new(
            &digest('a'),
            vec![
                DeclaredInput::new("src/lib.rs", &digest('b'))
                    .expect("valid input"),
            ],
            "cargo-vendored/1",
            &digest('c'),
            &digest(probe),
        )
        .expect("valid evidence")
    }

    fn observations() -> Vec<StepObservation> {
        vec![
            StepObservation::passed(RecoveryStep::Verify),
            StepObservation::failed(
                RecoveryStep::Build,
                RecoveryCode::BuildExitNonzero,
            ),
        ]
    }

    fn write_lines(stage: &Path, lines: &[String]) {
        let text: String =
            lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(stage.join(RECOVERY_LEDGER_FILE), text)
            .expect("fixture ledger");
    }

    fn code_of<T: std::fmt::Debug>(
        result: Result<T, RecoveryRefusal>,
    ) -> RefusalCode {
        result.expect_err("must be refused").code()
    }

    #[test]
    fn records_append_under_the_stage_directory() {
        let stage = scratch("append");
        let ledger = StageLedger::at(&stage);
        assert_eq!(ledger.path(), stage.join(RECOVERY_LEDGER_FILE));
        assert_eq!(
            ledger.append(evidence('d'), observations()).expect("attempt 1"),
            1
        );
        assert_eq!(
            ledger.append(evidence('e'), observations()).expect("attempt 2"),
            2
        );
        let read = ledger.read().expect("valid ledger");
        assert_eq!(read.attempts(), 2);
        let failure = read.first_failure().expect("a failure");
        assert_eq!(failure.step(), RecoveryStep::Build);
        assert_eq!(failure.code(), RecoveryCode::BuildExitNonzero);
        let text = std::fs::read_to_string(ledger.path()).expect("ledger");
        assert!(text.ends_with('\n'), "the ledger is line terminated");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_fourth_attempt_is_refused_and_no_line_is_written() {
        let stage = scratch("fourth");
        let ledger = StageLedger::at(&stage);
        for probe in ['d', 'e', 'f'] {
            ledger
                .append(evidence(probe), observations())
                .expect("within the bound");
        }
        let before = std::fs::read_to_string(ledger.path()).expect("ledger");
        let refusal =
            ledger.append(evidence('a'), observations()).expect_err("fourth");
        assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_LIMIT");
        let after = std::fs::read_to_string(ledger.path()).expect("ledger");
        assert_eq!(before, after, "a refused attempt writes nothing");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn the_same_evidence_twice_is_refused_and_no_line_is_written() {
        let stage = scratch("evidence");
        let ledger = StageLedger::at(&stage);
        ledger.append(evidence('d'), observations()).expect("attempt 1");
        let before = std::fs::read_to_string(ledger.path()).expect("ledger");
        let refusal = ledger
            .append(evidence('d'), observations())
            .expect_err("same evidence");
        assert_eq!(refusal.code(), RefusalCode::NoNewEvidence);
        assert_eq!(refusal.code_str(), "RECOVERY_NO_NEW_EVIDENCE");
        let after = std::fs::read_to_string(ledger.path()).expect("ledger");
        assert_eq!(before, after);
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_absent_ledger_is_refused() {
        let stage = scratch("absent");
        assert_eq!(
            code_of(StageLedger::at(&stage).read()),
            RefusalCode::LedgerAbsent
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_empty_ledger_is_refused() {
        let stage = scratch("empty");
        std::fs::write(stage.join(RECOVERY_LEDGER_FILE), "").expect("empty");
        assert_eq!(
            code_of(StageLedger::at(&stage).read()),
            RefusalCode::LedgerEmpty
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_line_over_one_kib_is_refused() {
        let stage = scratch("long");
        let line = "x".repeat(MAX_RECOVERY_LINE_BYTES + 1);
        std::fs::write(stage.join(RECOVERY_LEDGER_FILE), format!("{line}\n"))
            .expect("fixture");
        let refusal = StageLedger::at(&stage).read().expect_err("too long");
        assert_eq!(refusal.code(), RefusalCode::LedgerLineTooLong);
        assert_eq!(refusal.code_str(), "LEDGER_LINE_TOO_LONG");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let stage = scratch("unknown");
        let record = RecoveryRecord::new(1, observations(), evidence('d'))
            .expect("valid record")
            .to_line();
        let line =
            format!("{},\"extra\":true}}", record.trim_end_matches('}'));
        write_lines(&stage, &[line]);
        let refusal = StageLedger::at(&stage).read().expect_err("unknown");
        assert_eq!(refusal.code(), RefusalCode::LedgerUnknownField);
        assert_eq!(refusal.code_str(), "LEDGER_UNKNOWN_FIELD");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_special_file_is_refused() {
        let stage = scratch("special");
        std::fs::create_dir_all(
            stage.join(RECOVERY_LEDGER_FILE).join("nested"),
        )
        .expect("fixture directory named like the ledger");
        assert_eq!(
            code_of(StageLedger::at(&stage).read()),
            RefusalCode::LedgerNotRegularFile
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn the_size_bound_is_refused() {
        let stage = scratch("size");
        let path = stage.join(RECOVERY_LEDGER_FILE);
        let file = std::fs::File::create(&path).expect("fixture file");
        file.set_len(MAX_RECOVERY_LEDGER_BYTES + 1).expect("reach the bound");
        assert_eq!(
            code_of(StageLedger::at(&stage).read()),
            RefusalCode::LedgerTooLarge
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn the_record_bound_is_refused() {
        let stage = scratch("records");
        let lines: Vec<String> = (0..65).map(|_| "{}".to_owned()).collect();
        write_lines(&stage, &lines);
        assert_eq!(
            code_of(StageLedger::at(&stage).read()),
            RefusalCode::LedgerRecordLimit
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn reports_are_written_under_the_stage_directory() {
        let stage = scratch("reports");
        let ledger = StageLedger::at(&stage);
        ledger.append(evidence('d'), observations()).expect("attempt");
        ledger.write_reports("# report\n", "{}\n").expect("reports");
        let markdown =
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("markdown report");
        let json =
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_JSON_FILE))
                .expect("json report");
        assert_eq!(markdown, "# report\n");
        assert_eq!(json, "{}\n");
        ledger.write_reports("# report\n", "{}\n").expect("rewrite");
        assert_eq!(
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("markdown report"),
            "# report\n",
            "a rewrite replaces the report deterministically"
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_unterminated_ledger_is_not_appended() {
        let stage = scratch("unterminated");
        let record = RecoveryRecord::new(1, observations(), evidence('d'))
            .expect("valid record")
            .to_line();
        std::fs::write(stage.join(RECOVERY_LEDGER_FILE), record)
            .expect("fixture without a trailing newline");
        let refusal = StageLedger::at(&stage)
            .append(evidence('e'), observations())
            .expect_err("unterminated ledger");
        assert_eq!(refusal.code(), RefusalCode::LedgerLineMalformed);
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_report_target_that_is_not_a_regular_file_is_refused_before_any_write()
    {
        let stage = scratch("report-target");
        let ledger = StageLedger::at(&stage);
        ledger.append(evidence('d'), observations()).expect("attempt");
        std::fs::create_dir_all(
            stage.join(RECOVERY_REPORT_JSON_FILE).join("nested"),
        )
        .expect("fixture directory named like the JSON report");
        let refusal = ledger
            .write_reports("# report\n", "{}\n")
            .expect_err("report target");
        assert_eq!(refusal.code(), RefusalCode::LedgerNotRegularFile);
        assert_eq!(
            refusal.detail(),
            "a recovery report target is not a regular file"
        );
        assert!(
            !stage.join(RECOVERY_REPORT_MARKDOWN_FILE).exists(),
            "no report is replaced before both targets are checked"
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_stage_that_is_not_a_directory_refuses_the_report_write() {
        let root = scratch("stage-file");
        let stage = root.join("stage-is-a-file");
        std::fs::write(&stage, "not a directory").expect("fixture file");
        let refusal = StageLedger::at(&stage)
            .write_reports("# report\n", "{}\n")
            .expect_err("stage is a file");
        assert_eq!(refusal.code(), RefusalCode::LedgerNotRegularFile);
        assert_eq!(refusal.detail(), "the recovery stage is not a directory");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_stage_directory_refuses_the_report_write() {
        let stage = std::env::temp_dir().join(format!(
            "siralos-recovery-missing-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&stage);
        let refusal = StageLedger::at(&stage)
            .write_reports("m", "j")
            .expect_err("missing stage");
        assert_eq!(refusal.code(), RefusalCode::LedgerWriteFailed);
        assert_eq!(refusal.detail(), "a recovery report could not be written");
    }
}
