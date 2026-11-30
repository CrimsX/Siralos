//! The bounded recovery attempt ledger: records, validation, and the series.
//!
//! One record is one candidate attempt, or one step-journal snapshot of an
//! attempt in progress. A record carries the observed steps (a prefix of the
//! step vocabulary, with a failure last) and the five evidence dimensions the
//! new-evidence rule compares: the candidate stage manifest digest, the
//! declared input digests, the recipe identity, the known-good artifact
//! digest, and the probe digest.
//!
//! The child attempt appends one snapshot per completed step, before the next
//! step starts, so a killed child still has its first failure on disk. A
//! snapshot either opens the next attempt (exactly one observation) or extends
//! the attempt already recorded by exactly one observation with the attempt's
//! own evidence. The ledger is decoded back to one record per attempt, so the
//! report, the attempt count, and the new-evidence rule all see an attempt,
//! never a snapshot.
//!
//! Validation is closed and typed. Unknown fields are refused, step order is
//! enforced, attempts must run 1, 2, 3 in order without duplicates, a fourth
//! attempt is refused with RECOVERY_ATTEMPT_LIMIT, and an attempt whose
//! evidence is identical to any earlier attempt in the series is refused with
//! RECOVERY_NO_NEW_EVIDENCE: a series cannot retry an evidence set it already
//! presented. Declared inputs are compared as a set, so reordering a
//! declaration is not new evidence. A refusal never mutates the series, so a
//! refused attempt does not consume the bounded budget.
//!
//! Declared input paths are stage-relative, forward-slash only, and carry no
//! drive prefix, no parent traversal, no environment reference, and no
//! control character. A ledger therefore cannot smuggle a host path or an
//! environment value into a report.

use serde_json::{Map, Value};

use super::{
    MAX_RECOVERY_ATTEMPTS, MAX_RECOVERY_INPUTS, MAX_RECOVERY_LINE_BYTES,
    MAX_RECOVERY_PATH_BYTES, MAX_RECOVERY_RECIPE_BYTES, MAX_RECOVERY_RECORDS,
    RECOVERY_DIGEST_BYTES, RecoveryCode, RecoveryRefusal, RecoveryStep,
    RefusalCode,
};

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn malformed(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::LedgerLineMalformed, detail)
}

fn bounds(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::LedgerFieldBounds, detail)
}

fn missing() -> RecoveryRefusal {
    refusal(
        RefusalCode::LedgerMissingField,
        "a required record field is absent",
    )
}

/// True for a 64-character lowercase hexadecimal SHA-256 digest.
fn is_digest(value: &str) -> bool {
    value.len() == RECOVERY_DIGEST_BYTES
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validate one stage-relative declared input path.
fn validate_input_path(path: &str) -> Result<(), RecoveryRefusal> {
    if path.is_empty()
        || path.len() > MAX_RECOVERY_PATH_BYTES
        || path.chars().any(char::is_control)
    {
        return Err(bounds(
            "a declared input path is 1..=256 bytes without controls",
        ));
    }
    if path.contains('$') || path.contains('%') {
        return Err(refusal(
            RefusalCode::LedgerEnvironmentValue,
            "a declared input path must not carry an environment reference",
        ));
    }
    // Forward slashes only, and no table delimiter or code-span character:
    // rendered text then has exactly one separator spelling, and a declared
    // path can never break the report's Markdown table or escape a code span.
    if crate::workspace::path::validate_relative_path(path).is_err()
        || path.contains(':')
        || path.contains('\\')
        || path.contains('|')
        || path.contains('\u{60}')
    {
        return Err(refusal(
            RefusalCode::LedgerPathNotRelative,
            "a declared input path is stage-relative with / separators",
        ));
    }
    Ok(())
}

/// Validate one recipe identity.
fn validate_recipe(recipe: &str) -> Result<(), RecoveryRefusal> {
    if recipe.is_empty() || recipe.len() > MAX_RECOVERY_RECIPE_BYTES {
        return Err(bounds(
            "a recipe identity is 1..=128 bytes without controls",
        ));
    }
    if recipe.contains('$') || recipe.contains('%') {
        return Err(refusal(
            RefusalCode::LedgerEnvironmentValue,
            "a recipe identity must not carry an environment reference",
        ));
    }
    let plain = recipe.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '-' | '_' | '/' | '.' | '+')
    });
    if !plain {
        return Err(bounds(
            "a recipe identity is letters, digits, and - _ / . + only",
        ));
    }
    // A recipe names a build recipe, never a location: a leading separator, an
    // empty segment, or a parent segment would let a ledger hold a
    // path-shaped value that could only be refused later by the report scan.
    if recipe.starts_with('/')
        || recipe.ends_with('/')
        || recipe.contains("//")
        || recipe.contains("..")
    {
        return Err(bounds(
            "a recipe identity is relative, with no .. or empty segment",
        ));
    }
    Ok(())
}

/// One declared candidate build input: a stage-relative path and its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredInput {
    path: String,
    digest: String,
}

impl DeclaredInput {
    /// Validate and construct one declared input.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_PATH_NOT_RELATIVE for an empty, oversize, absolute,
    /// drive-prefixed, traversing, backslash-bearing, or otherwise
    /// non-stage-relative path; LEDGER_ENVIRONMENT_VALUE for an environment
    /// reference; and LEDGER_FIELD_BOUNDS for a digest that is not 64
    /// lowercase hex characters.
    pub fn new(path: &str, digest: &str) -> Result<Self, RecoveryRefusal> {
        validate_input_path(path)?;
        if !is_digest(digest) {
            return Err(bounds(
                "a declared input digest is 64 lowercase hex characters",
            ));
        }
        Ok(Self { path: path.to_owned(), digest: digest.to_owned() })
    }

    /// The stage-relative input path.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The declared input digest.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub(crate) fn to_value(&self) -> Value {
        Value::Object(Map::from_iter([
            ("digest".to_owned(), Value::from(self.digest.clone())),
            ("path".to_owned(), Value::from(self.path.clone())),
        ]))
    }

    fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = expect_object(value)?;
        refuse_unknown_fields(object, &["digest", "path"])?;
        require_fields(object, &["digest", "path"])?;
        let path = expect_string(object, "path")?;
        let digest = expect_string(object, "digest")?;
        Self::new(&path, &digest)
    }
}

/// The five evidence dimensions compared by the new-evidence rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptEvidence {
    stage_manifest_digest: String,
    inputs: Vec<DeclaredInput>,
    recipe: String,
    known_good_digest: String,
    probe_digest: String,
}

