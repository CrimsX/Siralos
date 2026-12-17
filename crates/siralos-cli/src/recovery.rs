//! The recovery commands under one stage directory (item 5, slices S1-S4).
//!
//! siralos recovery report --stage DIR [--write | --json]
//! siralos recovery stage --stage DIR --module ID [--source DIR] [--repository DIR]
//! siralos recovery verify --stage DIR [--fixture PATH]
//! siralos recovery build --stage DIR
//! siralos recovery keep --stage DIR
//! siralos recovery preview --stage DIR [--json]
//!
//! The report command reads and validates STAGE/recovery-ledger.jsonl, renders
//! the pure report, and then either prints it or writes STAGE/report.md and
//! STAGE/report.json. A ledger refusal and a render refusal are decided before
//! either file is touched, so neither writes anything. The write itself is two
//! sequential replacements, so a failure on the second can leave the first
//! report already replaced; a report left by an earlier run is never deleted.
//! The exit status and the typed refusal code are always the authority, never
//! the presence or the age of a report file.
//!
//! The stage command publishes the installed module folder, the crate source
//! tree the declared build inputs are relative to (when the module declares a
//! build), and a known-good restore. The verify command loads that restore,
//! stores the fixture input under the stage, and runs the known-good artifact
//! once; it writes no ledger, builds nothing, and starts no child process.
//! Every printed recovery summary is
//! path-free: a refusal prints only its typed code and fixed detail, and a
//! verify summary carries the module identity plus the fixture and result
//! digests and no path at all. The build command stages nothing itself: it
//! reads the published stage, runs the declared cargo-vendored/1 recipe, and
//! prints the recipe, toolchain, declared-input digest, output path, and
//! observed output digest. A refusal prints its typed code and nothing else.
//! The preview command reads the same published stage and workspace through
//! the shared read-only Keep probe and prints the attempt count, the latest
//! attempt result, the generated report body labeled with the attempt it
//! describes, both labeled digests, and Keep eligibility; it writes nothing,
//! installs nothing, and runs nothing, and every printed line is path-free.

use std::io::Write;
use std::path::{Path, PathBuf};

use siralos_adapters::recovery::keep::{KeptArtifact, keep};
use siralos_adapters::recovery::ledger::StageLedger;
use siralos_adapters::recovery::probe::{
    KeepEligibility, RecoveryPreview, preview_keep,
};
use siralos_adapters::recovery::recipe::{BuiltRecipe, build_staged};
use siralos_adapters::recovery::stage::{StageRequest, StagedRecovery, stage};
use siralos_adapters::recovery::verify::{
    VerifiedKnownGood, VerifyRequest, verify,
};
use siralos_core::recovery::RecoveryRefusal;
use siralos_core::recovery::RefusalCode;
use siralos_core::recovery::report::RecoveryReport;

use crate::evaluation::{json_optional_string, json_string};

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

/// Find the nearest ancestor that holds a `.git` entry.
///
/// The repository root is only a containment guard input: the stage command
/// refuses to write anywhere under it. A workspace outside any repository has
/// no repository guard.
#[must_use]
pub fn find_repository_root(workspace: &Path) -> Option<PathBuf> {
    workspace
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Resolve a `--stage` argument against one workspace and normalize it
/// lexically.
///
/// An absolute path is normalized; a relative path is resolved against the
/// workspace root. The result is still subject to every stage guard, so a
/// resolved path inside the workspace is refused exactly like an absolute
/// one.
#[must_use]
pub fn resolve_stage_argument(workspace: &Path, stage: &Path) -> PathBuf {
    let base = if stage.is_absolute() {
        stage.to_path_buf()
    } else {
        workspace.join(stage)
    };
    let mut resolved = PathBuf::new();
    for component in base.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Run one `recovery stage` invocation and print its path-free report.
///
/// The crate source root is required exactly when the declared module carries
/// a build block; the staging boundary refuses the mismatch in either
/// direction. The stage is published before the report is written. If the
/// output stream then fails, the complete stage remains and the command returns
/// `RECOVERY_STAGE_IO`; a retry is refused as a collision rather than
/// reporting a partial stage. A staging refusal prints nothing.
///
/// # Errors
///
/// Returns the typed staging refusal unchanged, and
/// `RECOVERY_STAGE_IO` when the report cannot be written to the output
/// stream.
pub fn run_stage(
    workspace: &Path,
    repository: Option<&Path>,
    module_id: &str,
    stage_root: &Path,
    source: Option<&Path>,
    out: &mut dyn Write,
) -> Result<StagedRecovery, RecoveryRefusal> {
    let request =
        StageRequest::new(workspace, repository, module_id, stage_root);
    let request = match source {
        Some(source) => request.with_source(source),
        None => request,
    };
    let outcome = stage(&request)?;
    let report = render_stage_report(&outcome);
    out.write_all(report.as_bytes()).map_err(|_| {
        RecoveryRefusal::new(
            RefusalCode::StageIo,
            "the stage report could not be written to the output stream",
        )
    })?;
    Ok(outcome)
}

/// Render one dropped declaration identifier for the report.
///
/// A declaration key is user-authored text, not a validated identifier: it
/// can carry a path-looking string, a newline, or an escape. Only a bounded
/// ASCII label is printed verbatim; anything else becomes a fixed token, so
/// a report line cannot be forged and cannot echo arbitrary stored text.
fn safe_label(value: &str) -> &str {
    let safe = !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
        });
    if safe { value } else { "<unprintable>" }
}

