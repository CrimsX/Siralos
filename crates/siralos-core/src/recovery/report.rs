//! The pure recovery report: Markdown and JSON from a validated ledger.
//!
//! The renderer is pure: it takes a [ValidatedLedger] and returns bytes. It
//! never reads the filesystem, spawns, or consults a clock, so rendering the
//! same ledger twice is byte-identical.
//!
//! Every claim in the report is backed by a record. The step table describes
//! one attempt (the first-failure attempt, or the last attempt when nothing
//! failed); a step that attempt never observed renders as unknown rather than
//! passed, and a step after the first failure is therefore unknown by
//! construction.
//!
//! Rendered text is scanned before it is returned. A report that would carry
//! an absolute path, a drive letter, a UNC prefix, a backslash, or an
//! environment reference is refused instead of printed, so the stage path and
//! every environment value stay out of report-safe output.

use serde_json::{Map, Value};

use super::ledger::{RecoveryRecord, ValidatedLedger};
use super::{RecoveryCode, RecoveryRefusal, RecoveryStep, RefusalCode};

/// Maximum bytes of one rendered report.
///
/// A validated ledger is already bounded by the record, line, and input
/// bounds; this is the last gate before presentation and it refuses with
/// RECOVERY_OUTPUT_CAP rather than emitting an unbounded document.
pub const MAX_RECOVERY_REPORT_BYTES: usize = 64 * 1024;

/// What the report says about one step of the described attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepView {
    /// The attempt recorded the step and it passed.
    Passed,
    /// The attempt recorded the step and it failed with this code.
    Failed(RecoveryCode),
    /// The attempt recorded no observation for the step.
    Unknown,
}

impl StepView {
    /// The stable token written to the report.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed(_) => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// The failure code of a failed step.
    #[must_use]
    pub fn code(self) -> Option<RecoveryCode> {
        match self {
            Self::Failed(code) => Some(code),
            Self::Passed | Self::Unknown => None,
        }
    }
}

/// A forbidden reference found in rendered text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeReference {
    /// Text where a path separator begins an absolute path.
    AbsolutePath,
    /// A drive-letter prefix.
    DriveLetter,
    /// A backslash, which in report text can only mean a UNC prefix or a
    /// Windows-separated absolute path.
    UncPrefix,
    /// An environment reference.
    EnvironmentValue,
}

impl UnsafeReference {
    /// The stable token of this refusal reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AbsolutePath => "absolute-path",
            Self::DriveLetter => "drive-letter",
            Self::UncPrefix => "unc-prefix",
            Self::EnvironmentValue => "environment-value",
        }
    }
}

/// Scan rendered text for a reference that must never reach a report.
///
/// The scan is deliberately conservative: it refuses a backslash anywhere,
/// a dollar sign anywhere, a percent sign anywhere, a drive-letter prefix
/// followed by a separator, and a forward slash that starts a token. A valid
/// report never contains any of them.
#[must_use]
pub fn scan_unsafe_reference(text: &str) -> Option<UnsafeReference> {
    if text.contains('\\') {
        return Some(UnsafeReference::UncPrefix);
    }
    if text.contains('$') || text.contains('%') {
        return Some(UnsafeReference::EnvironmentValue);
    }
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b':' && index > 0 {
            let previous = bytes[index - 1];
            let next = bytes.get(index + 1).copied();
            if previous.is_ascii_alphabetic()
                && matches!(next, Some(b'/') | Some(b'\\'))
            {
                return Some(UnsafeReference::DriveLetter);
            }
        }
    }
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'/' {
            continue;
        }
        // A token-start slash: start of text, whitespace, or an opening
        // quote, parenthesis, or table delimiter. A relative path never has
        // one, because its separators follow a path character.
        let starts_token = index == 0
            || matches!(
                bytes[index - 1],
                b' ' | b'\t'
                    | b'\n'
                    | b'"'
                    | b'\''
                    | b'('
                    | b'['
                    | b'|'
                    | b'='
                    | b','
                    | b';'
            );
        if starts_token {
            return Some(UnsafeReference::AbsolutePath);
        }
    }
    None
}

/// The rendered recovery report: Markdown and JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    markdown: String,
    json: String,
}