impl AttemptEvidence {
    /// Validate and construct one evidence snapshot.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_FIELD_BOUNDS for a digest that is not 64 lowercase hex
    /// characters, an invalid recipe identity, more than MAX_RECOVERY_INPUTS
    /// declared inputs, or a duplicate input path; and any
    /// [DeclaredInput::new] refusal for a declared input.
    pub fn new(
        stage_manifest_digest: &str,
        inputs: Vec<DeclaredInput>,
        recipe: &str,
        known_good_digest: &str,
        probe_digest: &str,
    ) -> Result<Self, RecoveryRefusal> {
        for (digest, detail) in [
            (
                stage_manifest_digest,
                "a stage manifest digest is 64 lowercase hex characters",
            ),
            (
                known_good_digest,
                "a known-good artifact digest is 64 lowercase hex characters",
            ),
            (probe_digest, "a probe digest is 64 lowercase hex characters"),
        ] {
            if !is_digest(digest) {
                return Err(bounds(detail));
            }
        }
        validate_recipe(recipe)?;
        if inputs.len() > MAX_RECOVERY_INPUTS {
            return Err(bounds(
                "an evidence snapshot declares at most 64 inputs",
            ));
        }
        let mut seen: Vec<&str> = Vec::with_capacity(inputs.len());
        for input in &inputs {
            if seen.contains(&input.path.as_str()) {
                return Err(bounds(
                    "a declared input path is declared once per snapshot",
                ));
            }
            seen.push(input.path.as_str());
        }
        Ok(Self {
            stage_manifest_digest: stage_manifest_digest.to_owned(),
            inputs,
            recipe: recipe.to_owned(),
            known_good_digest: known_good_digest.to_owned(),
            probe_digest: probe_digest.to_owned(),
        })
    }

    /// The candidate stage-manifest digest.
    #[must_use]
    pub fn stage_manifest_digest(&self) -> &str {
        &self.stage_manifest_digest
    }

    /// The declared input digests in declaration order.
    #[must_use]
    pub fn inputs(&self) -> &[DeclaredInput] {
        &self.inputs
    }

    /// The recipe identity.
    #[must_use]
    pub fn recipe(&self) -> &str {
        &self.recipe
    }

    /// The known-good artifact digest.
    #[must_use]
    pub fn known_good_digest(&self) -> &str {
        &self.known_good_digest
    }

    /// The probe digest.
    #[must_use]
    pub fn probe_digest(&self) -> &str {
        &self.probe_digest
    }

    /// Whether this snapshot differs in no dimension from the other one.
    ///
    /// An empty difference is what RECOVERY_NO_NEW_EVIDENCE refuses: a repair
    /// attempt must present at least one dimension that changed.
    #[must_use]
    pub fn same_evidence(&self, other: &Self) -> bool {
        self.stage_manifest_digest == other.stage_manifest_digest
            && same_declared_inputs(&self.inputs, &other.inputs)
            && self.recipe == other.recipe
            && self.known_good_digest == other.known_good_digest
            && self.probe_digest == other.probe_digest
    }

    pub(crate) fn to_value(&self) -> Value {
        Value::Object(Map::from_iter([
            (
                "inputs".to_owned(),
                Value::Array(
                    self.inputs.iter().map(DeclaredInput::to_value).collect(),
                ),
            ),
            (
                "known_good_digest".to_owned(),
                Value::from(self.known_good_digest.clone()),
            ),
            (
                "probe_digest".to_owned(),
                Value::from(self.probe_digest.clone()),
            ),
            ("recipe".to_owned(), Value::from(self.recipe.clone())),
            (
                "stage_manifest_digest".to_owned(),
                Value::from(self.stage_manifest_digest.clone()),
            ),
        ]))
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = expect_object(value)?;
        refuse_unknown_fields(
            object,
            &[
                "inputs",
                "known_good_digest",
                "probe_digest",
                "recipe",
                "stage_manifest_digest",
            ],
        )?;
        require_fields(
            object,
            &[
                "inputs",
                "known_good_digest",
                "probe_digest",
                "recipe",
                "stage_manifest_digest",
            ],
        )?;
        let stage_manifest_digest =
            expect_string(object, "stage_manifest_digest")?;
        let known_good_digest = expect_string(object, "known_good_digest")?;
        let probe_digest = expect_string(object, "probe_digest")?;
        let recipe = expect_string(object, "recipe")?;
        let declared = object
            .get("inputs")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed("the declared inputs are an array"))?;
        let mut inputs = Vec::with_capacity(declared.len());
        for entry in declared {
            inputs.push(DeclaredInput::from_value(entry)?);
        }
        Self::new(
            &stage_manifest_digest,
            inputs,
            &recipe,
            &known_good_digest,
            &probe_digest,
        )
    }
}

/// Whether two declarations are the same evidence.
///
/// The declaration order is not evidence: the same (path, digest) pairs in
/// another order describe the same declared inputs, so reordering alone cannot
/// claim a new-evidence attempt.
fn same_declared_inputs(
    left: &[DeclaredInput],
    right: &[DeclaredInput],
) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut left_keys: Vec<(&str, &str)> =
        left.iter().map(|input| (input.path(), input.digest())).collect();
    let mut right_keys: Vec<(&str, &str)> =
        right.iter().map(|input| (input.path(), input.digest())).collect();
    left_keys.sort_unstable();
    right_keys.sort_unstable();
    left_keys == right_keys
}

/// Whether one observed step passed or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    /// The step completed and its verification held.
    Passed,
    /// The step stopped the attempt.
    Failed,
}

impl StepStatus {
    /// The stable token written to the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }

    /// Parse one stored token; None for a token the vocabulary lacks.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "passed" => Some(Self::Passed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One observed step outcome.
///
/// A passed step carries no code; a failed step carries exactly one code from
/// the closed failure vocabulary. The constructors are the only way to build
/// an observation, so the pair cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepObservation {
    step: RecoveryStep,
    status: StepStatus,
    code: Option<RecoveryCode>,
}

impl StepObservation {
    /// A step that completed.
    #[must_use]
    pub fn passed(step: RecoveryStep) -> Self {
        Self { step, status: StepStatus::Passed, code: None }
    }

    /// A step that stopped the attempt with a typed failure code.
    #[must_use]
    pub fn failed(step: RecoveryStep, code: RecoveryCode) -> Self {
        Self { step, status: StepStatus::Failed, code: Some(code) }
    }

    /// The observed step.
    #[must_use]
    pub fn step(&self) -> RecoveryStep {
        self.step
    }

    /// Whether the step passed or failed.
    #[must_use]
    pub fn status(&self) -> StepStatus {
        self.status
    }

    /// The failure code of a failed step.
    #[must_use]
    pub fn code(&self) -> Option<RecoveryCode> {
        self.code
    }

    fn to_value(&self) -> Value {
        let mut object = Map::from_iter([
            ("status".to_owned(), Value::from(self.status.as_str())),
            ("step".to_owned(), Value::from(self.step.as_str())),
        ]);
        if let Some(code) = self.code {
            object.insert("code".to_owned(), Value::from(code.as_str()));
        }
        Value::Object(object)
    }

    fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = expect_object(value)?;
        refuse_unknown_fields(object, &["code", "status", "step"])?;
        require_fields(object, &["status", "step"])?;
        let step_token = expect_string(object, "step")?;
        let step = RecoveryStep::parse(&step_token).ok_or_else(|| {
            malformed("the step token is not in the vocabulary")
        })?;
        let status_token = expect_string(object, "status")?;
        let status = StepStatus::parse(&status_token).ok_or_else(|| {
            malformed("the status token is not in the vocabulary")
        })?;
        match status {
            StepStatus::Passed => {
                if object.contains_key("code") {
                    return Err(malformed("a passed step carries no code"));
                }
                Ok(Self::passed(step))
            }
            StepStatus::Failed => {
                let code_token = expect_string(object, "code")?;
                let code =
                    RecoveryCode::parse(&code_token).ok_or_else(|| {
                        malformed("the code token is not in the vocabulary")
                    })?;
                Ok(Self::failed(step, code))
            }
        }
    }
}

/// One bounded recovery record: one candidate attempt, or one snapshot of it.
///
/// The file keeps the snapshots a child wrote; a decoded ledger keeps only the
/// last snapshot of each attempt, because an attempt is what the report and the
/// attempt rules describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRecord {
    attempt: u32,
    observations: Vec<StepObservation>,
    evidence: AttemptEvidence,
}

impl RecoveryRecord {
    /// Validate and construct one attempt record.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_FIELD_BOUNDS when the attempt number is zero,
    /// RECOVERY_ATTEMPT_LIMIT when it is above the three-attempt bound, and
    /// LEDGER_EMPTY_ATTEMPT, LEDGER_STEP_OUT_OF_ORDER, LEDGER_DUPLICATE_STEP,
    /// or LEDGER_STEP_AFTER_FAILURE when the observations violate the step
    /// discipline.
    pub fn new(
        attempt: u32,
        observations: Vec<StepObservation>,
        evidence: AttemptEvidence,
    ) -> Result<Self, RecoveryRefusal> {
        if attempt == 0 {
            return Err(bounds("an attempt number starts at 1"));
        }
        if attempt > MAX_RECOVERY_ATTEMPTS {
            return Err(refusal(
                RefusalCode::AttemptLimit,
                "a recovery series holds at most three attempts",
            ));
        }
        validate_observations(&observations)?;
        Ok(Self { attempt, observations, evidence })
    }

    /// The series-relative attempt number (1, 2, or 3).
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The observed steps, in execution order.
    #[must_use]
    pub fn observations(&self) -> &[StepObservation] {
        &self.observations
    }

    /// The evidence snapshot of this attempt.
    #[must_use]
    pub fn evidence(&self) -> &AttemptEvidence {
        &self.evidence
    }

    /// The first (and therefore last) failed step of this attempt.
    #[must_use]
    pub fn failure(&self) -> Option<(RecoveryStep, RecoveryCode)> {
        self.observations
            .iter()
            .find(|observation| observation.status == StepStatus::Failed)
            .and_then(|observation| {
                observation.code.map(|code| (observation.step, code))
            })
    }

    /// Whether this attempt observed every step and every one passed.
    #[must_use]
    pub fn is_complete_pass(&self) -> bool {
        self.observations.len() == RecoveryStep::ALL.len()
            && self
                .observations
                .iter()
                .all(|observation| observation.status == StepStatus::Passed)
    }

    /// Encode this record as one deterministic ledger line.
    ///
    /// The encoding is canonical: object keys are sorted, observations keep
    /// the execution order, and declared inputs keep the declaration order.
    #[must_use]
    pub fn to_line(&self) -> String {
        let value = Value::Object(Map::from_iter([
            ("attempt".to_owned(), Value::from(self.attempt)),
            ("evidence".to_owned(), self.evidence.to_value()),
            (
                "observations".to_owned(),
                Value::Array(
                    self.observations
                        .iter()
                        .map(StepObservation::to_value)
                        .collect(),
                ),
            ),
        ]));
        value.to_string()
    }

    /// Parse and validate one ledger line.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_LINE_TOO_LONG above the 1 KiB line bound,
    /// LEDGER_LINE_MALFORMED for text that is not one JSON record,
    /// LEDGER_UNKNOWN_FIELD for an undeclared field, LEDGER_MISSING_FIELD for
    /// an absent one, and the record-validation refusals of
    /// [RecoveryRecord::new].
    pub fn from_line(line: &str) -> Result<Self, RecoveryRefusal> {
        if line.len() > MAX_RECOVERY_LINE_BYTES {
            return Err(refusal(
                RefusalCode::LedgerLineTooLong,
                "a ledger line is at most 1024 bytes",
            ));
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|_| malformed("the ledger line is not valid JSON"))?;
        let object = expect_object(&value)?;
        refuse_unknown_fields(
            object,
            &["attempt", "evidence", "observations"],
        )?;
        require_fields(object, &["attempt", "evidence", "observations"])?;
        let attempt = expect_u32(object, "attempt")?;
        let observations_value =
            object.get("observations").ok_or_else(missing)?;
        let entries = observations_value
            .as_array()
            .ok_or_else(|| malformed("the observations field is an array"))?;
        let mut observations = Vec::with_capacity(entries.len());
        for entry in entries {
            observations.push(StepObservation::from_value(entry)?);
        }
        let evidence_value = object.get("evidence").ok_or_else(missing)?;
        let evidence = AttemptEvidence::from_value(evidence_value)?;
        Self::new(attempt, observations, evidence)
    }
}

/// Decode one step-journal continuation of an attempt already recorded.
///
/// A continuation is accepted only when it carries the attempt's own evidence
/// and extends the recorded observations by exactly one step. The returned
/// record replaces the previous snapshot: the ledger's decoded form is one
/// record per attempt, so nothing downstream can observe a snapshot.
fn continue_attempt(
    previous: &RecoveryRecord,
    record: RecoveryRecord,
) -> Result<RecoveryRecord, RecoveryRefusal> {
    if !previous.evidence().same_evidence(record.evidence()) {
        return Err(refusal(
            RefusalCode::LedgerDuplicateAttempt,
            "an attempt continuation carries the attempt's recorded evidence",
        ));
    }
    let extends = record.observations().len()
        == previous.observations().len() + 1
        && record.observations().starts_with(previous.observations());
    if !extends {
        return Err(refusal(
            RefusalCode::LedgerDuplicateAttempt,
            "a step journal record extends the attempt by exactly one step",
        ));
    }
    Ok(record)
}

