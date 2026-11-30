//! The recovery attempt plan: the one document the parent hands the child.
//!
//! The parent validates the stage, computes the attempt number, applies the
//! new-evidence and attempt-bound rules, and writes this document under the
//! stage. The child receives the plan path and nothing else: no conversation,
//! no provider route, no credentials, no parent approval ledger, and no
//! configuration path.
//!
//! Every path in the document is stage-relative and every identity is a
//! validated token or a SHA-256 digest, so the plan can be parsed, rendered,
//! and refused without a host path. The plan carries the five evidence
//! dimensions the new-evidence rule compares, the declared build identity, the
//! attempt number and bound, and the two attempt-scoped module approvals (the
//! staged known-good artifact and the candidate the build must produce).
//!
//! The child depth is part of the plan, and it is the recursion guard: a child
//! plan says it was spawned by the parent (depth 1), and a plan that says it
//! was spawned by a child is refused with RECOVERY_NO_RECURSION. The parent is
//! the only writer and always writes depth 1.

use serde_json::{Map, Value};

use super::ledger::{AttemptEvidence, DeclaredInput};
use super::{
    MAX_RECOVERY_ATTEMPTS, MAX_RECOVERY_INPUTS, MAX_RECOVERY_PATH_BYTES,
    RECOVERY_DIGEST_BYTES, RecoveryRefusal, RefusalCode,
};

/// The plan document schema version this build writes and reads.
pub const ATTEMPT_PLAN_SCHEMA_VERSION: u64 = 1;

/// The plan file name under a stage directory.
pub const ATTEMPT_PLAN_FILE: &str = "attempt-plan.json";

/// Maximum bytes of one plan document.
pub const MAX_ATTEMPT_PLAN_BYTES: usize = 64 * 1024;

/// Maximum bytes of one approval identifier or ABI.
pub const MAX_APPROVAL_FIELD_BYTES: usize = 128;

/// Maximum bytes of one build output path.
pub const MAX_PLAN_OUTPUT_PATH_BYTES: usize = 256;

/// The depth of a plan the parent writes: the child was spawned by the parent.
pub const CHILD_DEPTH_PARENT: u64 = 1;

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::AttemptPlanInvalid, detail)
}

/// True for a 64-character lowercase hexadecimal SHA-256 digest.
fn is_digest(value: &str) -> bool {
    value.len() == RECOVERY_DIGEST_BYTES
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validate one stage-relative plan path.
///
/// The rules are the ledger's declared-input rules: forward slashes, no drive
/// prefix, no parent traversal, no environment reference, no control
/// character, and no Markdown table or code-span delimiter.
fn validate_plan_path(
    path: &str,
    detail: &'static str,
) -> Result<(), RecoveryRefusal> {
    if path.is_empty()
        || path.len() > MAX_RECOVERY_PATH_BYTES
        || path.chars().any(char::is_control)
        || path.contains('$')
        || path.contains('%')
        || path.contains(':')
        || path.contains('\\')
        || path.contains('|')
        || path.contains('\u{60}')
        || crate::workspace::path::validate_relative_path(path).is_err()
    {
        return Err(invalid(detail));
    }
    Ok(())
}

/// Validate one approval identifier, ABI, toolchain, or target token.
fn validate_token(
    value: &str,
    detail: &'static str,
) -> Result<(), RecoveryRefusal> {
    if value.is_empty()
        || value.len() > MAX_APPROVAL_FIELD_BYTES
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'.' | b'+' | b':' | b'@')
        })
    {
        return Err(invalid(detail));
    }
    Ok(())
}

/// One attempt-scoped module approval: the exact identity the child may load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleApproval {
    id: String,
    abi: String,
    digest: String,
}

impl ModuleApproval {
    /// Validate and construct one attempt-scoped approval.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_PLAN_INVALID for an empty or oversize
    /// identifier or ABI, a character outside the identifier set, or a digest
    /// that is not 64 lowercase hex characters.
    pub fn new(
        id: &str,
        abi: &str,
        digest: &str,
    ) -> Result<Self, RecoveryRefusal> {
        validate_token(id, "an approval module id is a bounded token")?;
        validate_token(abi, "an approval module ABI is a bounded token")?;
        if !is_digest(digest) {
            return Err(invalid(
                "an approval digest is 64 lowercase hex characters",
            ));
        }
        Ok(Self {
            id: id.to_owned(),
            abi: abi.to_owned(),
            digest: digest.to_owned(),
        })
    }

