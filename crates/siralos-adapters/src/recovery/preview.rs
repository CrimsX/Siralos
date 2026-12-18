//! Shared path-free rendering of the read-only recovery preview.
//!
//! The CLI human report and the Windows desktop preview view render the same
//! facts produced by [`preview_keep`](crate::recovery::probe::preview_keep).
//! Their labels and formatting live here together so the two views cannot
//! drift; the desktop view additionally shows the observed presence of the
//! two generated report files. Rendering never reads or writes a report file:
//! the report body always comes from the validated ledger.

use crate::recovery::ledger::{
    RECOVERY_REPORT_JSON_FILE, RECOVERY_REPORT_MARKDOWN_FILE,
};
use crate::recovery::probe::{KeepEligibility, RecoveryPreview};

/// The fixed, path-free note every recovery preview carries.
pub const PREVIEW_NOTE: &str = "note: preview writes nothing, installs nothing, and runs nothing; installing stays `siralos recovery keep`";

fn presence(value: bool) -> &'static str {
    if value { "present" } else { "absent" }
}

fn push_facts(text: &mut String, preview: &RecoveryPreview) {
    match preview.attempts() {
        Some(attempts) => text.push_str(&format!("attempts: {attempts}\n")),
        None => text.push_str("attempts: unavailable\n"),
    }
    match preview.latest_attempt() {
        Some(attempt) => text.push_str(&format!(
            "latest attempt: {} {}\n",
            attempt.attempt(),
            attempt.result()
        )),
        None => text.push_str("latest attempt: absent\n"),
    }
    text.push_str(&format!(
        "candidate-side staged manifest digest: {}\n",
        preview.candidate_manifest_digest().unwrap_or("unavailable")
    ));
    text.push_str(&format!(
        "built artifact digest: {}\n",
        preview.built_artifact_digest().unwrap_or("unavailable")
    ));
    match preview.keep_eligibility() {
        KeepEligibility::Eligible => {
            text.push_str("keep eligibility: eligible\n");
        }
        KeepEligibility::Refused(refusal) => text.push_str(&format!(
            "keep eligibility: refused {} ({})\n",
            refusal.code_str(),
            refusal.detail()
        )),
    }
}

fn push_report_files(text: &mut String, preview: &RecoveryPreview) {
    match preview.report_files() {
        Some(files) => {
            text.push_str(&format!(
                "generated reports: {RECOVERY_REPORT_MARKDOWN_FILE} {}, {RECOVERY_REPORT_JSON_FILE} {}\n",
                presence(files.markdown_present()),
                presence(files.json_present())
            ));
        }
        None => text.push_str("generated reports: unavailable\n"),
    }
}

fn push_report_body(text: &mut String, preview: &RecoveryPreview) {
    match preview.report() {
        Some(report) => {
            text.push_str(&format!(
                "report body (describes attempt {}):\n",
                report.described_attempt()
            ));
            text.push_str(report.markdown());
            if !report.markdown().ends_with('\n') {
                text.push('\n');
            }
        }
        None => text.push_str("report body: absent\n"),
    }
}

/// Render the CLI human preview report.
///
/// Every line is a fixed label, a validated identifier or digest, an attempt
/// number, or the guarded report body; no line carries a filesystem path. The
/// latest attempt is reported separately from the report body, which is
/// labeled with the attempt it describes.
#[must_use]
pub fn render_preview_report(preview: &RecoveryPreview) -> String {
    let mut text = String::new();
    text.push_str(PREVIEW_NOTE);
    text.push('\n');
    push_facts(&mut text, preview);
    push_report_body(&mut text, preview);
    text
}

/// Render the Windows desktop read-only preview view.
///
/// The same path-free facts as the CLI report, plus the observed presence of
/// the two generated report files. The report body is still rendered from the
/// ledger, never read from those files.
#[must_use]
pub fn render_preview_view(preview: &RecoveryPreview) -> String {
    let mut text = String::new();
    text.push_str(PREVIEW_NOTE);
    text.push('\n');
    push_facts(&mut text, preview);
    push_report_files(&mut text, preview);
    push_report_body(&mut text, preview);
    text
}