/// Refuse observations that are out of order, repeated, or follow a failure.
fn validate_observations(
    observations: &[StepObservation],
) -> Result<(), RecoveryRefusal> {
    if observations.is_empty() {
        return Err(refusal(
            RefusalCode::LedgerEmptyAttempt,
            "an attempt records at least one observed step",
        ));
    }
    if observations.len() > RecoveryStep::ALL.len() {
        return Err(bounds("an attempt observes at most four steps"));
    }
    for (index, observation) in observations.iter().enumerate() {
        let expected = RecoveryStep::ALL[index];
        if observation.step != expected {
            let repeated = observations[..index]
                .iter()
                .any(|seen| seen.step == observation.step);
            return Err(if repeated {
                refusal(
                    RefusalCode::LedgerDuplicateStep,
                    "a step is observed once per attempt",
                )
            } else {
                refusal(
                    RefusalCode::LedgerStepOutOfOrder,
                    "observed steps follow verify, build, test, launch",
                )
            });
        }
        if index + 1 < observations.len()
            && observation.status == StepStatus::Failed
        {
            return Err(refusal(
                RefusalCode::LedgerStepAfterFailure,
                "a failed step is the last observed step",
            ));
        }
    }
    Ok(())
}

fn expect_object(
    value: &Value,
) -> Result<&Map<String, Value>, RecoveryRefusal> {
    value
        .as_object()
        .ok_or_else(|| malformed("a record element is a JSON object"))
}

fn refuse_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), RecoveryRefusal> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(refusal(
                RefusalCode::LedgerUnknownField,
                "a record declares only the closed field set",
            ));
        }
    }
    Ok(())
}

fn require_fields(
    object: &Map<String, Value>,
    required: &[&str],
) -> Result<(), RecoveryRefusal> {
    for field in required {
        if !object.contains_key(*field) {
            return Err(missing());
        }
    }
    Ok(())
}

fn expect_string(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<String, RecoveryRefusal> {
    match object.get(field) {
        None => Err(missing()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(malformed("a record field has the wrong JSON type")),
    }
}

fn expect_u32(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<u32, RecoveryRefusal> {
    match object.get(field) {
        None => Err(missing()),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| {
                malformed("the attempt field is a positive integer")
            }),
        Some(_) => Err(malformed("a record field has the wrong JSON type")),
    }
}

/// The first failure selected from a validated ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirstFailure {
    attempt: u32,
    step: RecoveryStep,
    code: RecoveryCode,
}

impl FirstFailure {
    /// The attempt number that first failed.
    #[must_use]
    pub fn attempt(self) -> u32 {
        self.attempt
    }

    /// The first failed step.
    #[must_use]
    pub fn step(self) -> RecoveryStep {
        self.step
    }

    /// The typed code of the first failed step.
    #[must_use]
    pub fn code(self) -> RecoveryCode {
        self.code
    }
}

/// A ledger whose every line passed validation.
///
/// The type is the renderer's only input, so a report cannot state a claim the
/// ledger does not record. The fields are private and the only constructors
/// are [ValidatedLedger::parse] and [AttemptSeries::into_ledger], both of
/// which validate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLedger {
    records: Vec<RecoveryRecord>,
}

impl ValidatedLedger {
    /// Parse and validate one ledger, in line order.
    ///
    /// A line is either the first record of the next attempt or one more
    /// step-journal snapshot of the attempt the previous line belongs to. A
    /// snapshot repeats the attempt's evidence and extends its observations by
    /// exactly one step; the decoded ledger keeps one record per attempt, the
    /// last snapshot of each.
    ///
    /// # Errors
    ///
    /// Returns LEDGER_EMPTY for an empty ledger, LEDGER_RECORD_LIMIT above the
    /// record bound, LEDGER_DUPLICATE_ATTEMPT for a snapshot that does not
    /// extend its attempt, LEDGER_ATTEMPT_OUT_OF_ORDER, or
    /// LEDGER_ATTEMPT_NUMBERING for a series that is not 1, 2, 3 in order,
    /// RECOVERY_ATTEMPT_LIMIT for a fourth attempt,
    /// RECOVERY_NO_NEW_EVIDENCE for an attempt whose evidence repeats any
    /// earlier attempt, and every [RecoveryRecord::from_line] refusal for one
    /// line.
    pub fn parse(lines: &[&str]) -> Result<Self, RecoveryRefusal> {
        if lines.is_empty() {
            return Err(refusal(
                RefusalCode::LedgerEmpty,
                "the recovery ledger holds no records",
            ));
        }
        if lines.len() > MAX_RECOVERY_RECORDS {
            return Err(refusal(
                RefusalCode::LedgerRecordLimit,
                "the recovery ledger holds at most 64 records",
            ));
        }
        let mut records: Vec<RecoveryRecord> = Vec::with_capacity(lines.len());
        for line in lines {
            let record = RecoveryRecord::from_line(line)?;
            let Some(previous) = records.last_mut() else {
                if record.attempt() != 1 {
                    return Err(refusal(
                        RefusalCode::LedgerAttemptNumbering,
                        "the first attempt is attempt 1",
                    ));
                }
                records.push(record);
                continue;
            };
            if record.attempt() < previous.attempt() {
                return Err(refusal(
                    RefusalCode::LedgerAttemptOutOfOrder,
                    "attempt numbers are recorded in ascending order",
                ));
            }
            if record.attempt() == previous.attempt() {
                *previous = continue_attempt(previous, record)?;
                continue;
            }
            if record.attempt() != previous.attempt() + 1 {
                return Err(refusal(
                    RefusalCode::LedgerAttemptNumbering,
                    "attempt numbers run 1, 2, 3 without a gap",
                ));
            }
            if records.iter().any(|earlier| {
                earlier.evidence().same_evidence(record.evidence())
            }) {
                return Err(refusal(
                    RefusalCode::NoNewEvidence,
                    "a repair attempt must present new evidence",
                ));
            }
            records.push(record);
        }
        Ok(Self { records })
    }

    /// The validated records, in line order.
    #[must_use]
    pub fn records(&self) -> &[RecoveryRecord] {
        &self.records
    }

    /// How many attempts the ledger holds.
    #[must_use]
    pub fn attempts(&self) -> usize {
        self.records.len()
    }

    /// The first failure in the series, if any attempt failed.
    #[must_use]
    pub fn first_failure(&self) -> Option<FirstFailure> {
        self.records.iter().find_map(|record| {
            record.failure().map(|(step, code)| FirstFailure {
                attempt: record.attempt(),
                step,
                code,
            })
        })
    }

    /// The attempt the report's step table describes.
    ///
    /// The first-failure attempt is selected when the series failed, because
    /// that is the attempt whose unreached steps are unknown. A series with no
    /// failure selects its last attempt.
    #[must_use]
    pub fn report_attempt(&self) -> &RecoveryRecord {
        if let Some(failure) = self.first_failure() {
            if let Some(record) = self
                .records
                .iter()
                .find(|record| record.attempt() == failure.attempt())
            {
                return record;
            }
        }
        self.records.last().expect(
            "a validated ledger holds at least one record by construction",
        )
    }

    /// Consume the ledger into its attempt series.
    #[must_use]
    pub fn into_series(self) -> AttemptSeries {
        AttemptSeries { records: self.records }
    }
}

/// A bounded attempt series that enforces the evidence rule and the bound.
///
/// Every accepted attempt is appended; a refused attempt changes nothing, so a
/// refusal never consumes the three-attempt budget. The series is the write
/// path's authority: a record is accepted here before it is appended to a
/// ledger file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptSeries {
    records: Vec<RecoveryRecord>,
}

