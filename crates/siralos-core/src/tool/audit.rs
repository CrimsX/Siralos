//! Host-owned approval audit records (decision 183, slice a2).
//!
//! One bounded record per prepared approval decision and its terminal
//! execution status: the tool, the plan digest, the approval digest, the
//! task revision, the verdict (approved, denied, recheck-denied,
//! cancelled), and the terminal status the call produced.
//!
//! Records are closed values: fixed vocabularies, SHA-256 digests, and a
//! bounded tool name. They never carry environment values, credentials,
//! or absolute host paths. Core only builds the value; the adapter that
//! persists it owns the file under the trusted user state directory.

/// Maximum bytes of one audited tool name.
pub const MAX_AUDIT_TOOL_BYTES: usize = 64;

/// Maximum bytes of one audited terminal status.
pub const MAX_AUDIT_STATUS_BYTES: usize = 32;

/// Why one approval audit record could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAuditError {
    /// The tool name is empty or outside the allowed shape.
    InvalidTool,
    /// A digest is not 64 lowercase hexadecimal characters.
    InvalidDigest,
    /// The terminal status is empty or outside the allowed shape.
    InvalidStatus,
}

impl ApprovalAuditError {
    /// The exact externally observable reason.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidTool => "the audit tool name is malformed",
            Self::InvalidDigest => {
                "an audit digest is not 64 lowercase hexadecimal characters"
            }
            Self::InvalidStatus => "the audit terminal status is malformed",
        }
    }
}

impl std::fmt::Display for ApprovalAuditError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ApprovalAuditError {}

/// The closed decision vocabulary one record carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAuditVerdict {
    /// The reviewer approved and the call was executed.
    Approved,
    /// A Host gate denied the call before execution.
    Denied,
    /// The post-approval recheck refused the preparation.
    RecheckDenied,
    /// The call was cancelled before or after the decision.
    Cancelled,
}

impl ApprovalAuditVerdict {
    /// The stable wire text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::RecheckDenied => "recheck-denied",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One validated audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalAuditRecord {
    tool_name: String,
    plan_digest: Option<String>,
    approval_digest: String,
    task_revision: Option<u64>,
    verdict: ApprovalAuditVerdict,
    terminal_status: &'static str,
}

impl ApprovalAuditRecord {
    /// Build one validated record.
    ///
    /// The tool name is 1 to MAX_AUDIT_TOOL_BYTES bytes of ASCII letters,
    /// digits, dot, underscore, colon, or hyphen, so no record can
    /// smuggle a host path. Digests are the exact 64 lowercase
    /// hexadecimal characters the plan and approval identity produce.
    /// The terminal status is 1 to MAX_AUDIT_STATUS_BYTES bytes of
    /// lowercase letters, digits, or underscores.
    ///
    /// # Errors
    ///
    /// Returns the matching ApprovalAuditError for a malformed field.
    pub fn new(
        tool_name: &str,
        plan_digest: Option<&str>,
        approval_digest: &str,
        task_revision: Option<u64>,
        verdict: ApprovalAuditVerdict,
        terminal_status: &'static str,
    ) -> Result<Self, ApprovalAuditError> {
        if tool_name.is_empty()
            || tool_name.len() > MAX_AUDIT_TOOL_BYTES
            || !tool_name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || byte == b'.'
                    || byte == b'_'
                    || byte == b':'
                    || byte == b'-'
            })
        {
            return Err(ApprovalAuditError::InvalidTool);
        }
        if plan_digest.is_some_and(|digest| !is_digest(digest))
            || !is_digest(approval_digest)
        {
            return Err(ApprovalAuditError::InvalidDigest);
        }
        if terminal_status.is_empty()
            || terminal_status.len() > MAX_AUDIT_STATUS_BYTES
            || !terminal_status.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'_'
            })
        {
            return Err(ApprovalAuditError::InvalidStatus);
        }
        Ok(Self {
            tool_name: tool_name.to_owned(),
            plan_digest: plan_digest.map(str::to_owned),
            approval_digest: approval_digest.to_owned(),
            task_revision,
            verdict,
            terminal_status,
        })
    }

    /// The audited tool name.
    #[must_use]
    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    /// The command-plan digest, when the tool binds an execution plan.
    #[must_use]
    pub fn plan_digest(&self) -> Option<&str> {
        self.plan_digest.as_deref()
    }

    /// The prepared-action approval digest.
    #[must_use]
    pub fn approval_digest(&self) -> &str {
        &self.approval_digest
    }

    /// The task revision the approval bound, when the machine carried one.
    #[must_use]
    pub fn task_revision(&self) -> Option<u64> {
        self.task_revision
    }

    /// The decision verdict.
    #[must_use]
    pub fn verdict(&self) -> ApprovalAuditVerdict {
        self.verdict
    }

    /// The terminal status the call produced.
    #[must_use]
    pub fn terminal_status(&self) -> &'static str {
        self.terminal_status
    }
}