    /// The approved module id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The approved module ABI.
    #[must_use]
    pub fn abi(&self) -> &str {
        &self.abi
    }

    /// The approved component digest.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether this approval names exactly the observed identity.
    #[must_use]
    pub fn matches(&self, id: &str, abi: &str, digest: &str) -> bool {
        self.id == id && self.abi == abi && self.digest == digest
    }

    fn to_value(&self) -> Value {
        Value::Object(Map::from_iter([
            ("abi".to_owned(), Value::from(self.abi.clone())),
            ("digest".to_owned(), Value::from(self.digest.clone())),
            ("id".to_owned(), Value::from(self.id.clone())),
        ]))
    }

    fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = value
            .as_object()
            .ok_or_else(|| invalid("an approval is a JSON object"))?;
        refuse_unknown_fields(object, &["abi", "digest", "id"])?;
        let id = expect_string(object, "id")?;
        let abi = expect_string(object, "abi")?;
        let digest = expect_string(object, "digest")?;
        Self::new(&id, &abi, &digest)
    }
}

/// The stage-relative sides of one plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSides {
    candidate: String,
    source: String,
    known_good: String,
    fixture: String,
}

impl PlanSides {
    /// Validate and construct the four stage-relative side paths.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_PLAN_INVALID for a path that is not a plain
    /// stage-relative path, and RECOVERY_ATTEMPT_PLAN_INVALID for two sides
    /// that are equal or nested in one another.
    pub fn new(
        candidate: &str,
        source: &str,
        known_good: &str,
        fixture: &str,
    ) -> Result<Self, RecoveryRefusal> {
        for path in [candidate, source, known_good, fixture] {
            validate_plan_path(path, "a plan side is stage-relative")?;
        }
        let sides = [candidate, source, known_good, fixture];
        for (index, left) in sides.iter().enumerate() {
            for right in &sides[index + 1..] {
                if left == right
                    || left.starts_with(&format!("{right}/"))
                    || right.starts_with(&format!("{left}/"))
                {
                    return Err(invalid(
                        "plan sides are distinct directories",
                    ));
                }
            }
        }
        Ok(Self {
            candidate: candidate.to_owned(),
            source: source.to_owned(),
            known_good: known_good.to_owned(),
            fixture: fixture.to_owned(),
        })
    }

    /// The stage-relative candidate side.
    #[must_use]
    pub fn candidate(&self) -> &str {
        &self.candidate
    }

    /// The stage-relative crate source side.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The stage-relative known-good side.
    #[must_use]
    pub fn known_good(&self) -> &str {
        &self.known_good
    }

    /// The stage-relative fixture path the attempt invokes the guest on.
    #[must_use]
    pub fn fixture(&self) -> &str {
        &self.fixture
    }

    fn to_value(&self) -> Value {
        Value::Object(Map::from_iter([
            ("candidate".to_owned(), Value::from(self.candidate.clone())),
            ("fixture".to_owned(), Value::from(self.fixture.clone())),
            ("knownGood".to_owned(), Value::from(self.known_good.clone())),
            ("source".to_owned(), Value::from(self.source.clone())),
        ]))
    }

    fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = value
            .as_object()
            .ok_or_else(|| invalid("the plan sides are a JSON object"))?;
        refuse_unknown_fields(
            object,
            &["candidate", "fixture", "knownGood", "source"],
        )?;
        Self::new(
            &expect_string(object, "candidate")?,
            &expect_string(object, "source")?,
            &expect_string(object, "knownGood")?,
            &expect_string(object, "fixture")?,
        )
    }
}

/// The declared build identity the candidate build must reproduce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanBuild {
    toolchain: String,
    target: String,
    inputs: Vec<DeclaredInput>,
    output_path: String,
    output_digest: String,
}