impl AttemptSeries {
    /// An empty series.
    #[must_use]
    pub fn new() -> Self {
        Self { records: Vec::new() }
    }

    /// The accepted records, in attempt order.
    #[must_use]
    pub fn records(&self) -> &[RecoveryRecord] {
        &self.records
    }

    /// How many attempts the series holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the series holds no attempt.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Compute the number the next attempt with this evidence would take.
    ///
    /// This is the parent's pre-flight: it applies the attempt bound and the
    /// new-evidence rule without writing anything, so a refused attempt spends
    /// no budget and leaves no ledger record.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_LIMIT when the series already holds three
    /// attempts and RECOVERY_NO_NEW_EVIDENCE when the evidence is identical to
    /// any earlier attempt.
    pub fn begin(
        &self,
        evidence: &AttemptEvidence,
    ) -> Result<u32, RecoveryRefusal> {
        if self.records.len() >= MAX_RECOVERY_ATTEMPTS as usize {
            return Err(refusal(
                RefusalCode::AttemptLimit,
                "a recovery series holds at most three attempts",
            ));
        }
        if self
            .records
            .iter()
            .any(|earlier| earlier.evidence().same_evidence(evidence))
        {
            return Err(refusal(
                RefusalCode::NoNewEvidence,
                "a repair attempt must present new evidence",
            ));
        }
        Ok(self.records.len() as u32 + 1)
    }

    /// Observe one more step of an attempt in progress.
    ///
    /// The first observation of an attempt opens it (exactly one step); each
    /// later observation extends the recorded attempt by exactly one step and
    /// carries the attempt's own evidence. The series keeps the last snapshot,
    /// so a later step can never shorten an attempt.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_LIMIT when a new attempt would exceed the
    /// bound, RECOVERY_NO_NEW_EVIDENCE when a new attempt repeats earlier
    /// evidence, LEDGER_ATTEMPT_NUMBERING for an attempt number that is not
    /// the open attempt or the next one, LEDGER_ATTEMPT_OUT_OF_ORDER for an
    /// attempt below the open one, and LEDGER_DUPLICATE_ATTEMPT for a snapshot
    /// that does not extend the open attempt.
    pub fn observe(
        &mut self,
        attempt: u32,
        evidence: AttemptEvidence,
        observations: Vec<StepObservation>,
    ) -> Result<(), RecoveryRefusal> {
        let Some(previous) = self.records.last_mut() else {
            if attempt != 1 {
                return Err(refusal(
                    RefusalCode::LedgerAttemptNumbering,
                    "the first attempt is attempt 1",
                ));
            }
            if observations.len() != 1 {
                return Err(refusal(
                    RefusalCode::LedgerDuplicateAttempt,
                    "the first snapshot of an attempt observes exactly one step",
                ));
            }
            self.records.push(RecoveryRecord::new(1, observations, evidence)?);
            return Ok(());
        };
        if attempt < previous.attempt() {
            return Err(refusal(
                RefusalCode::LedgerAttemptOutOfOrder,
                "attempt numbers are recorded in ascending order",
            ));
        }
        if attempt == previous.attempt() {
            if observations.len() != previous.observations().len() + 1 {
                return Err(refusal(
                    RefusalCode::LedgerDuplicateAttempt,
                    "a step journal record extends the attempt by exactly one step",
                ));
            }
            let next = RecoveryRecord::new(attempt, observations, evidence)?;
            *previous = continue_attempt(previous, next)?;
            return Ok(());
        }
        if attempt != previous.attempt() + 1 {
            return Err(refusal(
                RefusalCode::LedgerAttemptNumbering,
                "attempt numbers run 1, 2, 3 without a gap",
            ));
        }
        let next = self.begin(&evidence)?;
        if next != attempt {
            return Err(refusal(
                RefusalCode::LedgerAttemptNumbering,
                "attempt numbers run 1, 2, 3 without a gap",
            ));
        }
        if observations.len() != 1 {
            return Err(refusal(
                RefusalCode::LedgerDuplicateAttempt,
                "the first snapshot of an attempt observes exactly one step",
            ));
        }
        self.records.push(RecoveryRecord::new(
            attempt,
            observations,
            evidence,
        )?);
        Ok(())
    }

    /// Record one attempt and return its attempt number.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_LIMIT when the series already holds three
    /// attempts, RECOVERY_NO_NEW_EVIDENCE when the evidence is identical to
    /// any earlier attempt, and every [RecoveryRecord::new] refusal for the
    /// observations. A refusal leaves the series unchanged, so it never spends
    /// the bounded budget.
    pub fn record(
        &mut self,
        evidence: AttemptEvidence,
        observations: Vec<StepObservation>,
    ) -> Result<u32, RecoveryRefusal> {
        if self.records.len() >= MAX_RECOVERY_ATTEMPTS as usize {
            return Err(refusal(
                RefusalCode::AttemptLimit,
                "a recovery series holds at most three attempts",
            ));
        }
        if self
            .records
            .iter()
            .any(|earlier| earlier.evidence().same_evidence(&evidence))
        {
            return Err(refusal(
                RefusalCode::NoNewEvidence,
                "a repair attempt must present new evidence",
            ));
        }
        let attempt = self.records.len() as u32 + 1;
        let record = RecoveryRecord::new(attempt, observations, evidence)?;
        self.records.push(record);
        Ok(attempt)
    }

    /// Consume the series into a validated ledger.
    #[must_use]
    pub fn into_ledger(self) -> ValidatedLedger {
        ValidatedLedger { records: self.records }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AttemptEvidence, AttemptSeries, DeclaredInput, RecoveryRecord,
        StepObservation, ValidatedLedger,
    };
    use crate::recovery::{
        MAX_RECOVERY_LINE_BYTES, RecoveryCode, RecoveryRefusal, RecoveryStep,
        RefusalCode,
    };

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn input(path: &str, character: char) -> DeclaredInput {
        DeclaredInput::new(path, &digest(character)).expect("valid input")
    }

    fn evidence(probe: char) -> AttemptEvidence {
        AttemptEvidence::new(
            &digest('a'),
            vec![input("src/lib.rs", 'b')],
            "cargo-vendored/1",
            &digest('c'),
            &digest(probe),
        )
        .expect("valid evidence")
    }

    fn passed(step: RecoveryStep) -> StepObservation {
        StepObservation::passed(step)
    }

    fn failed(step: RecoveryStep, code: RecoveryCode) -> StepObservation {
        StepObservation::failed(step, code)
    }

    fn build_failure_line(attempt: u32, probe: char) -> String {
        RecoveryRecord::new(
            attempt,
            vec![
                passed(RecoveryStep::Verify),
                failed(RecoveryStep::Build, RecoveryCode::BuildExitNonzero),
            ],
            evidence(probe),
        )
        .expect("valid record")
        .to_line()
    }