impl RecoveryReport {
    /// Render the report for one validated ledger.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_UNSAFE_REFERENCE if the rendered text would carry a
    /// path or an environment reference, and RECOVERY_OUTPUT_CAP if either
    /// rendering exceeds [MAX_RECOVERY_REPORT_BYTES].
    pub fn render(ledger: &ValidatedLedger) -> Result<Self, RecoveryRefusal> {
        let attempt = ledger.report_attempt();
        let views = step_views(attempt);
        let markdown = markdown(ledger, attempt, &views);
        let json = json(ledger, attempt, &views);
        guard_rendered(&markdown)?;
        guard_rendered(&json)?;
        Ok(Self { markdown, json })
    }

    /// The Markdown rendering, ending with one newline.
    #[must_use]
    pub fn markdown(&self) -> &str {
        &self.markdown
    }

    /// The pretty-printed JSON rendering, ending with one newline.
    #[must_use]
    pub fn json(&self) -> &str {
        &self.json
    }
}

/// Refuse rendered text that must never be presented.
///
/// The validated ledger already guarantees that no rendered token can carry a
/// path or an environment value, so this guard is defense in depth: it is the
/// last statement before bytes leave the renderer, and a future field that
/// starts rendering free text cannot bypass it. It is exercised directly by
/// the module tests so the refusal arms are observed rather than assumed.
fn guard_rendered(text: &str) -> Result<(), RecoveryRefusal> {
    if scan_unsafe_reference(text).is_some() {
        return Err(RecoveryRefusal::new(
            RefusalCode::LedgerUnsafeReference,
            "the rendered report would carry a path or an environment value",
        ));
    }
    if text.len() > MAX_RECOVERY_REPORT_BYTES {
        return Err(RecoveryRefusal::new(
            RefusalCode::OutputCap,
            "the rendered report exceeds its byte bound",
        ));
    }
    Ok(())
}

/// The closed view of every step for the described attempt.
fn step_views(record: &RecoveryRecord) -> [StepView; 4] {
    let mut views = [StepView::Unknown; RecoveryStep::ALL.len()];
    for observation in record.observations() {
        let Some(index) = RecoveryStep::ALL
            .iter()
            .position(|step| *step == observation.step())
        else {
            continue;
        };
        views[index] = match observation.code() {
            Some(code) => StepView::Failed(code),
            None => StepView::Passed,
        };
    }
    views
}

fn attempt_result(record: &RecoveryRecord) -> &'static str {
    if record.failure().is_some() {
        "failed"
    } else if record.is_complete_pass() {
        "passed"
    } else {
        "incomplete"
    }
}

fn markdown(
    ledger: &ValidatedLedger,
    attempt: &RecoveryRecord,
    views: &[StepView; 4],
) -> String {
    let mut out = String::new();
    out.push_str("# Recovery report\n\n");
    out.push_str(&format!("- Attempts: {}\n", ledger.attempts()));
    match ledger.first_failure() {
        Some(failure) => out.push_str(&format!(
            "- First failure: attempt {}, step {}, code {}\n",
            failure.attempt(),
            failure.step().as_str(),
            failure.code().as_str()
        )),
        None => out.push_str("- First failure: none\n"),
    }
    out.push_str(&format!(
        "\n## Steps (attempt {})\n\n| Step | Status | Code |\n| --- | --- | --- |\n",
        attempt.attempt()
    ));
    for (index, step) in RecoveryStep::ALL.iter().enumerate() {
        let view = views[index];
        let code = view.code().map_or("-", RecoveryCode::as_str);
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            step.as_str(),
            view.as_str(),
            code
        ));
    }
    let evidence = attempt.evidence();
    out.push_str(&format!(
        "\n## Evidence (attempt {})\n\n- Stage manifest digest: {}\n- Known-good artifact digest: {}\n- Probe digest: {}\n- Recipe: {}\n- Declared inputs: {}\n\n| Path | Digest |\n| --- | --- |\n",
        attempt.attempt(),
        evidence.stage_manifest_digest(),
        evidence.known_good_digest(),
        evidence.probe_digest(),
        evidence.recipe(),
        evidence.inputs().len()
    ));
    for input in evidence.inputs() {
        out.push_str(&format!("| {} | {} |\n", input.path(), input.digest()));
    }
    out.push_str("\n## Attempts\n\n| Attempt | Result | First failure |\n| --- | --- | --- |\n");
    for record in ledger.records() {
        let failure = record.failure().map_or_else(
            || "-".to_owned(),
            |(step, code)| format!("{} {}", step.as_str(), code.as_str()),
        );
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            record.attempt(),
            attempt_result(record),
            failure
        ));
    }
    out
}