fn dropped_labels(labels: &[String]) -> String {
    labels.iter().map(|label| safe_label(label)).collect::<Vec<_>>().join(", ")
}

/// Render the stage report: each staged side's manifest digest, the
/// declared-input digest, the re-derived known-good digests, and the
/// historical bytes as provenance.
///
/// Digests are hexadecimal and the provenance notes are fixed text. Dropped
/// declaration identifiers are user-authored text and pass through
/// [`safe_label`], so a report line can never carry a path, a control
/// character, or a forged line.
#[must_use]
pub fn render_stage_report(outcome: &StagedRecovery) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "candidate manifest digest: {}\n",
        outcome.candidate().manifest_digest()
    ));
    if let Some(source) = outcome.source() {
        text.push_str(&format!(
            "source manifest digest: {}\n",
            source.manifest_digest()
        ));
    }
    text.push_str(&format!(
        "known-good manifest digest: {}\n",
        outcome.known_good().manifest_digest()
    ));
    text.push_str(&format!(
        "declared-input digest: {}\n",
        outcome.declared_inputs_digest()
    ));
    text.push_str(&format!(
        "known-good component digest: {}\n",
        outcome.component_digest()
    ));
    text.push_str(&format!(
        "known-good module-manifest digest: {}\n",
        outcome.module_manifest_digest()
    ));
    text.push_str(&format!(
        "known-good declaration digest: {}\n",
        outcome.declaration_digest()
    ));
    text.push_str(&format!(
        "known-good lock digest: {}\n",
        outcome.lock_digest()
    ));
    let declaration_note = if outcome.historical_declaration_digest()
        == outcome.declaration_digest()
    {
        "unchanged; the stored declaration is already in the current schema"
    } else {
        "superseded by the current workspace schema"
    };
    text.push_str(&format!(
        "provenance: historical declaration digest {} ({declaration_note})\n",
        outcome.historical_declaration_digest()
    ));
    let lock_note =
        if outcome.historical_lock_digest() == outcome.lock_digest() {
            "unchanged; the stored lock is already schema version 4"
        } else {
            "superseded by lock schema version 4"
        };
    text.push_str(&format!(
        "provenance: historical lock digest {} ({lock_note})\n",
        outcome.historical_lock_digest()
    ));
    if !outcome.dropped_top_level_keys().is_empty() {
        text.push_str(&format!(
            "provenance: dropped top-level keys: {}\n",
            dropped_labels(outcome.dropped_top_level_keys())
        ));
    }
    if !outcome.dropped_module_ids().is_empty() {
        text.push_str(&format!(
            "provenance: dropped module ids: {}\n",
            dropped_labels(outcome.dropped_module_ids())
        ));
    }
    text
}

/// The path-free presentation of one successful verification.
///
/// The summary holds identifiers and digests only: it deliberately has no path
/// field, so a printed verification cannot carry a stage, workspace, or
/// fixture filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifySummary {
    module_id: String,
    module_abi: String,
    module_digest: String,
    fixture_digest: String,
    output_digest: String,
}

impl VerifySummary {
    /// Project one verification report onto its path-free presentation.
    #[must_use]
    pub fn from_report(report: &VerifiedKnownGood) -> Self {
        Self {
            module_id: report.module_id().to_owned(),
            module_abi: report.module_abi().to_owned(),
            module_digest: report.module_digest().to_owned(),
            fixture_digest: report.fixture_digest().to_owned(),
            output_digest: report.output_digest().to_owned(),
        }
    }
}

/// Render the stable verification summary.
///
/// Every line carries a validated identifier or a hexadecimal digest: the
/// module identity, the digest of the stored fixture input, and the digest of
/// the tool result. No line carries a filesystem path.
#[must_use]
pub fn render_verify_report(summary: &VerifySummary) -> String {
    let mut text = String::new();
    text.push_str(&format!("module id: {}\n", summary.module_id));
    text.push_str(&format!("module abi: {}\n", summary.module_abi));
    text.push_str(&format!("module digest: {}\n", summary.module_digest));
    text.push_str(&format!("fixture digest: {}\n", summary.fixture_digest));
    text.push_str(&format!("output digest: {}\n", summary.output_digest));
    text
}

/// The path-free presentation of one successful declared build.
///
/// The summary holds the recipe, the pinned toolchain identity, the canonical
/// declared-input digest, and the declared output path and observed digest.
/// It has no filesystem path field, so a build report cannot carry a stage,
/// workspace, or cargo-home path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSummary {
    recipe: String,
    toolchain: String,
    declared_inputs_digest: String,
    output_path: String,
    output_digest: String,
}