    #[test]
    fn a_build_failure_selects_build_and_its_code() {
        let line = build_failure_line(1, 'd');
        let ledger =
            ValidatedLedger::parse(&[line.as_str()]).expect("valid ledger");
        let failure = ledger.first_failure().expect("a failure is recorded");
        assert_eq!(failure.attempt(), 1);
        assert_eq!(failure.step(), RecoveryStep::Build);
        assert_eq!(failure.code(), RecoveryCode::BuildExitNonzero);
        assert_eq!(failure.code().as_str(), "BUILD_EXIT_NONZERO");
        assert_eq!(ledger.attempts(), 1);
    }

    #[test]
    fn the_first_failure_stays_selected_after_a_repair_passes() {
        let first = build_failure_line(1, 'd');
        let second = RecoveryRecord::new(
            2,
            RecoveryStep::ALL.iter().copied().map(passed).collect(),
            evidence('e'),
        )
        .expect("valid record")
        .to_line();
        let ledger =
            ValidatedLedger::parse(&[first.as_str(), second.as_str()])
                .expect("valid ledger");
        let failure = ledger.first_failure().expect("first failure");
        assert_eq!(failure.attempt(), 1);
        assert_eq!(failure.step(), RecoveryStep::Build);
        assert_eq!(ledger.report_attempt().attempt(), 1);
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let mut value: serde_json::Value =
            serde_json::from_str(&build_failure_line(1, 'd')).expect("json");
        value["extra"] = serde_json::Value::from(true);
        let refusal = RecoveryRecord::from_line(&value.to_string())
            .expect_err("unknown field");
        assert_eq!(refusal.code(), RefusalCode::LedgerUnknownField);
        assert_eq!(refusal.code_str(), "LEDGER_UNKNOWN_FIELD");
    }

    #[test]
    fn a_malformed_line_is_refused() {
        for line in [
            "",
            "not json",
            "[]",
            r#"{"attempt":1}"#,
            r#"{"attempt":"one","evidence":{},"observations":[]}"#,
        ] {
            let refusal =
                RecoveryRecord::from_line(line).expect_err("malformed line");
            assert!(
                matches!(
                    refusal.code(),
                    RefusalCode::LedgerLineMalformed
                        | RefusalCode::LedgerMissingField
                ),
                "{line}: {refusal:?}"
            );
        }
    }

    #[test]
    fn a_line_over_one_kib_is_refused() {
        let line = "x".repeat(MAX_RECOVERY_LINE_BYTES + 1);
        let refusal = RecoveryRecord::from_line(&line).expect_err("too long");
        assert_eq!(refusal.code(), RefusalCode::LedgerLineTooLong);
    }

    #[test]
    fn a_duplicate_attempt_is_refused() {
        let line = build_failure_line(1, 'd');
        let refusal = ValidatedLedger::parse(&[line.as_str(), line.as_str()])
            .expect_err("duplicate");
        assert_eq!(refusal.code(), RefusalCode::LedgerDuplicateAttempt);
    }

    #[test]
    fn gapped_and_misnumbered_attempts_are_refused() {
        let first = build_failure_line(1, 'd');
        let second = build_failure_line(2, 'e');
        let third = build_failure_line(3, 'f');
        let refusal =
            ValidatedLedger::parse(&[first.as_str(), third.as_str()])
                .expect_err("gap");
        assert_eq!(refusal.code(), RefusalCode::LedgerAttemptNumbering);

        let refusal =
            ValidatedLedger::parse(&[second.as_str(), first.as_str()])
                .expect_err("the first attempt is attempt 2");
        assert_eq!(refusal.code(), RefusalCode::LedgerAttemptNumbering);

        let replay = build_failure_line(2, 'a');
        let refusal = ValidatedLedger::parse(&[
            first.as_str(),
            second.as_str(),
            third.as_str(),
            replay.as_str(),
        ])
        .expect_err("attempt 2 after attempt 3");
        assert_eq!(refusal.code(), RefusalCode::LedgerAttemptOutOfOrder);
    }

    #[test]
    fn a_fourth_attempt_is_refused_with_the_attempt_limit() {
        // Three attempts are constructible; a fourth record cannot be built
        // through the validated constructor at all, so the fixture writes one
        // the way a malformed producer would: it copies attempt 3 and renames
        // it (with fresh evidence, so only the bound can refuse it).
        let first = build_failure_line(1, 'd');
        let second = build_failure_line(2, 'e');
        let third = build_failure_line(3, 'f');
        let fourth = third
            .replace("\"attempt\":3", "\"attempt\":4")
            .replace(&digest('f'), &digest('a'));
        let borrows =
            [first.as_str(), second.as_str(), third.as_str(), fourth.as_str()];
        let refusal =
            ValidatedLedger::parse(&borrows).expect_err("fourth attempt");
        assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_LIMIT");
        assert_eq!(
            RecoveryRecord::new(
                4,
                vec![passed(RecoveryStep::Verify)],
                evidence('b'),
            )
            .expect_err("bound")
            .code(),
            RefusalCode::AttemptLimit
        );
        assert!(
            ValidatedLedger::parse(&borrows[..3]).is_ok(),
            "three attempts are allowed"
        );
    }

    #[test]
    fn a_second_attempt_with_identical_evidence_spends_no_budget() {
        let mut series = AttemptSeries::new();
        let observation = vec![failed(
            RecoveryStep::Verify,
            RecoveryCode::KnownGoodRestoreFailed,
        )];
        assert_eq!(
            series
                .record(evidence('d'), observation.clone())
                .expect("attempt 1"),
            1
        );
        let refusal = series
            .record(evidence('d'), observation)
            .expect_err("same evidence");
        assert_eq!(refusal.code(), RefusalCode::NoNewEvidence);
        assert_eq!(refusal.code_str(), "RECOVERY_NO_NEW_EVIDENCE");
        assert_eq!(series.len(), 1, "the refusal spends no budget");
        assert_eq!(
            series
                .record(evidence('e'), vec![passed(RecoveryStep::Verify)])
                .expect("new evidence is accepted"),
            2,
            "the next attempt is attempt 2, not attempt 3"
        );
    }

    #[test]
    fn evidence_repeated_later_in_the_series_is_refused() {
        let first = build_failure_line(1, 'd');
        let second = build_failure_line(2, 'e');
        let replay = build_failure_line(3, 'd');
        let lines = [first.as_str(), second.as_str(), replay.as_str()];
        let refusal = ValidatedLedger::parse(&lines)
            .expect_err("attempt 3 repeats attempt 1");
        assert_eq!(refusal.code(), RefusalCode::NoNewEvidence);

        let mut series = AttemptSeries::new();
        series
            .record(evidence('d'), vec![passed(RecoveryStep::Verify)])
            .expect("attempt 1");
        series
            .record(evidence('e'), vec![passed(RecoveryStep::Verify)])
            .expect("attempt 2");
        let refusal = series
            .record(evidence('d'), vec![passed(RecoveryStep::Verify)])
            .expect_err("attempt 3 repeats attempt 1");
        assert_eq!(refusal.code(), RefusalCode::NoNewEvidence);
        assert_eq!(series.len(), 2, "the refusal spends no budget");
    }

