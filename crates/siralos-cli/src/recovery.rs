//! The recovery report command (item 5, slice S1).
//!
//! siralos recovery report --stage DIR [--write | --json]
//!
//! The command reads and validates STAGE/recovery-ledger.jsonl, renders the
//! pure report, and then either prints it or writes STAGE/report.md and
//! STAGE/report.json. A ledger refusal and a render refusal are decided before
//! either file is touched, so neither writes anything. The write itself is two
//! sequential replacements, so a failure on the second can leave the first
//! report already replaced; a report left by an earlier run is never deleted.
//! The exit status and the typed refusal code are always the authority, never
//! the presence or the age of a report file.

use std::io::Write;
use std::path::Path;

use siralos_adapters::recovery::ledger::StageLedger;
use siralos_core::recovery::RecoveryRefusal;
use siralos_core::recovery::report::RecoveryReport;

/// The CLI presentation code for an output stream that could not be written.
///
/// This is not a ledger refusal: the ledger validated and the report rendered,
/// and only the destination failed.
pub const REPORT_OUTPUT_FAILED: &str = "REPORT_OUTPUT_FAILED";

/// What one report invocation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportOutcome {
    /// The report was printed to the caller's stream.
    Printed,
    /// Both report files were written under the stage directory.
    Written,
}

/// A refused report invocation: a typed code plus fixed, path-free detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFailure {
    code: &'static str,
    detail: &'static str,
}

impl ReportFailure {
    /// Wrap one typed recovery refusal.
    #[must_use]
    fn refused(refusal: &RecoveryRefusal) -> Self {
        Self { code: refusal.code_str(), detail: refusal.detail() }
    }

    /// The destination stream could not be written.
    #[must_use]
    fn output() -> Self {
        Self {
            code: REPORT_OUTPUT_FAILED,
            detail: "the report could not be written to the output stream",
        }
    }

    /// The typed refusal code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The fixed, path-free detail phrase.
    #[must_use]
    pub fn detail(&self) -> &'static str {
        self.detail
    }
}

impl std::fmt::Display for ReportFailure {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        write!(formatter, "{} ({})", self.code, self.detail)
    }
}

impl std::error::Error for ReportFailure {}

/// Read, validate, and render the report for one stage directory.
///
/// # Errors
///
/// Returns the typed ledger refusal (LEDGER_ABSENT, LEDGER_LINE_TOO_LONG,
/// LEDGER_UNKNOWN_FIELD, RECOVERY_NO_NEW_EVIDENCE, and the rest of the closed
/// vocabulary) when the ledger is absent or malformed, and
/// LEDGER_UNSAFE_REFERENCE when rendered text would carry a path or an
/// environment value.
pub fn render(stage: &Path) -> Result<RecoveryReport, ReportFailure> {
    let ledger = StageLedger::at(stage)
        .read()
        .map_err(|refusal| ReportFailure::refused(&refusal))?;
    RecoveryReport::render(&ledger)
        .map_err(|refusal| ReportFailure::refused(&refusal))
}