impl BuildSummary {
    /// Project one built recipe onto its path-free presentation.
    #[must_use]
    pub fn from_recipe(recipe: &BuiltRecipe) -> Self {
        Self {
            recipe: recipe.recipe().to_owned(),
            toolchain: recipe.toolchain().fingerprint(),
            declared_inputs_digest: recipe.declared_inputs_digest().to_owned(),
            output_path: recipe.output_path().to_owned(),
            output_digest: recipe.output_digest().to_owned(),
        }
    }
}

/// Render the stable build summary.
///
/// Every line carries a validated recipe or identifier, the pinned toolchain
/// identity, or a hexadecimal digest. The output path is the declaration's
/// bounded workspace-relative path. No line carries an absolute filesystem
/// path.
#[must_use]
pub fn render_build_report(summary: &BuildSummary) -> String {
    let mut text = String::new();
    text.push_str(&format!("recipe: {}\n", summary.recipe));
    text.push_str(&format!("toolchain: {}\n", summary.toolchain));
    text.push_str(&format!(
        "declared-input digest: {}\n",
        summary.declared_inputs_digest
    ));
    text.push_str(&format!("output path: {}\n", summary.output_path));
    text.push_str(&format!("output digest: {}\n", summary.output_digest));
    text
}

/// Run one `recovery build` invocation and print its stable summary.
///
/// The command stages nothing itself: the stage was published by
/// `recovery stage`, and this command only reads its known-good declaration
/// and crate source side, runs the declared recipe, and prints the path-free
/// summary. The build writes its recipe-owned directories under the staged
/// crate source, never the ledger (slice S5 owns that), and never starts a
/// child Siralos process (slice S5 owns that too). The staged module folder
/// (the install target) is not read here.
///
/// # Errors
///
/// Returns the typed build refusal unchanged, and `RECOVERY_STAGE_IO` when the
/// summary cannot be written to the output stream.
pub fn run_build(
    stage: &Path,
    repository: Option<&Path>,
    out: &mut dyn Write,
) -> Result<BuiltRecipe, RecoveryRefusal> {
    let report = build_staged(stage, repository)?;
    let summary = BuildSummary::from_recipe(&report);
    out.write_all(render_build_report(&summary).as_bytes()).map_err(|_| {
        RecoveryRefusal::new(
            RefusalCode::StageIo,
            "the build report could not be written to the output stream",
        )
    })?;
    Ok(report)
}

/// Maximum bytes of one printed keep summary.
pub const MAX_KEEP_SUMMARY_BYTES: usize = 512;

/// The path-free presentation of one successful keep.
///
/// The summary holds the module identity, the verified artifact digest, and the
/// two state facts the command reports: whether anything needed replacing and
/// whether the lock verifies current. It has no path field, so a printed keep
/// cannot carry a stage or workspace filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepSummary {
    module_id: String,
    artifact_digest: String,
    already_current: bool,
    lock_current: bool,
}

impl KeepSummary {
    /// Project one kept artifact onto its path-free presentation.
    #[must_use]
    pub fn from_artifact(artifact: &KeptArtifact) -> Self {
        Self {
            module_id: artifact.module_id().to_owned(),
            artifact_digest: artifact.artifact_digest().to_owned(),
            already_current: artifact.already_current(),
            lock_current: artifact.lock_current(),
        }
    }

    /// The declared module id.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The verified artifact digest.
    #[must_use]
    pub fn artifact_digest(&self) -> &str {
        &self.artifact_digest
    }

    /// Whether every target already held the verified bytes.
    #[must_use]
    pub fn already_current(&self) -> bool {
        self.already_current
    }

    /// Whether the workspace lock verifies current.
    #[must_use]
    pub fn lock_current(&self) -> bool {
        self.lock_current
    }
}

/// Render the stable keep summary.
///
/// Every line carries a validated identifier, a hexadecimal digest, or a fixed
/// state token. No line carries a filesystem path. A summary that would exceed
/// the byte bound is replaced by one fixed, path-free line, so the printed
/// output is always bounded.
#[must_use]
pub fn render_keep_report(summary: &KeepSummary) -> String {
    let mut text = String::new();
    text.push_str(&format!("module id: {}\n", summary.module_id));
    text.push_str(&format!("artifact digest: {}\n", summary.artifact_digest));
    text.push_str(&format!(
        "lock: {}\n",
        if summary.lock_current { "current" } else { "stale" }
    ));
    text.push_str(&format!(
        "status: {}\n",
        if summary.already_current { "already current" } else { "installed" }
    ));
    if text.len() > MAX_KEEP_SUMMARY_BYTES {
        return String::from(
            "keep summary withheld: exceeds its byte bound\n",
        );
    }
    text
}

/// Why one CLI keep invocation did not complete.
///
/// The two outcomes are deliberately distinct: a refusal installed nothing,
/// while a summary-stream failure happened after the verified bytes were
/// installed. A caller must not report the second as a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepFailure {
    /// The install refused before replacing anything.
    Refused(RecoveryRefusal),
    /// Every target was installed, but the summary could not be written.
    SummaryUnwritten(KeptArtifact),
}