impl PlanBuild {
    /// Validate and construct the declared build identity.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_PLAN_INVALID for an invalid toolchain or
    /// target token, more than 64 inputs, a duplicate input path, an invalid
    /// input, a non-relative output path, a malformed output digest, or an
    /// output that is also one of its inputs.
    pub fn new(
        toolchain: &str,
        target: &str,
        inputs: Vec<DeclaredInput>,
        output_path: &str,
        output_digest: &str,
    ) -> Result<Self, RecoveryRefusal> {
        validate_token(toolchain, "a build toolchain is a bounded token")?;
        validate_token(target, "a build target is a bounded token")?;
        if inputs.len() > MAX_RECOVERY_INPUTS {
            return Err(invalid("a plan declares at most 64 build inputs"));
        }
        for (index, input) in inputs.iter().enumerate() {
            if inputs[..index]
                .iter()
                .any(|earlier| earlier.path() == input.path())
            {
                return Err(invalid("a plan declares an input path once"));
            }
        }
        if output_path.len() > MAX_PLAN_OUTPUT_PATH_BYTES {
            return Err(invalid("a build output path exceeds its byte bound"));
        }
        validate_plan_path(output_path, "a build output path is relative")?;
        if !is_digest(output_digest) {
            return Err(invalid(
                "a build output digest is 64 lowercase hex characters",
            ));
        }
        if inputs.iter().any(|input| input.path() == output_path) {
            return Err(invalid(
                "a build output is not also one of its inputs",
            ));
        }
        Ok(Self {
            toolchain: toolchain.to_owned(),
            target: target.to_owned(),
            inputs,
            output_path: output_path.to_owned(),
            output_digest: output_digest.to_owned(),
        })
    }

    /// The declared toolchain spelling.
    #[must_use]
    pub fn toolchain(&self) -> &str {
        &self.toolchain
    }

    /// The declared build target.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The declared inputs in declaration order.
    #[must_use]
    pub fn inputs(&self) -> &[DeclaredInput] {
        &self.inputs
    }

    /// The declared workspace-relative output path.
    #[must_use]
    pub fn output_path(&self) -> &str {
        &self.output_path
    }

    /// The declared output digest.
    #[must_use]
    pub fn output_digest(&self) -> &str {
        &self.output_digest
    }

    fn to_value(&self) -> Value {
        Value::Object(Map::from_iter([
            (
                "inputs".to_owned(),
                Value::Array(
                    self.inputs.iter().map(DeclaredInput::to_value).collect(),
                ),
            ),
            (
                "outputDigest".to_owned(),
                Value::from(self.output_digest.clone()),
            ),
            ("outputPath".to_owned(), Value::from(self.output_path.clone())),
            ("target".to_owned(), Value::from(self.target.clone())),
            ("toolchain".to_owned(), Value::from(self.toolchain.clone())),
        ]))
    }

    fn from_value(value: &Value) -> Result<Self, RecoveryRefusal> {
        let object = value
            .as_object()
            .ok_or_else(|| invalid("the plan build is a JSON object"))?;
        refuse_unknown_fields(
            object,
            &["inputs", "outputDigest", "outputPath", "target", "toolchain"],
        )?;
        let entries = object
            .get("inputs")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("the plan build inputs are an array"))?;
        let mut inputs = Vec::with_capacity(entries.len());
        for entry in entries {
            let entry = entry
                .as_object()
                .ok_or_else(|| invalid("a plan build input is an object"))?;
            refuse_unknown_fields(entry, &["digest", "path"])?;
            inputs.push(DeclaredInput::new(
                &expect_string(entry, "path")?,
                &expect_string(entry, "digest")?,
            )?);
        }
        Self::new(
            &expect_string(object, "toolchain")?,
            &expect_string(object, "target")?,
            inputs,
            &expect_string(object, "outputPath")?,
            &expect_string(object, "outputDigest")?,
        )
    }
}

/// The one document the parent hands the child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptPlan {
    schema_version: u64,
    child_depth: u64,
    attempt: u32,
    attempt_bound: u32,
    sides: PlanSides,
    evidence: AttemptEvidence,
    build: PlanBuild,
    known_good: ModuleApproval,
    candidate: ModuleApproval,
}