    #[test]
    fn a_recipe_identity_is_a_relative_identifier() {
        for recipe in ["/etc/passwd", "a//b", "a/../b", "cargo-vendored/"] {
            let refusal = AttemptEvidence::new(
                &digest('a'),
                vec![input("src/lib.rs", 'b')],
                recipe,
                &digest('c'),
                &digest('d'),
            )
            .expect_err("not a relative recipe");
            assert_eq!(
                refusal.code(),
                RefusalCode::LedgerFieldBounds,
                "{recipe}"
            );
        }
        assert!(
            AttemptEvidence::new(
                &digest('a'),
                vec![input("src/lib.rs", 'b')],
                "cargo-vendored/1+x",
                &digest('c'),
                &digest('d'),
            )
            .is_ok(),
            "a normal recipe identity is accepted"
        );
    }

    #[test]
    fn the_attempt_bound_refuses_the_fourth_and_keeps_the_series() {
        let mut series = AttemptSeries::new();
        for probe in ['d', 'e', 'f'] {
            series
                .record(evidence(probe), vec![passed(RecoveryStep::Verify)])
                .expect("within the bound");
        }
        let refusal = series
            .record(evidence('a'), vec![passed(RecoveryStep::Verify)])
            .expect_err("bound");
        assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        assert_eq!(series.len(), 3);
    }

    #[test]
    fn observations_must_follow_the_step_order() {
        let refusal = RecoveryRecord::new(
            1,
            vec![passed(RecoveryStep::Build)],
            evidence('d'),
        )
        .expect_err("build before verify");
        assert_eq!(refusal.code(), RefusalCode::LedgerStepOutOfOrder);

        let refusal = RecoveryRecord::new(
            1,
            vec![passed(RecoveryStep::Verify), passed(RecoveryStep::Verify)],
            evidence('d'),
        )
        .expect_err("repeated step");
        assert_eq!(refusal.code(), RefusalCode::LedgerDuplicateStep);
    }

    #[test]
    fn a_step_after_a_failure_is_refused() {
        let refusal = RecoveryRecord::new(
            1,
            vec![
                passed(RecoveryStep::Verify),
                failed(RecoveryStep::Build, RecoveryCode::BuildExitNonzero),
                passed(RecoveryStep::Test),
            ],
            evidence('d'),
        )
        .expect_err("a failure ends the attempt");
        assert_eq!(refusal.code(), RefusalCode::LedgerStepAfterFailure);
    }

    #[test]
    fn an_attempt_records_at_least_one_step() {
        let refusal = RecoveryRecord::new(1, Vec::new(), evidence('d'))
            .expect_err("empty attempt");
        assert_eq!(refusal.code(), RefusalCode::LedgerEmptyAttempt);
    }

    #[test]
    fn a_declared_path_must_be_stage_relative() {
        for path in [
            "C:/stage/src/lib.rs",
            "/etc/passwd",
            "\\\\server\\share\\x",
            "../escape.rs",
            "src\\lib.rs",
            "src/li: b.rs",
            "src/li|b.rs",
            "src/li\u{60}b.rs",
        ] {
            let refusal = DeclaredInput::new(path, &digest('b'))
                .expect_err("not stage-relative");
            assert_eq!(
                refusal.code(),
                RefusalCode::LedgerPathNotRelative,
                "{path}"
            );
        }
    }

    #[test]
    fn a_declared_value_must_not_carry_an_environment_reference() {
        for path in ["$HOME/x.rs", "%TEMP%/x.rs"] {
            assert_eq!(
                DeclaredInput::new(path, &digest('b'))
                    .expect_err("environment")
                    .code(),
                RefusalCode::LedgerEnvironmentValue,
                "{path}"
            );
        }
        for recipe in ["$CARGO_HOME/1", "%BUILD%/1"] {
            assert_eq!(
                AttemptEvidence::new(
                    &digest('a'),
                    vec![input("src/lib.rs", 'b')],
                    recipe,
                    &digest('c'),
                    &digest('d'),
                )
                .expect_err("environment")
                .code(),
                RefusalCode::LedgerEnvironmentValue,
                "{recipe}"
            );
        }
    }

    #[test]
    fn digests_must_be_lowercase_hex() {
        assert_eq!(
            DeclaredInput::new("src/lib.rs", &"A".repeat(64))
                .expect_err("uppercase hex")
                .code(),
            RefusalCode::LedgerFieldBounds
        );
        assert_eq!(
            DeclaredInput::new("src/lib.rs", "abc")
                .expect_err("short digest")
                .code(),
            RefusalCode::LedgerFieldBounds
        );
    }

    #[test]
    fn every_evidence_dimension_alone_counts_as_new_evidence() {
        let base = evidence('d');
        assert!(base.same_evidence(&evidence('d')));
        let changed_manifest = AttemptEvidence::new(
            &digest('b'),
            base.inputs().to_vec(),
            base.recipe(),
            base.known_good_digest(),
            base.probe_digest(),
        )
        .expect("valid");
        assert!(!base.same_evidence(&changed_manifest));
        let changed_inputs = AttemptEvidence::new(
            base.stage_manifest_digest(),
            vec![input("src/main.rs", 'b')],
            base.recipe(),
            base.known_good_digest(),
            base.probe_digest(),
        )
        .expect("valid");
        assert!(!base.same_evidence(&changed_inputs));
        let changed_recipe = AttemptEvidence::new(
            base.stage_manifest_digest(),
            base.inputs().to_vec(),
            "cargo-vendored/2",
            base.known_good_digest(),
            base.probe_digest(),
        )
        .expect("valid");
        assert!(!base.same_evidence(&changed_recipe));
        let changed_known_good = AttemptEvidence::new(
            base.stage_manifest_digest(),
            base.inputs().to_vec(),
            base.recipe(),
            &digest('e'),
            base.probe_digest(),
        )
        .expect("valid");
        assert!(!base.same_evidence(&changed_known_good));
        assert!(!base.same_evidence(&evidence('e')));
    }

    #[test]
    fn reordering_the_declared_inputs_is_not_new_evidence() {
        let forward = AttemptEvidence::new(
            &digest('a'),
            vec![input("src/a.rs", 'b'), input("src/b.rs", 'c')],
            "cargo-vendored/1",
            &digest('c'),
            &digest('d'),
        )
        .expect("valid evidence");
        let reversed = AttemptEvidence::new(
            &digest('a'),
            vec![input("src/b.rs", 'c'), input("src/a.rs", 'b')],
            "cargo-vendored/1",
            &digest('c'),
            &digest('d'),
        )
        .expect("valid evidence");
        assert!(forward.same_evidence(&reversed));
        let changed = AttemptEvidence::new(
            &digest('a'),
            vec![input("src/a.rs", 'b'), input("src/b.rs", 'e')],
            "cargo-vendored/1",
            &digest('c'),
            &digest('d'),
        )
        .expect("valid evidence");
        assert!(!forward.same_evidence(&changed));
    }