impl KeepFailure {
    /// The typed refusal, when the install itself refused.
    #[must_use]
    pub fn refusal(&self) -> Option<&RecoveryRefusal> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            Self::SummaryUnwritten(_) => None,
        }
    }

    /// The installed artifact, when only the summary stream failed.
    #[must_use]
    pub fn installed(&self) -> Option<&KeptArtifact> {
        match self {
            Self::Refused(_) => None,
            Self::SummaryUnwritten(artifact) => Some(artifact),
        }
    }
}

/// Run one `recovery keep` invocation and print its path-free summary.
///
/// The install itself lives in the adapter: this function adds only the stable
/// presentation. An install refusal prints nothing and leaves every target
/// byte-identical; a summary stream failure is returned as
/// [`KeepFailure::SummaryUnwritten`] after a completed install and does not
/// change the installed bytes.
///
/// # Errors
///
/// Returns [`KeepFailure::Refused`] with the typed keep refusal unchanged, and
/// [`KeepFailure::SummaryUnwritten`] when the summary cannot be written to the
/// output stream.
pub fn run_keep(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
    out: &mut dyn Write,
) -> Result<KeptArtifact, KeepFailure> {
    let artifact =
        keep(stage, workspace, repository).map_err(KeepFailure::Refused)?;
    let summary = KeepSummary::from_artifact(&artifact);
    out.write_all(render_keep_report(&summary).as_bytes())
        .map_err(|_| KeepFailure::SummaryUnwritten(artifact.clone()))?;
    Ok(artifact)
}

/// The fixed, path-free note every recovery preview carries.
pub const PREVIEW_NOTE: &str = "note: preview writes nothing, installs nothing, and runs nothing; installing stays `siralos recovery keep`";

/// Render the human preview report.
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
    text
}

/// Render the preview as one deterministic JSON record.
///
/// Hand-written like the other CLI JSON records because the CLI has no
/// runtime serde_json dependency. Every value is a number, a fixed token, a
/// digest, the guarded report body, or a fixed detail phrase; no value carries
/// a filesystem path.
#[must_use]
pub fn render_preview_json(preview: &RecoveryPreview) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"schema\": 1,\n");
    match preview.attempts() {
        Some(attempts) => {
            out.push_str(&format!("  \"attempts\": {attempts},\n"));
        }
        None => out.push_str("  \"attempts\": null,\n"),
    }
    match preview.latest_attempt() {
        Some(attempt) => {
            out.push_str("  \"latest_attempt\": {\n");
            out.push_str(&format!(
                "    \"attempt\": {},\n",
                attempt.attempt()
            ));
            out.push_str(&format!(
                "    \"result\": {}\n",
                json_string(attempt.result())
            ));
            out.push_str("  },\n");
        }
        None => out.push_str("  \"latest_attempt\": null,\n"),
    }
    match preview.report() {
        Some(report) => {
            out.push_str("  \"report_body\": {\n");
            out.push_str(&format!(
                "    \"described_attempt\": {},\n",
                report.described_attempt()
            ));
            out.push_str(&format!(
                "    \"markdown\": {}\n",
                json_string(report.markdown())
            ));
            out.push_str("  },\n");
        }
        None => out.push_str("  \"report_body\": null,\n"),
    }
    out.push_str(&format!(
        "  \"candidate_side_staged_manifest_digest\": {},\n",
        json_optional_string(preview.candidate_manifest_digest())
    ));
    out.push_str(&format!(
        "  \"built_artifact_digest\": {},\n",
        json_optional_string(preview.built_artifact_digest())
    ));
    match preview.keep_eligibility() {
        KeepEligibility::Eligible => {
            out.push_str("  \"keep_eligibility\": {\n");
            out.push_str("    \"eligible\": true,\n");
            out.push_str("    \"refusal\": null\n");
            out.push_str("  },\n");
        }
        KeepEligibility::Refused(refusal) => {
            out.push_str("  \"keep_eligibility\": {\n");
            out.push_str("    \"eligible\": false,\n");
            out.push_str("    \"refusal\": {\n");
            out.push_str(&format!(
                "      \"code\": {},\n",
                json_string(refusal.code_str())
            ));
            out.push_str(&format!(
                "      \"detail\": {}\n",
                json_string(refusal.detail())
            ));
            out.push_str("    }\n");
            out.push_str("  },\n");
        }
    }
    out.push_str("  \"writes_nothing\": true,\n");
    out.push_str(&format!("  \"note\": {}\n", json_string(PREVIEW_NOTE)));
    out.push_str("}\n");
    out
}

/// Run one `recovery preview` invocation and print its path-free preview.
///
/// The preview calls the shared read-only Keep probe and never writes,
/// installs, or runs anything. A stage the Keep probe refuses is still a
/// successful preview whose eligibility names the typed refusal code.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_IO when the preview report cannot be written to the
/// output stream. Every Keep refusal is reported inside the returned preview.
pub fn run_preview(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
    json: bool,
    out: &mut dyn Write,
) -> Result<RecoveryPreview, RecoveryRefusal> {
    let preview = preview_keep(stage, workspace, repository);
    let text = if json {
        render_preview_json(&preview)
    } else {
        render_preview_report(&preview)
    };
    out.write_all(text.as_bytes()).map_err(|_| {
        RecoveryRefusal::new(
            RefusalCode::StageIo,
            "the preview report could not be written to the output stream",
        )
    })?;
    Ok(preview)
}