fn json(
    ledger: &ValidatedLedger,
    attempt: &RecoveryRecord,
    views: &[StepView; 4],
) -> String {
    let attempts: Vec<Value> = ledger
        .records()
        .iter()
        .map(|record| {
            let failure =
                record.failure().map_or(Value::Null, |(step, code)| {
                    Value::Object(Map::from_iter([
                        ("code".to_owned(), Value::from(code.as_str())),
                        ("step".to_owned(), Value::from(step.as_str())),
                    ]))
                });
            Value::Object(Map::from_iter([
                ("attempt".to_owned(), Value::from(record.attempt())),
                ("result".to_owned(), Value::from(attempt_result(record))),
                ("failure".to_owned(), failure),
            ]))
        })
        .collect();
    let first_failure =
        ledger.first_failure().map_or(Value::Null, |failure| {
            Value::Object(Map::from_iter([
                ("attempt".to_owned(), Value::from(failure.attempt())),
                ("code".to_owned(), Value::from(failure.code().as_str())),
                ("step".to_owned(), Value::from(failure.step().as_str())),
            ]))
        });
    let evidence = attempt.evidence();
    let inputs: Vec<Value> = evidence
        .inputs()
        .iter()
        .map(|input| {
            Value::Object(Map::from_iter([
                ("digest".to_owned(), Value::from(input.digest())),
                ("path".to_owned(), Value::from(input.path())),
            ]))
        })
        .collect();
    let steps: Vec<Value> = RecoveryStep::ALL
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let view = views[index];
            let code = view
                .code()
                .map_or(Value::Null, |code| Value::from(code.as_str()));
            Value::Object(Map::from_iter([
                ("code".to_owned(), code),
                ("status".to_owned(), Value::from(view.as_str())),
                ("step".to_owned(), Value::from(step.as_str())),
            ]))
        })
        .collect();
    let value = Value::Object(Map::from_iter([
        ("attempts".to_owned(), Value::Array(attempts)),
        (
            "evidence".to_owned(),
            Value::Object(Map::from_iter([
                ("inputs".to_owned(), Value::Array(inputs)),
                (
                    "known_good_digest".to_owned(),
                    Value::from(evidence.known_good_digest()),
                ),
                (
                    "probe_digest".to_owned(),
                    Value::from(evidence.probe_digest()),
                ),
                ("recipe".to_owned(), Value::from(evidence.recipe())),
                (
                    "stage_manifest_digest".to_owned(),
                    Value::from(evidence.stage_manifest_digest()),
                ),
            ])),
        ),
        ("first_failure".to_owned(), first_failure),
        ("schema".to_owned(), Value::from(1)),
        ("step_attempt".to_owned(), Value::from(attempt.attempt())),
        ("steps".to_owned(), Value::Array(steps)),
    ]));
    // Serializing a value built from strings and integers cannot fail, so a
    // failure here would be a defect rather than an expected path.
    let mut out = serde_json::to_string_pretty(&value).expect(
        "a JSON value built from strings and integers always serializes",
    );
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::UnsafeReference;
    use super::{
        MAX_RECOVERY_REPORT_BYTES, RecoveryReport, StepView, guard_rendered,
        scan_unsafe_reference,
    };
    use crate::recovery::ledger::{
        AttemptEvidence, DeclaredInput, RecoveryRecord, StepObservation,
        ValidatedLedger,
    };
    use crate::recovery::{RecoveryCode, RecoveryStep, RefusalCode};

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

    fn build_failure_ledger() -> ValidatedLedger {
        let record = RecoveryRecord::new(
            1,
            vec![
                StepObservation::passed(RecoveryStep::Verify),
                StepObservation::failed(
                    RecoveryStep::Build,
                    RecoveryCode::BuildExitNonzero,
                ),
            ],
            evidence('d'),
        )
        .expect("valid record");
        ValidatedLedger::parse(&[record.to_line().as_str()])
            .expect("valid ledger")
    }

    /// One ledger line written by hand, not by the crate's encoder.
    ///
    /// The acceptance workflow's first step must not depend on the encoder
    /// agreeing with the parser, so the fixture text is authored literally:
    /// only the repeated digest characters are substituted.
    fn hand_written_ledger_line() -> String {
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

    #[test]
    fn a_hand_written_ledger_line_reports_build_as_the_first_failure() {
        let line = hand_written_ledger_line();
        let ledger =
            ValidatedLedger::parse(&[line.as_str()]).expect("valid ledger");
        let report = RecoveryReport::render(&ledger).expect("rendered");
        assert!(
            report.markdown().contains(
                "- First failure: attempt 1, step build, code BUILD_EXIT_NONZERO"
            ),
            "{}",
            report.markdown()
        );
        assert!(
            report
                .markdown()
                .contains("| build | failed | BUILD_EXIT_NONZERO |")
        );
        assert!(report.markdown().contains("| test | unknown | - |"));
        assert!(report.markdown().contains("| launch | unknown | - |"));
        assert_eq!(
            line,
            RecoveryRecord::from_line(&line).expect("parsed").to_line(),
            "the hand-written line is the canonical encoding"
        );
    }

    #[test]
    fn the_render_guard_refuses_unsafe_and_oversize_text() {
        for text in [
            "C:/stages/x",
            "/etc/passwd",
            "\\\\server\\share",
            "$HOME",
            "%TEMP%",
        ] {
            let refusal = guard_rendered(text).expect_err("unsafe text");
            assert_eq!(
                refusal.code(),
                RefusalCode::LedgerUnsafeReference,
                "{text:?}"
            );
        }
        let oversize = "a".repeat(MAX_RECOVERY_REPORT_BYTES + 1);
        let refusal = guard_rendered(&oversize).expect_err("oversize");
        assert_eq!(refusal.code(), RefusalCode::OutputCap);
        assert_eq!(refusal.code_str(), "RECOVERY_OUTPUT_CAP");
        assert!(guard_rendered("# Recovery report\n").is_ok());
    }

    #[test]
    fn a_build_failure_names_the_step_and_code_and_later_steps_are_unknown() {
        let report =
            RecoveryReport::render(&build_failure_ledger()).expect("rendered");
        let markdown = report.markdown();
        assert!(
            markdown.contains("- First failure: attempt 1, step build, code BUILD_EXIT_NONZERO"),
            "{markdown}"
        );
        assert!(markdown.contains("| verify | passed | - |"), "{markdown}");
        assert!(
            markdown.contains("| build | failed | BUILD_EXIT_NONZERO |"),
            "{markdown}"
        );
        assert!(markdown.contains("| test | unknown | - |"), "{markdown}");
        assert!(markdown.contains("| launch | unknown | - |"), "{markdown}");
        assert!(
            report.json().contains(r#""step": "build""#),
            "{}",
            report.json()
        );
        assert!(
            report.json().contains(r#""status": "unknown""#),
            "{}",
            report.json()
        );
    }

    #[test]
    fn rendering_the_same_ledger_twice_is_byte_identical() {
        let ledger = build_failure_ledger();
        let first = RecoveryReport::render(&ledger).expect("first");
        let second = RecoveryReport::render(&ledger).expect("second");
        assert_eq!(first.markdown(), second.markdown());
        assert_eq!(first.json(), second.json());
        // And a freshly parsed copy of the same bytes renders the same bytes.
        let lines: Vec<String> =
            ledger.records().iter().map(RecoveryRecord::to_line).collect();
        let borrows: Vec<&str> = lines.iter().map(String::as_str).collect();
        let reparsed = ValidatedLedger::parse(&borrows).expect("valid");
        let third = RecoveryReport::render(&reparsed).expect("third");
        assert_eq!(first.markdown(), third.markdown());
        assert_eq!(first.json(), third.json());
    }

    #[test]
    fn the_report_and_json_carry_no_forbidden_reference() {
        let report =
            RecoveryReport::render(&build_failure_ledger()).expect("rendered");
        for text in [report.markdown(), report.json()] {
            assert_eq!(scan_unsafe_reference(text), None, "{text}");
            assert!(!text.contains('\\'), "{text}");
            assert!(!text.contains('$'), "{text}");
            assert!(!text.contains('%'), "{text}");
            // Every slash is a separator inside a rendered token, never the
            // start of a path.
            for (index, _) in text.match_indices('/') {
                let previous = text.as_bytes()[index - 1];
                assert!(
                    previous.is_ascii_alphanumeric() || previous == b'-',
                    "a slash starts a token in {text}"
                );
            }
        }
        assert!(
            report.markdown().contains("src/lib.rs"),
            "the declared input path is rendered: {}",
            report.markdown()
        );
    }

    #[test]
    fn the_scan_refuses_each_forbidden_form() {
        for (text, expected) in [
            ("C:/stages/x", UnsafeReference::DriveLetter),
            ("/etc/passwd", UnsafeReference::AbsolutePath),
            ("see /opt", UnsafeReference::AbsolutePath),
            ("\\\\server\\share", UnsafeReference::UncPrefix),
            ("$HOME", UnsafeReference::EnvironmentValue),
            ("%TEMP%", UnsafeReference::EnvironmentValue),
        ] {
            assert_eq!(
                scan_unsafe_reference(text),
                Some(expected),
                "{text:?}"
            );
        }
        for text in [
            "cargo-vendored/1",
            "src/lib.rs",
            "| verify | passed | - |",
            "- First failure: none",
            "a//b",
        ] {
            assert_eq!(scan_unsafe_reference(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_step_without_a_record_is_unknown() {
        let record = RecoveryRecord::new(
            1,
            vec![StepObservation::passed(RecoveryStep::Verify)],
            evidence('d'),
        )
        .expect("valid record");
        let ledger = ValidatedLedger::parse(&[record.to_line().as_str()])
            .expect("valid ledger");
        let report = RecoveryReport::render(&ledger).expect("rendered");
        let markdown = report.markdown();
        assert!(markdown.contains("| verify | passed | - |"), "{markdown}");
        for step in ["build", "test", "launch"] {
            assert!(
                markdown.contains(&format!("| {step} | unknown | - |")),
                "{step}: {markdown}"
            );
        }
        assert!(markdown.contains("- First failure: none"), "{markdown}");
        assert!(
            markdown.contains("| 1 | incomplete | - |"),
            "an incomplete attempt is not a pass: {markdown}"
        );
    }

    #[test]
    fn a_complete_pass_reports_every_step_passed() {
        let record = RecoveryRecord::new(
            1,
            RecoveryStep::ALL
                .iter()
                .copied()
                .map(StepObservation::passed)
                .collect(),
            evidence('d'),
        )
        .expect("valid record");
        let ledger = ValidatedLedger::parse(&[record.to_line().as_str()])
            .expect("valid ledger");
        let report = RecoveryReport::render(&ledger).expect("rendered");
        assert!(
            report.markdown().contains("| launch | passed | - |"),
            "{}",
            report.markdown()
        );
        assert!(
            report.markdown().contains("| 1 | passed | - |"),
            "{}",
            report.markdown()
        );
    }

    #[test]
    fn a_later_attempt_is_reported_in_the_attempts_table() {
        let first = RecoveryRecord::new(
            1,
            vec![StepObservation::failed(
                RecoveryStep::Verify,
                RecoveryCode::KnownGoodRestoreFailed,
            )],
            evidence('d'),
        )
        .expect("valid record");
        let second = RecoveryRecord::new(
            2,
            RecoveryStep::ALL
                .iter()
                .copied()
                .map(StepObservation::passed)
                .collect(),
            evidence('e'),
        )
        .expect("valid record");
        let lines = [first.to_line(), second.to_line()];
        let borrows: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ValidatedLedger::parse(&borrows).expect("valid ledger");
        let report = RecoveryReport::render(&ledger).expect("rendered");
        let markdown = report.markdown();
        assert!(
            markdown
                .contains("| 1 | failed | verify KNOWN_GOOD_RESTORE_FAILED |"),
            "{markdown}"
        );
        assert!(markdown.contains("| 2 | passed | - |"), "{markdown}");
        assert!(
            markdown.contains("## Steps (attempt 1)"),
            "the first-failure attempt is described: {markdown}"
        );
    }

    #[test]
    fn step_views_are_the_closed_three_way_view() {
        assert_eq!(StepView::Passed.as_str(), "passed");
        assert_eq!(StepView::Unknown.as_str(), "unknown");
        let failed = StepView::Failed(RecoveryCode::BuildExitNonzero);
        assert_eq!(failed.as_str(), "failed");
        assert_eq!(failed.code(), Some(RecoveryCode::BuildExitNonzero));
        assert_eq!(StepView::Passed.code(), None);
    }

    #[test]
    fn an_empty_ledger_cannot_be_rendered() {
        let refusal = ValidatedLedger::parse(&[]).expect_err("empty");
        assert_eq!(refusal.code(), RefusalCode::LedgerEmpty);
    }
}