/// Whether one value is exactly 64 lowercase hexadecimal characters.
fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The Host-owned persistence port for approval audit records.
///
/// The implementation lives in an adapter and appends one bounded record
/// per decision and execution under the trusted user state directory.
/// Returning Err is mandatory rather than advisory: a write the Host
/// cannot report must never look recorded, and the application surfaces
/// the reason through its bounded failure ledger.
pub trait ApprovalAudit {
    /// Append one validated record.
    ///
    /// # Errors
    ///
    /// The bounded, host-safe reason the record was not written. It must
    /// carry no secret and no absolute host path.
    fn record(&self, record: &ApprovalAuditRecord) -> Result<(), String>;
}

#[cfg(test)]
mod tests {
    use super::{
        ApprovalAuditError, ApprovalAuditRecord, ApprovalAuditVerdict,
        is_digest,
    };

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn record() -> ApprovalAuditRecord {
        let plan = digest('a');
        let approval = digest('b');
        ApprovalAuditRecord::new(
            "bash",
            Some(&plan),
            &approval,
            Some(7),
            ApprovalAuditVerdict::Approved,
            "success",
        )
        .expect("valid record")
    }

    #[test]
    fn verdicts_are_the_closed_wire_vocabulary() {
        assert_eq!(ApprovalAuditVerdict::Approved.as_str(), "approved");
        assert_eq!(ApprovalAuditVerdict::Denied.as_str(), "denied");
        assert_eq!(
            ApprovalAuditVerdict::RecheckDenied.as_str(),
            "recheck-denied"
        );
        assert_eq!(ApprovalAuditVerdict::Cancelled.as_str(), "cancelled");
    }

    #[test]
    fn a_valid_record_carries_every_field() {
        let record = record();
        let plan = digest('a');
        assert_eq!(record.tool_name(), "bash");
        assert_eq!(record.plan_digest(), Some(plan.as_str()));
        assert_eq!(record.approval_digest(), digest('b'));
        assert_eq!(record.task_revision(), Some(7));
        assert_eq!(record.verdict(), ApprovalAuditVerdict::Approved);
        assert_eq!(record.terminal_status(), "success");
    }

    #[test]
    fn a_plan_digest_is_optional() {
        let approval = digest('c');
        let record = ApprovalAuditRecord::new(
            "write",
            None,
            &approval,
            None,
            ApprovalAuditVerdict::Denied,
            "denied",
        )
        .expect("valid record");
        assert_eq!(record.plan_digest(), None);
        assert_eq!(record.task_revision(), None);
    }

    #[test]
    fn malformed_fields_are_rejected() {
        let plan = digest('a');
        let approval = digest('b');
        let short = "a".repeat(63);
        let upper = "A".repeat(64);
        let cases = [
            (
                ApprovalAuditRecord::new(
                    "",
                    None,
                    &approval,
                    None,
                    ApprovalAuditVerdict::Denied,
                    "denied",
                ),
                ApprovalAuditError::InvalidTool,
            ),
            (
                ApprovalAuditRecord::new(
                    "bad/tool",
                    None,
                    &approval,
                    None,
                    ApprovalAuditVerdict::Denied,
                    "denied",
                ),
                ApprovalAuditError::InvalidTool,
            ),
            (
                ApprovalAuditRecord::new(
                    "bash",
                    None,
                    &upper,
                    None,
                    ApprovalAuditVerdict::Denied,
                    "denied",
                ),
                ApprovalAuditError::InvalidDigest,
            ),
            (
                ApprovalAuditRecord::new(
                    "bash",
                    Some(&short),
                    &plan,
                    None,
                    ApprovalAuditVerdict::Denied,
                    "denied",
                ),
                ApprovalAuditError::InvalidDigest,
            ),
            (
                ApprovalAuditRecord::new(
                    "bash",
                    None,
                    &approval,
                    None,
                    ApprovalAuditVerdict::Denied,
                    "DENIED",
                ),
                ApprovalAuditError::InvalidStatus,
            ),
        ];
        for (record, expected) in cases {
            assert_eq!(record.err(), Some(expected));
        }
        assert_eq!(
            ApprovalAuditError::InvalidTool.to_string(),
            "the audit tool name is malformed"
        );
    }

    #[test]
    fn digest_shape_is_exact() {
        assert!(is_digest(&digest('0')));
        assert!(is_digest(&digest('f')));
        assert!(!is_digest(&digest('F')));
        assert!(!is_digest("a"));
        assert!(!is_digest(&"g".repeat(64)));
    }
}