impl AttemptPlan {
    /// Validate and construct one plan.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_NO_RECURSION when the plan was not spawned by the
    /// parent (a child depth other than 1), RECOVERY_ATTEMPT_LIMIT when the
    /// attempt number is outside the three-attempt bound, and
    /// RECOVERY_ATTEMPT_PLAN_INVALID for a wrong schema version, a wrong
    /// attempt bound, or an inconsistent evidence and build declaration.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        child_depth: u64,
        attempt: u32,
        attempt_bound: u32,
        sides: PlanSides,
        evidence: AttemptEvidence,
        build: PlanBuild,
        known_good: ModuleApproval,
        candidate: ModuleApproval,
    ) -> Result<Self, RecoveryRefusal> {
        if child_depth != CHILD_DEPTH_PARENT {
            return Err(refusal(
                RefusalCode::NoRecursion,
                "a recovery child does not start another recovery child",
            ));
        }
        if attempt == 0 || attempt > MAX_RECOVERY_ATTEMPTS {
            return Err(refusal(
                RefusalCode::AttemptLimit,
                "a recovery series holds at most three attempts",
            ));
        }
        if attempt_bound != MAX_RECOVERY_ATTEMPTS {
            return Err(invalid("a plan carries the three-attempt bound"));
        }
        if evidence.recipe().is_empty() {
            return Err(invalid("a plan evidence names a recipe"));
        }
        let declared: Vec<(&str, &str)> = build
            .inputs()
            .iter()
            .map(|input| (input.path(), input.digest()))
            .collect();
        let evidence_inputs: Vec<(&str, &str)> = evidence
            .inputs()
            .iter()
            .map(|input| (input.path(), input.digest()))
            .collect();
        if declared != evidence_inputs {
            return Err(invalid(
                "the plan build declares exactly the evidence inputs",
            ));
        }
        Ok(Self {
            schema_version: ATTEMPT_PLAN_SCHEMA_VERSION,
            child_depth,
            attempt,
            attempt_bound,
            sides,
            evidence,
            build,
            known_good,
            candidate,
        })
    }

    /// The schema version this plan was read or written under.
    #[must_use]
    pub fn schema_version(&self) -> u64 {
        self.schema_version
    }

    /// The child depth the parent wrote (always 1 for an accepted plan).
    #[must_use]
    pub fn child_depth(&self) -> u64 {
        self.child_depth
    }

    /// The attempt number this plan opens.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The attempt bound of the series.
    #[must_use]
    pub fn attempt_bound(&self) -> u32 {
        self.attempt_bound
    }

    /// The stage-relative sides.
    #[must_use]
    pub fn sides(&self) -> &PlanSides {
        &self.sides
    }

    /// The evidence snapshot the attempt records.
    #[must_use]
    pub fn evidence(&self) -> &AttemptEvidence {
        &self.evidence
    }

    /// The declared build identity.
    #[must_use]
    pub fn build(&self) -> &PlanBuild {
        &self.build
    }

    /// The attempt-scoped known-good approval.
    #[must_use]
    pub fn known_good_approval(&self) -> &ModuleApproval {
        &self.known_good
    }

    /// The attempt-scoped candidate approval.
    #[must_use]
    pub fn candidate_approval(&self) -> &ModuleApproval {
        &self.candidate
    }

    /// Encode the plan as its canonical document, ending with one newline.
    #[must_use]
    pub fn to_document(&self) -> String {
        let value = Value::Object(Map::from_iter([
            ("attempt".to_owned(), Value::from(self.attempt)),
            ("attemptBound".to_owned(), Value::from(self.attempt_bound)),
            ("build".to_owned(), self.build.to_value()),
            ("candidate".to_owned(), self.candidate.to_value()),
            ("childDepth".to_owned(), Value::from(self.child_depth)),
            ("evidence".to_owned(), self.evidence.to_value()),
            ("knownGood".to_owned(), self.known_good.to_value()),
            ("schemaVersion".to_owned(), Value::from(self.schema_version)),
            ("sides".to_owned(), self.sides.to_value()),
        ]));
        let mut text = crate::identity::canonicalize_json(&value);
        text.push('\n');
        text
    }

    /// Parse and validate one plan document.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_PLAN_INVALID for text that is not one bounded
    /// canonical plan, RECOVERY_NO_RECURSION for a child depth other than 1,
    /// RECOVERY_ATTEMPT_LIMIT for an attempt number outside the bound, and the
    /// [AttemptPlan::new] refusals.
    pub fn parse(text: &str) -> Result<Self, RecoveryRefusal> {
        if text.len() > MAX_ATTEMPT_PLAN_BYTES {
            return Err(invalid("a plan document exceeds its byte bound"));
        }
        let value: Value = serde_json::from_str(text)
            .map_err(|_| invalid("the plan document is not valid JSON"))?;
        let object = value
            .as_object()
            .ok_or_else(|| invalid("the plan document is a JSON object"))?;
        refuse_unknown_fields(
            object,
            &[
                "attempt",
                "attemptBound",
                "build",
                "candidate",
                "childDepth",
                "evidence",
                "knownGood",
                "schemaVersion",
                "sides",
            ],
        )?;
        let schema_version = expect_u64(object, "schemaVersion")?;
        if schema_version != ATTEMPT_PLAN_SCHEMA_VERSION {
            return Err(invalid("the plan schema version is not supported"));
        }
        let child_depth = expect_u64(object, "childDepth")?;
        let attempt = expect_u32(object, "attempt")?;
        let attempt_bound = expect_u32(object, "attemptBound")?;
        let sides_value = object
            .get("sides")
            .ok_or_else(|| invalid("the plan sides are required"))?;
        let sides = PlanSides::from_value(sides_value)?;
        let evidence_value = object
            .get("evidence")
            .ok_or_else(|| invalid("the plan evidence is required"))?;
        let evidence = AttemptEvidence::from_value(evidence_value)?;
        let build_value = object
            .get("build")
            .ok_or_else(|| invalid("the plan build is required"))?;
        let build = PlanBuild::from_value(build_value)?;
        let known_good_value = object.get("knownGood").ok_or_else(|| {
            invalid("the plan known-good approval is required")
        })?;
        let known_good = ModuleApproval::from_value(known_good_value)?;
        let candidate_value = object.get("candidate").ok_or_else(|| {
            invalid("the plan candidate approval is required")
        })?;
        let candidate = ModuleApproval::from_value(candidate_value)?;
        Self::new(
            child_depth,
            attempt,
            attempt_bound,
            sides,
            evidence,
            build,
            known_good,
            candidate,
        )
    }
}