    #[test]
    fn a_record_round_trips_through_its_line() {
        let record = RecoveryRecord::new(
            1,
            vec![
                passed(RecoveryStep::Verify),
                passed(RecoveryStep::Build),
                failed(RecoveryStep::Test, RecoveryCode::TestExitNonzero),
            ],
            evidence('d'),
        )
        .expect("valid record");
        let line = record.to_line();
        let parsed = RecoveryRecord::from_line(&line).expect("parsed");
        assert_eq!(parsed, record);
        assert_eq!(parsed.to_line(), line, "the encoding is canonical");
    }

    #[test]
    fn an_attempt_number_starts_at_one() {
        assert_eq!(
            RecoveryRecord::new(
                0,
                vec![passed(RecoveryStep::Verify)],
                evidence('d')
            )
            .expect_err("zero")
            .code(),
            RefusalCode::LedgerFieldBounds
        );
    }

    #[test]
    fn the_ledger_bounds_are_enforced() {
        let empty: Vec<&str> = Vec::new();
        assert_eq!(
            ValidatedLedger::parse(&empty).expect_err("empty").code(),
            RefusalCode::LedgerEmpty
        );
        let too_many = vec![""; 65];
        assert_eq!(
            ValidatedLedger::parse(&too_many).expect_err("count").code(),
            RefusalCode::LedgerRecordLimit
        );
    }

    #[test]
    fn the_guard_codes_spell_the_recovery_codes() {
        assert_eq!(
            RefusalCode::NoNewEvidence.as_str(),
            RecoveryCode::RecoveryNoNewEvidence.as_str()
        );
        assert_eq!(
            RefusalCode::AttemptLimit.as_str(),
            RecoveryCode::RecoveryAttemptLimit.as_str()
        );
    }

    #[test]
    fn a_refusal_displays_its_code_and_detail() {
        let refusal: RecoveryRefusal =
            RecoveryRefusal::new(RefusalCode::NoNewEvidence, "detail");
        assert_eq!(refusal.code_str(), "RECOVERY_NO_NEW_EVIDENCE");
        assert_eq!(refusal.detail(), "detail");
        assert_eq!(refusal.to_string(), "RECOVERY_NO_NEW_EVIDENCE (detail)");
    }

    fn journal_line(
        attempt: u32,
        probe: char,
        observations: Vec<StepObservation>,
    ) -> String {
        RecoveryRecord::new(attempt, observations, evidence(probe))
            .expect("valid journal record")
            .to_line()
    }

    #[test]
    fn a_step_journal_decodes_to_one_attempt() {
        let observations = [
            passed(RecoveryStep::Verify),
            passed(RecoveryStep::Build),
            passed(RecoveryStep::Test),
            passed(RecoveryStep::Launch),
        ];
        let lines: Vec<String> = (1..=observations.len())
            .map(|length| {
                journal_line(1, 'd', observations[..length].to_vec())
            })
            .collect();
        let borrows: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ValidatedLedger::parse(&borrows).expect("journal");
        assert_eq!(ledger.attempts(), 1, "four snapshots are one attempt");
        assert_eq!(ledger.records()[0].observations().len(), 4);
        assert!(ledger.records()[0].is_complete_pass());
        assert_eq!(ledger.report_attempt().attempt(), 1);
    }

    #[test]
    fn a_journal_snapshot_that_repeats_a_step_is_refused() {
        let first = journal_line(1, 'd', vec![passed(RecoveryStep::Verify)]);
        let refusal =
            ValidatedLedger::parse(&[first.as_str(), first.as_str()])
                .expect_err("a repeated snapshot is not a new step");
        assert_eq!(refusal.code(), RefusalCode::LedgerDuplicateAttempt);
    }

    #[test]
    fn a_journal_continuation_carries_the_attempt_evidence() {
        let first = journal_line(1, 'd', vec![passed(RecoveryStep::Verify)]);
        let changed = journal_line(
            1,
            'e',
            vec![passed(RecoveryStep::Verify), passed(RecoveryStep::Build)],
        );
        let refusal =
            ValidatedLedger::parse(&[first.as_str(), changed.as_str()])
                .expect_err("the evidence changed mid-attempt");
        assert_eq!(refusal.code(), RefusalCode::LedgerDuplicateAttempt);
    }

    #[test]
    fn the_series_opens_and_extends_one_attempt() {
        let mut series = AttemptSeries::new();
        assert_eq!(series.begin(&evidence('d')).expect("next"), 1);
        assert!(series.is_empty(), "the pre-flight writes nothing");
        series
            .observe(1, evidence('d'), vec![passed(RecoveryStep::Verify)])
            .expect("the attempt opens");
        series
            .observe(
                1,
                evidence('d'),
                vec![
                    passed(RecoveryStep::Verify),
                    passed(RecoveryStep::Build),
                ],
            )
            .expect("the attempt extends");
        assert_eq!(series.len(), 1);
        assert_eq!(series.records()[0].observations().len(), 2);
        let refusal = series
            .observe(1, evidence('d'), vec![passed(RecoveryStep::Verify)])
            .expect_err("a snapshot never shortens an attempt");
        assert_eq!(refusal.code(), RefusalCode::LedgerDuplicateAttempt);
        assert_eq!(
            series.begin(&evidence('d')).expect_err("same evidence").code(),
            RefusalCode::NoNewEvidence
        );
        assert_eq!(series.len(), 1, "a refusal spends no budget");
    }

    #[test]
    fn the_series_opens_the_next_attempt_with_new_evidence() {
        let mut series = AttemptSeries::new();
        series
            .observe(1, evidence('d'), vec![passed(RecoveryStep::Verify)])
            .expect("attempt 1");
        assert_eq!(series.begin(&evidence('e')).expect("next"), 2);
        series
            .observe(2, evidence('e'), vec![passed(RecoveryStep::Verify)])
            .expect("attempt 2");
        assert_eq!(series.len(), 2);
        assert_eq!(
            series.begin(&evidence('d')).expect_err("replay").code(),
            RefusalCode::NoNewEvidence
        );
    }

    #[test]
    fn the_series_attempt_limit_is_the_s1_bound() {
        let mut series = AttemptSeries::new();
        for probe in ['d', 'e', 'f'] {
            let attempt = series.begin(&evidence(probe)).expect("within");
            series
                .observe(
                    attempt,
                    evidence(probe),
                    vec![failed(
                        RecoveryStep::Verify,
                        RecoveryCode::KnownGoodRestoreFailed,
                    )],
                )
                .expect("recorded");
        }
        let refusal =
            series.begin(&evidence('a')).expect_err("the fourth attempt");
        assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_LIMIT");
    }
}