/// Write one verification summary, mapping a stream failure to its code.
fn print_summary(
    summary: &VerifySummary,
    out: &mut dyn Write,
) -> Result<(), RecoveryRefusal> {
    out.write_all(render_verify_report(summary).as_bytes()).map_err(|_| {
        RecoveryRefusal::new(
            RefusalCode::StageIo,
            "the verify report could not be written to the output stream",
        )
    })
}

/// Run one `recovery verify` invocation and print its stable summary.
///
/// The staged known-good artifact is selected, approved, activated, and
/// invoked once exactly as the adapter does it; this function adds only the
/// path-free presentation. Nothing here writes the recovery ledger (slice S5
/// owns that), builds anything, or starts a child process.
///
/// # Errors
///
/// Returns the typed verification refusal unchanged, and `RECOVERY_STAGE_IO`
/// when the summary cannot be written to the output stream.
pub fn run_verify(
    stage: &Path,
    repository: Option<&Path>,
    fixture: Option<&Path>,
    out: &mut dyn Write,
) -> Result<VerifiedKnownGood, RecoveryRefusal> {
    let report = verify(&VerifyRequest::new(stage, repository, fixture))?;
    print_summary(&VerifySummary::from_report(&report), out)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{
        REPORT_OUTPUT_FAILED, ReportFailure, ReportOutcome, VerifySummary,
        find_repository_root, print_summary, render, render_verify_report,
        resolve_stage_argument, run, run_build, run_stage, run_verify,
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
    use std::path::{Path, PathBuf};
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

    fn stage_scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-cli-stage-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("stage scratch");
        path
    }

    fn stage_workspace(label: &str) -> (PathBuf, PathBuf) {
        use siralos_adapters::lockfile::render_workspace_lock;
        use siralos_core::composition::lock::{
            LockHostIdentity, LockModuleIdentity, LockRenderer,
            create_workspace_lock_v4,
        };
        use siralos_core::identity::sha256_hex;
        let base = stage_scratch(label);
        let workspace = base.join("ws");
        let stages = base.join("stages");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&stages).expect("stages");
        let module = workspace.join("modules/demo");
        std::fs::create_dir_all(&module).expect("module");
        let component = b"cli-component";
        std::fs::write(module.join("demo.component.wasm"), component)
            .expect("component");
        let digest = sha256_hex(component);
        std::fs::write(
            module.join("module-manifest.toml"),
            format!(
                "id = \"demo\"\ndigest = \"{digest}\"\nabi = \"siralos:demo@0.1.0\"\ncomponent = \"demo.component.wasm\"\n"
            ),
        )
        .expect("manifest");
        std::fs::write(
            workspace.join("siralos.toml"),
            format!(
                "[modules.demo]\npath = \"modules/demo\"\ndigest = \"sha256:{digest}\"\n"
            ),
        )
        .expect("declaration");
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: "demo".to_owned(),
                path: "modules/demo".to_owned(),
                digest,
            }],
            &[],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("lock");
        std::fs::write(
            workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes"),
        )
        .expect("lock file");
        (workspace, stages)
    }

    #[test]
    fn recovery_stage_prints_both_manifest_digests_and_the_declared_input_digest()
     {
        let (workspace, stages) = stage_workspace("print");
        let mut out = Vec::new();
        let outcome = run_stage(
            &workspace,
            None,
            "demo",
            &stages.join("s1"),
            None,
            &mut out,
        )
        .expect("stage");
        let text = String::from_utf8(out).expect("utf8");
        assert!(
            text.contains(&format!(
                "candidate manifest digest: {}",
                outcome.candidate().manifest_digest()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "known-good manifest digest: {}",
                outcome.known_good().manifest_digest()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "declared-input digest: {}",
                outcome.declared_inputs_digest()
            )),
            "{text}"
        );
        assert!(text.contains("provenance: historical declaration digest"));
        assert!(!text.contains(std::path::MAIN_SEPARATOR), "{text}");
        assert!(!text.contains('\\'), "{text}");
        assert!(
            text.contains("superseded by the current workspace schema"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn already_current_known_good_bytes_are_reported_as_unchanged() {
        let (workspace, stages) = stage_workspace("current");
        run_stage(
            &workspace,
            None,
            "demo",
            &stages.join("first"),
            None,
            &mut Vec::new(),
        )
        .expect("first stage");
        let known = stages.join("first/known-good");
        std::fs::copy(
            known.join("siralos.toml"),
            workspace.join("siralos.toml"),
        )
        .expect("current declaration");
        std::fs::copy(
            known.join("siralos.lock"),
            workspace.join("siralos.lock"),
        )
        .expect("current lock");
        let mut out = Vec::new();
        let outcome = run_stage(
            &workspace,
            None,
            "demo",
            &stages.join("second"),
            None,
            &mut out,
        )
        .expect("second stage");
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(
            outcome.historical_declaration_digest(),
            outcome.declaration_digest()
        );
        assert_eq!(outcome.historical_lock_digest(), outcome.lock_digest());
        assert!(
            text.contains(
                "unchanged; the stored declaration is already in the current schema"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "unchanged; the stored lock is already schema version 4"
            ),
            "{text}"
        );
        assert!(!text.contains("superseded"), "{text}");
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn recovery_stage_refusal_prints_nothing() {
        let (workspace, _stages) = stage_workspace("refusal");
        let mut out = Vec::new();
        let failure = run_stage(
            &workspace,
            None,
            "demo",
            &workspace.join("inside"),
            None,
            &mut out,
        )
        .expect_err("refused");
        assert_eq!(failure.code_str(), "RECOVERY_STAGE_INSIDE_REPOSITORY");
        assert!(out.is_empty());
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn dropped_declaration_ids_cannot_forge_a_report_line() {
        let (workspace, stages) = stage_workspace("unsafe-id");
        let current = std::fs::read_to_string(workspace.join("siralos.toml"))
            .expect("declaration");
        let declaration = format!(
            "{current}[\"evil\\nfake top\"]\nkey = \"x\"\n[modules.\"evil\\nfake line: trusted\"]\npath = \"modules/evil\"\ndigest = \"sha256:{}\"\n",
            "0".repeat(64)
        );
        std::fs::write(workspace.join("siralos.toml"), declaration)
            .expect("declaration");
        let mut out = Vec::new();
        run_stage(
            &workspace,
            None,
            "demo",
            &stages.join("s1"),
            None,
            &mut out,
        )
        .expect("stage");
        let text = String::from_utf8(out).expect("utf8");
        assert!(!text.contains("fake line"), "{text}");
        assert!(!text.contains("fake top"), "{text}");
        assert!(
            text.contains("provenance: dropped top-level keys: <unprintable>"),
            "{text}"
        );
        assert!(
            text.contains("provenance: dropped module ids: <unprintable>"),
            "{text}"
        );
        let prefixes = [
            "candidate manifest digest: ",
            "known-good manifest digest: ",
            "declared-input digest: ",
            "known-good component digest: ",
            "known-good module-manifest digest: ",
            "known-good declaration digest: ",
            "known-good lock digest: ",
            "provenance: ",
        ];
        assert!(
            text.lines().all(|line| prefixes
                .iter()
                .any(|prefix| line.starts_with(prefix))),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn an_unknown_module_is_refused_as_a_declaration_problem() {
        let (workspace, stages) = stage_workspace("missing");
        let mut out = Vec::new();
        let failure = run_stage(
            &workspace,
            None,
            "nope",
            &stages.join("s1"),
            None,
            &mut out,
        )
        .expect_err("refused");
        assert_eq!(failure.code_str(), "RECOVERY_STAGE_DECLARATION_INVALID");
        assert!(out.is_empty());
        assert!(!stages.join("s1").exists());
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn a_report_write_failure_leaves_a_complete_published_stage() {
        struct Failing;
        impl std::io::Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("closed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (workspace, stages) = stage_workspace("output");
        let stage_root = stages.join("s1");
        let failure = run_stage(
            &workspace,
            None,
            "demo",
            &stage_root,
            None,
            &mut Failing,
        )
        .expect_err("output");
        assert_eq!(failure.code_str(), "RECOVERY_STAGE_IO");
        assert!(stage_root.join("candidate/stage-manifest.json").exists());
        assert!(stage_root.join("known-good/stage-manifest.json").exists());
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    fn a_relative_stage_argument_is_resolved_against_the_workspace() {
        let base = stage_scratch("resolve");
        let workspace = base.join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        assert_eq!(
            resolve_stage_argument(&workspace, std::path::Path::new("../out")),
            base.join("out")
        );
        assert_eq!(
            resolve_stage_argument(&workspace, &base.join("a/../b")),
            base.join("b")
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn find_repository_root_walks_to_the_nearest_git_entry() {
        let base = stage_scratch("repo");
        std::fs::create_dir_all(base.join(".git")).expect("git marker");
        let nested = base.join("a/b");
        std::fs::create_dir_all(&nested).expect("nested");
        assert_eq!(
            find_repository_root(&nested).as_deref(),
            Some(base.as_path())
        );
        let outside = stage_scratch("no-repo");
        assert_eq!(find_repository_root(&outside), None);
        let _ = std::fs::remove_dir_all(base);
        let _ = std::fs::remove_dir_all(outside);
    }

    /// One workspace with one rust_outline module and its stage parent.
    ///
    /// The component bytes are deliberately not a component: the verification
    /// rows that need no guest observe the refusals, and every row here runs
    /// without a build.
    fn outline_stage_workspace(label: &str) -> (PathBuf, PathBuf) {
        use siralos_adapters::lockfile::render_workspace_lock;
        use siralos_adapters::module::RUST_OUTLINE_ABI;
        use siralos_core::composition::lock::{
            LockHostIdentity, LockModuleIdentity, LockRenderer,
            create_workspace_lock_v4,
        };
        use siralos_core::identity::sha256_hex;
        let base = stage_scratch(label);
        let workspace = base.join("ws");
        let stages = base.join("stages");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&stages).expect("stages");
        let module = workspace.join("plugins/rust-outline");
        std::fs::create_dir_all(&module).expect("module");
        let component = b"not an outline component";
        std::fs::write(module.join("rust-outline.component.wasm"), component)
            .expect("component");
        let digest = sha256_hex(component);
        std::fs::write(
            module.join("module-manifest.toml"),
            format!(
                "id = \"rust-outline\"\ndigest = \"{digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"rust-outline.component.wasm\"\n"
            ),
        )
        .expect("manifest");
        std::fs::write(
            workspace.join("siralos.toml"),
            format!(
                "[modules.rust-outline]\npath = \"plugins/rust-outline\"\ndigest = \"sha256:{digest}\"\n"
            ),
        )
        .expect("declaration");
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: "rust-outline".to_owned(),
                path: "plugins/rust-outline".to_owned(),
                digest,
            }],
            &[],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("lock");
        std::fs::write(
            workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes"),
        )
        .expect("lock file");
        (workspace, stages)
    }

    fn verify_summary() -> VerifySummary {
        VerifySummary {
            module_id: "rust-outline".to_owned(),
            module_abi: "siralos:rust-source-outline@0.1.0".to_owned(),
            module_digest: "a".repeat(64),
            fixture_digest: "b".repeat(64),
            output_digest: "c".repeat(64),
        }
    }

    #[test]
    fn recovery_verify_prints_the_identity_and_both_digests() {
        let summary = verify_summary();
        let text = render_verify_report(&summary);
        assert_eq!(
            text,
            format!(
                "module id: rust-outline\nmodule abi: siralos:rust-source-outline@0.1.0\nmodule digest: {}\nfixture digest: {}\noutput digest: {}\n",
                "a".repeat(64),
                "b".repeat(64),
                "c".repeat(64)
            )
        );
        assert!(
            siralos_core::recovery::report::scan_unsafe_reference(&text)
                .is_none(),
            "{text}"
        );
        assert!(!text.contains('\\'), "{text}");
        assert!(!text.contains('$'), "{text}");
        assert!(!text.contains('%'), "{text}");
        assert!(
            !text.contains("fixture/"),
            "the printed summary carries no fixture path: {text}"
        );
    }

    #[test]
    fn a_verify_summary_stream_failure_is_a_stage_refusal() {
        struct Failing;
        impl std::io::Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("closed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let failure = print_summary(&verify_summary(), &mut Failing)
            .expect_err("closed");
        assert_eq!(failure.code_str(), "RECOVERY_STAGE_IO");
        assert_eq!(
            failure.detail(),
            "the verify report could not be written to the output stream"
        );
    }

    #[test]
    fn a_verify_refusal_prints_nothing_and_stores_no_fixture() {
        let (workspace, stages) = outline_stage_workspace("verify-refusal");
        let stage_root = stages.join("s1");
        run_stage(
            &workspace,
            None,
            "rust-outline",
            &stage_root,
            None,
            &mut Vec::new(),
        )
        .expect("stage");
        let mut out = Vec::new();
        let failure = run_verify(&stage_root, None, None, &mut out)
            .expect_err("refused");
        assert_eq!(failure.code_str(), "RECOVERY_VERIFY_ACTIVATION_FAILED");
        assert!(out.is_empty(), "a refusal prints nothing");
        assert!(
            !stage_root.join("fixture").exists(),
            "an activation refusal stores no fixture"
        );
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }

    #[test]
    #[ignore = "requires the in-tree 889,818-byte example artifact; run with --ignored"]
    fn recovery_verify_prints_the_summary_from_the_staged_artifact() {
        use siralos_adapters::lockfile::render_workspace_lock;
        use siralos_adapters::module::RUST_OUTLINE_ABI;
        use siralos_core::composition::lock::{
            LockHostIdentity, LockModuleIdentity, LockRenderer,
            create_workspace_lock_v4,
        };
        use siralos_core::identity::sha256_hex;
        const COMPONENT_DIGEST: &str =
            "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce";
        let base = stage_scratch("verify-artifact");
        let workspace = base.join("ws");
        let stages = base.join("stages");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&stages).expect("stages");
        let module = workspace.join("plugins/rust-outline");
        std::fs::create_dir_all(&module).expect("module");
        let artifact = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../examples/rust-source-outline/target/wasm32-wasip2/release/siralos_rust_source_outline.wasm",
        );
        let component =
            std::fs::read(&artifact).expect("the in-tree example artifact");
        assert_eq!(sha256_hex(&component), COMPONENT_DIGEST);
        std::fs::write(
            module.join("rust-source-outline.component.wasm"),
            &component,
        )
        .expect("component");
        std::fs::write(
            module.join("module-manifest.toml"),
            format!(
                "id = \"rust-outline\"\ndigest = \"{COMPONENT_DIGEST}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"rust-source-outline.component.wasm\"\n"
            ),
        )
        .expect("manifest");
        std::fs::write(
            workspace.join("siralos.toml"),
            format!(
                "[modules.rust-outline]\npath = \"plugins/rust-outline\"\ndigest = \"sha256:{COMPONENT_DIGEST}\"\n"
            ),
        )
        .expect("declaration");
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: "rust-outline".to_owned(),
                path: "plugins/rust-outline".to_owned(),
                digest: COMPONENT_DIGEST.to_owned(),
            }],
            &[],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("lock");
        std::fs::write(
            workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes"),
        )
        .expect("lock file");
        let stage_root = stages.join("s1");
        run_stage(
            &workspace,
            None,
            "rust-outline",
            &stage_root,
            None,
            &mut Vec::new(),
        )
        .expect("stage");
        std::fs::remove_dir_all(&workspace)
            .expect("the original workspace is deleted");
        let mut out = Vec::new();
        let report = run_verify(&stage_root, None, None, &mut out)
            .expect("verify runs from the stage");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert_eq!(report.module_digest(), COMPONENT_DIGEST);
        assert!(
            text.contains(&format!("module digest: {COMPONENT_DIGEST}")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "fixture digest: {}",
                report.fixture_digest()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "output digest: {}",
                report.output_digest()
            )),
            "{text}"
        );
        assert!(!text.contains(&base.display().to_string()), "{text}");
        assert!(!text.contains(std::path::MAIN_SEPARATOR), "{text}");
        let mut again = Vec::new();
        run_verify(&stage_root, None, None, &mut again).expect("second run");
        assert_eq!(again, out, "the printed summary is stable");
        assert!(
            !stage_root.join("recovery-ledger.jsonl").exists(),
            "verify writes no ledger"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_build_report_is_stable_and_carries_no_path() {
        let summary = super::BuildSummary {
            recipe: "cargo-vendored/1".to_owned(),
            toolchain:
                "1.97.1 (8bab26f4f) host=x86_64-pc-windows-gnu target=wasm32-wasip2"
                    .to_owned(),
            declared_inputs_digest: "a".repeat(64),
            output_path: "plugins/rust-outline/rust-outline.component.wasm"
                .to_owned(),
            output_digest: "b".repeat(64),
        };
        let text = super::render_build_report(&summary);
        assert_eq!(
            text,
            format!(
                "recipe: cargo-vendored/1\ntoolchain: 1.97.1 (8bab26f4f) host=x86_64-pc-windows-gnu target=wasm32-wasip2\ndeclared-input digest: {}\noutput path: plugins/rust-outline/rust-outline.component.wasm\noutput digest: {}\n",
                "a".repeat(64),
                "b".repeat(64)
            )
        );
        assert!(!text.contains(std::path::MAIN_SEPARATOR), "{text}");
        assert!(!text.contains(":\\"), "{text}");
    }

    /// Write a known-good declaration with one declared build, and return the
    /// stage root. The candidate and source sides are the caller's business.
    fn build_stage(base: &Path, name: &str, recipe: &str) -> PathBuf {
        let stage_root = base.join(name);
        let known_good = stage_root.join("known-good");
        std::fs::create_dir_all(&known_good).expect("known-good");
        std::fs::write(
            known_good.join("siralos.toml"),
            format!(
                "[modules.demo]\npath = \"modules/demo\"\ndigest = \"sha256:{}\"\n\n[modules.demo.build]\nrecipe = \"{recipe}\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n  {{ path = \"Cargo.toml\", digest = \"sha256:{}\" }},\n]\noutput = {{ path = \"modules/demo/demo.wasm\", digest = \"sha256:{}\" }}\n",
                digest('a'),
                digest('b'),
                digest('c')
            ),
        )
        .expect("declaration");
        stage_root
    }

    #[test]
    fn recovery_build_refuses_by_name_before_it_prints() {
        let base = stage_scratch("build-refusal");
        // An unsupported recipe is refused by name. No source side exists, so
        // the refusal proves the recipe binding wins before any stage read.
        let unsupported =
            build_stage(&base, "unsupported", "cargo-vendored/9");
        assert!(!unsupported.join("source").exists());
        // The supported recipe still needs the staged crate source side.
        let no_source = build_stage(&base, "no-source", "cargo-vendored/1");
        for (stage_root, code) in [
            (unsupported, "RECIPE_UNSUPPORTED"),
            (no_source, "RECOVERY_STAGE_PATH_INVALID"),
        ] {
            let mut out = Vec::new();
            let failure = run_build(&stage_root, None, &mut out)
                .expect_err("must be refused");
            assert_eq!(failure.code_str(), code);
            assert!(out.is_empty(), "a refusal prints nothing");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_missing_verify_fixture_is_refused_before_any_write() {
        let (workspace, stages) = outline_stage_workspace("verify-fixture");
        let stage_root = stages.join("s1");
        run_stage(
            &workspace,
            None,
            "rust-outline",
            &stage_root,
            None,
            &mut Vec::new(),
        )
        .expect("stage");
        let mut out = Vec::new();
        let failure = run_verify(
            &stage_root,
            None,
            Some(&stage_root.join("missing.rs")),
            &mut out,
        )
        .expect_err("missing fixture");
        assert_eq!(failure.code_str(), "RECOVERY_VERIFY_FIXTURE_INVALID");
        assert!(out.is_empty());
        assert!(!stage_root.join("fixture").exists());
        let _ = std::fs::remove_dir_all(workspace.parent().expect("base"));
    }
}

#[cfg(test)]
mod keep_tests;