/// Run one recovery report invocation.
///
/// With WRITE the two report files are written under the stage directory.
/// A ledger refusal and a render refusal happen before either file is touched;
/// a write refusal can happen after the first replacement. Without WRITE one
/// rendering is written to OUT.
///
/// # Errors
///
/// Returns every [render] refusal, LEDGER_NOT_REGULAR_FILE when the stage or a
/// report target is not the required kind, LEDGER_WRITE_FAILED when a report
/// file cannot be written, and REPORT_OUTPUT_FAILED when the output stream
/// fails.
pub fn run(
    stage: &Path,
    write: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<ReportOutcome, ReportFailure> {
    let report = render(stage)?;
    if write {
        StageLedger::at(stage)
            .write_reports(report.markdown(), report.json())
            .map_err(|refusal| ReportFailure::refused(&refusal))?;
        return Ok(ReportOutcome::Written);
    }
    let text = if json { report.json() } else { report.markdown() };
    out.write_all(text.as_bytes()).map_err(|_| ReportFailure::output())?;
    Ok(ReportOutcome::Printed)
}

#[cfg(test)]
mod tests {
    use super::{
        REPORT_OUTPUT_FAILED, ReportFailure, ReportOutcome, render, run,
    };
    use siralos_adapters::recovery::ledger::{
        RECOVERY_LEDGER_FILE, RECOVERY_REPORT_JSON_FILE,
        RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
    };
    use siralos_core::recovery::ledger::{
        AttemptEvidence, DeclaredInput, RecoveryRecord, StepObservation,
    };
    use siralos_core::recovery::{
        MAX_RECOVERY_LINE_BYTES, RecoveryCode, RecoveryRefusal, RecoveryStep,
        RefusalCode,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MALFORMED_LINE: &str = "{\"attempt\":1}";

    fn scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-cli-recovery-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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

    /// A ledger line written by hand, not by the crate's encoder, so the
    /// command's first acceptance observation does not depend on the encoder
    /// and the parser agreeing.
    fn hand_written_line() -> String {
        let digest = |character: char| character.to_string().repeat(64);
        format!(
            concat!(
                "{{\"attempt\":1,\"evidence\":{{\"inputs\":[{{\"digest\":\"{}\",",
                "\"path\":\"src/lib.rs\"}}],\"known_good_digest\":\"{}\",",
                "\"probe_digest\":\"{}\",\"recipe\":\"cargo-vendored/1\",",
                "\"stage_manifest_digest\":\"{}\"}},\"observations\":[",
                "{{\"status\":\"passed\",\"step\":\"verify\"}},",
                "{{\"code\":\"BUILD_EXIT_NONZERO\",\"status\":\"failed\",",
                "\"step\":\"build\"}}]}}"
            ),
            digest('b'),
            digest('c'),
            digest('d'),
            digest('a'),
        )
    }

    fn seed_build_failure(stage: &std::path::Path) {
        StageLedger::at(stage)
            .append(evidence('d'), observations())
            .expect("seeded attempt");
    }

    fn seed_file(stage: &std::path::Path, text: &str) {
        std::fs::write(stage.join(RECOVERY_LEDGER_FILE), text)
            .expect("fixture ledger");
    }

    #[test]
    fn a_build_failure_is_printed_as_the_first_failed_step() {
        let stage = scratch("print");
        seed_file(&stage, &format!("{}\n", hand_written_line()));
        let mut out = Vec::new();
        assert_eq!(
            run(&stage, false, false, &mut out).expect("printed"),
            ReportOutcome::Printed
        );
        let text = String::from_utf8(out).expect("utf-8");
        assert!(
            text.contains(
                "- First failure: attempt 1, step build, code BUILD_EXIT_NONZERO"
            ),
            "{text}"
        );
        assert!(text.contains("| build | failed | BUILD_EXIT_NONZERO |"));
        assert!(text.contains("| test | unknown | - |"));
        assert!(text.contains("| launch | unknown | - |"));
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn the_json_report_names_the_first_failure() {
        let stage = scratch("json");
        seed_build_failure(&stage);
        let mut out = Vec::new();
        run(&stage, false, true, &mut out).expect("printed");
        let text = String::from_utf8(out).expect("utf-8");
        assert!(text.contains("\"first_failure\""), "{text}");
        assert!(text.contains("\"code\": \"BUILD_EXIT_NONZERO\""), "{text}");
        assert!(text.contains("\"step\": \"build\""), "{text}");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_malformed_ledger_is_refused_with_a_typed_code_and_writes_no_report() {
        let stage = scratch("malformed");
        seed_file(&stage, &format!("{MALFORMED_LINE}\n"));
        let mut out = Vec::new();
        let failure = run(&stage, true, false, &mut out).expect_err("refused");
        assert_eq!(failure.code(), "LEDGER_MISSING_FIELD", "{failure}");
        assert!(
            !stage.join(RECOVERY_REPORT_MARKDOWN_FILE).exists(),
            "a refusal writes no Markdown report"
        );
        assert!(
            !stage.join(RECOVERY_REPORT_JSON_FILE).exists(),
            "a refusal writes no JSON report"
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_unknown_field_is_refused_with_its_code() {
        let stage = scratch("unknown");
        let record = RecoveryRecord::new(1, observations(), evidence('d'))
            .expect("valid record")
            .to_line();
        let line =
            format!("{},\"extra\":true}}", record.trim_end_matches('}'));
        seed_file(&stage, &format!("{line}\n"));
        let failure = render(&stage).expect_err("unknown field");
        assert_eq!(failure.code(), "LEDGER_UNKNOWN_FIELD");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_line_over_one_kib_is_refused_by_the_command() {
        let stage = scratch("long");
        let line = "x".repeat(MAX_RECOVERY_LINE_BYTES + 1);
        seed_file(&stage, &format!("{line}\n"));
        let mut out = Vec::new();
        let failure = run(&stage, true, false, &mut out).expect_err("refused");
        assert_eq!(failure.code(), "LEDGER_LINE_TOO_LONG");
        assert!(!stage.join(RECOVERY_REPORT_MARKDOWN_FILE).exists());
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_out_of_order_attempt_is_refused_with_its_code() {
        let stage = scratch("order");
        let second = RecoveryRecord::new(2, observations(), evidence('d'))
            .expect("valid record")
            .to_line();
        let first = RecoveryRecord::new(1, observations(), evidence('e'))
            .expect("valid record")
            .to_line();
        seed_file(&stage, &format!("{second}\n{first}\n"));
        let failure = render(&stage).expect_err("misnumbered");
        assert_eq!(failure.code(), "LEDGER_ATTEMPT_NUMBERING");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn every_malformed_ledger_is_refused_with_its_code_and_writes_no_report() {
        let record = |attempt: u32, probe: char| {
            RecoveryRecord::new(attempt, observations(), evidence(probe))
                .expect("valid record")
                .to_line()
        };
        let long = "x".repeat(MAX_RECOVERY_LINE_BYTES + 1);
        let unknown = {
            let line = record(1, 'd');
            format!("{},\"extra\":true}}", line.trim_end_matches('}'))
        };
        let out_of_order = format!(
            "{}\n{}\n{}\n{}\n",
            record(1, 'd'),
            record(2, 'e'),
            record(3, 'f'),
            record(2, 'a')
        );
        let cases = [
            ("not json\n".to_owned(), "LEDGER_LINE_MALFORMED"),
            (format!("{unknown}\n"), "LEDGER_UNKNOWN_FIELD"),
            (out_of_order, "LEDGER_ATTEMPT_OUT_OF_ORDER"),
            (format!("{long}\n"), "LEDGER_LINE_TOO_LONG"),
        ];
        for (text, expected) in cases {
            let stage = scratch("malformed-cases");
            seed_file(&stage, &text);
            let mut out = Vec::new();
            let failure =
                run(&stage, true, false, &mut out).expect_err("refused");
            assert_eq!(failure.code(), expected, "{expected}");
            assert!(
                !stage.join(RECOVERY_REPORT_MARKDOWN_FILE).exists(),
                "{expected} wrote a Markdown report"
            );
            assert!(
                !stage.join(RECOVERY_REPORT_JSON_FILE).exists(),
                "{expected} wrote a JSON report"
            );
            assert!(out.is_empty(), "a refusal prints nothing");
            let _ = std::fs::remove_dir_all(&stage);
        }
    }

    #[test]
    fn an_absent_ledger_is_refused_with_its_code() {
        let stage = scratch("absent");
        let failure = render(&stage).expect_err("absent");
        assert_eq!(failure.code(), "LEDGER_ABSENT");
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn writing_places_both_reports_under_the_stage_directory() {
        let stage = scratch("write");
        seed_build_failure(&stage);
        let mut out = Vec::new();
        assert_eq!(
            run(&stage, true, false, &mut out).expect("written"),
            ReportOutcome::Written
        );
        assert!(out.is_empty(), "a write prints nothing");
        let markdown =
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("markdown report");
        let json =
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_JSON_FILE))
                .expect("json report");
        assert!(markdown.contains("BUILD_EXIT_NONZERO"), "{markdown}");
        assert!(json.contains("\"BUILD_EXIT_NONZERO\""), "{json}");
        run(&stage, true, false, &mut out).expect("rewritten");
        assert_eq!(
            std::fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("markdown report"),
            markdown,
            "the written report is byte-identical on a rerun"
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_refused_report_target_names_the_report_not_the_ledger() {
        let stage = scratch("report-target");
        seed_build_failure(&stage);
        std::fs::create_dir_all(
            stage.join(RECOVERY_REPORT_JSON_FILE).join("nested"),
        )
        .expect("fixture directory named like the JSON report");
        let failure = run(&stage, true, false, &mut Vec::new())
            .expect_err("report target");
        assert_eq!(failure.code(), "LEDGER_NOT_REGULAR_FILE");
        assert_eq!(
            failure.detail(),
            "a recovery report target is not a regular file"
        );
        assert!(!stage.join(RECOVERY_REPORT_MARKDOWN_FILE).exists());
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn the_printed_reports_carry_no_forbidden_reference() {
        let stage = scratch("safe");
        seed_build_failure(&stage);
        let report = render(&stage).expect("rendered");
        for text in [report.markdown(), report.json()] {
            assert!(
                siralos_core::recovery::report::scan_unsafe_reference(text)
                    .is_none(),
                "{text}"
            );
            assert!(!text.contains('\\'), "{text}");
            assert!(!text.contains('$'), "{text}");
            assert!(!text.contains('%'), "{text}");
            assert!(
                !text.contains(&stage.display().to_string()),
                "the stage path never reaches the report"
            );
        }
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn an_output_failure_is_not_a_ledger_refusal() {
        struct Failing;
        impl std::io::Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("closed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let stage = scratch("output");
        seed_build_failure(&stage);
        let failure =
            run(&stage, false, false, &mut Failing).expect_err("closed");
        assert_eq!(failure.code(), REPORT_OUTPUT_FAILED);
        assert_eq!(
            failure.detail(),
            "the report could not be written to the output stream"
        );
        assert_eq!(
            failure.to_string(),
            "REPORT_OUTPUT_FAILED (the report could not be written to the output stream)"
        );
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_write_refusal_keeps_its_typed_code() {
        for (code, token) in [
            (RefusalCode::LedgerWriteFailed, "LEDGER_WRITE_FAILED"),
            (RefusalCode::LedgerNotRegularFile, "LEDGER_NOT_REGULAR_FILE"),
        ] {
            let failure = ReportFailure::refused(&RecoveryRefusal::new(
                code,
                "fixed detail",
            ));
            assert_eq!(failure.code(), token);
            assert_eq!(failure.detail(), "fixed detail");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_read_only_report_target_refuses_the_write_with_its_code() {
        // This helper is Windows-only test cleanup: the read-only attribute,
        // not a Unix mode, is what the test set and must clear again. The
        // lint it would trip guards Unix callers, so it is narrowed to this
        // one function rather than dropping the end-to-end case.
        #[allow(clippy::permissions_set_readonly_false)]
        fn clear_read_only(path: &std::path::Path) {
            if let Ok(metadata) = std::fs::metadata(path) {
                let mut permissions = metadata.permissions();
                permissions.set_readonly(false);
                let _ = std::fs::set_permissions(path, permissions);
            }
        }

        let stage = scratch("read-only");
        seed_build_failure(&stage);
        run(&stage, true, false, &mut Vec::new()).expect("first write");
        let json = stage.join(RECOVERY_REPORT_JSON_FILE);
        let mut permissions =
            std::fs::metadata(&json).expect("report metadata").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&json, permissions)
            .expect("read-only report");
        let failure = run(&stage, true, false, &mut Vec::new())
            .expect_err("read-only target");
        assert_eq!(failure.code(), "LEDGER_WRITE_FAILED", "{failure}");
        clear_read_only(&json);
        let _ = std::fs::remove_dir_all(&stage);
    }

    #[test]
    fn a_refusal_is_displayable_without_a_path() {
        let failure = ReportFailure {
            code: "LEDGER_EMPTY",
            detail: "the recovery ledger holds no records",
        };
        assert_eq!(
            failure.to_string(),
            "LEDGER_EMPTY (the recovery ledger holds no records)"
        );
    }
}