fn refuse_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), RecoveryRefusal> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(
                "the plan declares only the closed field set",
            ));
        }
    }
    Ok(())
}

fn expect_string(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<String, RecoveryRefusal> {
    match object.get(field) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(invalid("a plan field is the wrong JSON type")),
        None => Err(invalid("a plan field is required")),
    }
}

fn expect_u64(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<u64, RecoveryRefusal> {
    object
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("a plan number is required"))
}

fn expect_u32(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<u32, RecoveryRefusal> {
    let value = expect_u64(object, field)?;
    u32::try_from(value)
        .map_err(|_| invalid("a plan attempt number is a 32-bit integer"))
}

#[cfg(test)]
mod tests {
    use super::{
        ATTEMPT_PLAN_SCHEMA_VERSION, AttemptPlan, ModuleApproval, PlanBuild,
        PlanSides,
    };
    use crate::recovery::attempt::CHILD_DEPTH_PARENT;
    use crate::recovery::ledger::{AttemptEvidence, DeclaredInput};
    use crate::recovery::report::scan_unsafe_reference;
    use crate::recovery::{MAX_RECOVERY_ATTEMPTS, RefusalCode};

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn input(path: &str, character: char) -> DeclaredInput {
        DeclaredInput::new(path, &digest(character)).expect("valid input")
    }

    fn sides() -> PlanSides {
        PlanSides::new(
            "candidate",
            "source",
            "known-good",
            "fixture/outline-input.rs",
        )
        .expect("valid sides")
    }

    fn evidence() -> AttemptEvidence {
        AttemptEvidence::new(
            &digest('a'),
            vec![input("src/lib.rs", 'b')],
            "cargo-vendored/1",
            &digest('c'),
            &digest('d'),
        )
        .expect("valid evidence")
    }

    fn build() -> PlanBuild {
        PlanBuild::new(
            "1.97.1",
            "wasm32-wasip2",
            vec![input("src/lib.rs", 'b')],
            "plugins/rust-outline/rust-outline.component.wasm",
            &digest('e'),
        )
        .expect("valid build")
    }

    fn approval(character: char) -> ModuleApproval {
        ModuleApproval::new(
            "rust-outline",
            "siralos:rust-source-outline@0.1.0",
            &digest(character),
        )
        .expect("valid approval")
    }

    fn plan(child_depth: u64, attempt: u32) -> AttemptPlan {
        AttemptPlan::new(
            child_depth,
            attempt,
            MAX_RECOVERY_ATTEMPTS,
            sides(),
            evidence(),
            build(),
            approval('f'),
            approval('e'),
        )
        .expect("valid plan")
    }

    #[test]
    fn a_plan_round_trips_through_its_document() {
        let plan = plan(CHILD_DEPTH_PARENT, 1);
        let document = plan.to_document();
        assert!(document.ends_with('\n'), "the document ends with a newline");
        assert_eq!(plan.schema_version(), ATTEMPT_PLAN_SCHEMA_VERSION);
        let parsed = AttemptPlan::parse(&document).expect("parsed");
        assert_eq!(parsed, plan);
        assert_eq!(
            parsed.to_document(),
            document,
            "the encoding is canonical"
        );
        assert!(scan_unsafe_reference(&document).is_none(), "{document}");
        assert!(!document.contains('\\'), "{document}");
    }

    #[test]
    fn a_plan_spawned_by_a_child_is_refused_as_recursion() {
        let refusal = AttemptPlan::new(
            2,
            1,
            MAX_RECOVERY_ATTEMPTS,
            sides(),
            evidence(),
            build(),
            approval('f'),
            approval('e'),
        )
        .expect_err("a child plan");
        assert_eq!(refusal.code(), RefusalCode::NoRecursion);
        assert_eq!(refusal.code_str(), "RECOVERY_NO_RECURSION");
        let document = plan(CHILD_DEPTH_PARENT, 1)
            .to_document()
            .replace("\"childDepth\":1", "\"childDepth\":2");
        let refusal = AttemptPlan::parse(&document).expect_err("depth two");
        assert_eq!(refusal.code(), RefusalCode::NoRecursion);
    }

    #[test]
    fn an_attempt_outside_the_bound_is_refused() {
        for attempt in [0, MAX_RECOVERY_ATTEMPTS + 1] {
            let refusal = AttemptPlan::new(
                CHILD_DEPTH_PARENT,
                attempt,
                MAX_RECOVERY_ATTEMPTS,
                sides(),
                evidence(),
                build(),
                approval('f'),
                approval('e'),
            )
            .expect_err("outside the bound");
            assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        }
    }

    #[test]
    fn a_plan_field_outside_the_closed_set_is_refused() {
        let document = plan(CHILD_DEPTH_PARENT, 1).to_document().replace(
            "\"schemaVersion\":1",
            "\"schemaVersion\":1,\"extra\":true",
        );
        assert_eq!(
            AttemptPlan::parse(&document).expect_err("extra").code(),
            RefusalCode::AttemptPlanInvalid
        );
        let unsupported = plan(CHILD_DEPTH_PARENT, 1)
            .to_document()
            .replace("\"schemaVersion\":1", "\"schemaVersion\":2");
        assert_eq!(
            AttemptPlan::parse(&unsupported).expect_err("version").code(),
            RefusalCode::AttemptPlanInvalid
        );
    }

    #[test]
    fn a_plan_path_must_be_stage_relative_and_distinct() {
        for path in ["../x", "/etc/passwd", "C:/stage", "a\\b"] {
            assert_eq!(
                PlanSides::new("candidate", "source", "known-good", path)
                    .expect_err("not relative")
                    .code(),
                RefusalCode::AttemptPlanInvalid,
                "{path}"
            );
        }
        assert_eq!(
            PlanSides::new(
                "candidate",
                "candidate/source",
                "known-good",
                "fixture/x.rs"
            )
            .expect_err("nested")
            .code(),
            RefusalCode::AttemptPlanInvalid
        );
    }

    #[test]
    fn a_plan_build_declares_exactly_the_evidence_inputs() {
        let mismatched = AttemptPlan::new(
            CHILD_DEPTH_PARENT,
            1,
            MAX_RECOVERY_ATTEMPTS,
            sides(),
            evidence(),
            PlanBuild::new(
                "1.97.1",
                "wasm32-wasip2",
                vec![input("src/other.rs", 'b')],
                "plugins/rust-outline/rust-outline.component.wasm",
                &digest('e'),
            )
            .expect("valid build"),
            approval('f'),
            approval('e'),
        )
        .expect_err("the inputs disagree");
        assert_eq!(mismatched.code(), RefusalCode::AttemptPlanInvalid);
    }

    #[test]
    fn an_approval_is_a_bounded_identity_and_digest() {
        assert_eq!(
            ModuleApproval::new("", "abi", &digest('a'))
                .expect_err("empty id")
                .code(),
            RefusalCode::AttemptPlanInvalid
        );
        assert_eq!(
            ModuleApproval::new("id/../x", "abi", &digest('a'))
                .expect_err("path-shaped id")
                .code(),
            RefusalCode::AttemptPlanInvalid
        );
        assert_eq!(
            ModuleApproval::new("id", "abi", "abc")
                .expect_err("short digest")
                .code(),
            RefusalCode::AttemptPlanInvalid
        );
        assert!(approval('a').matches(
            "rust-outline",
            "siralos:rust-source-outline@0.1.0",
            &digest('a')
        ));
        assert!(!approval('a').matches("rust-outline", "other", &digest('a')));
    }
}
