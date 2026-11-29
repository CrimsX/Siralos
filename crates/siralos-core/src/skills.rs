//! The Skill seam (Stage 5.6, decision 52): reusable declarative
//! guidance for model reasoning per ADR 0036 §22.
//!
//! A Skill has **no authority** — it cannot grant filesystem access,
//! network access, process execution, credentials, or host mutation
//! ("Skill != Capability"). Resolution binds digest-bound references to
//! declared catalog entries only; the evidence digest literally binds
//! `authority = none`. Skills are opt-in: absent selection binds
//! nothing. Resolution is deterministic and order-independent.

use std::collections::{BTreeMap, BTreeSet};

use crate::identity::{CanonicalValue, compute_artifact_digest};

/// Maximum number of skills in one catalog.
pub const MAX_SKILL_CATALOG: usize = 32;
/// Maximum skill name length in UTF-8 bytes.
pub(crate) const MAX_SKILL_NAME_BYTES: usize = 64;
/// Maximum skill content length in UTF-8 bytes.
pub const MAX_SKILL_CONTENT_BYTES: usize = 64 * 1024;

/// A typed validation failure for malformed skill input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillValidationError {
    /// Deterministic, human-readable reason.
    pub message: String,
}

fn failure(message: impl Into<String>) -> SkillValidationError {
    SkillValidationError { message: message.into() }
}

/// One declarative skill: a bounded name plus guidance content,
/// bound by a content digest over the artifact-digest primitive.
///
/// The fields are private: the digest is the binding between name and
/// content, and public mutable fields would let a caller change either side
/// without invalidating it.
#[derive(Clone, PartialEq, Eq)]
pub struct SkillDefinition {
    name: String,
    content: String,
    digest: String,
}

impl std::fmt::Debug for SkillDefinition {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("SkillDefinition")
            .field("name", &"[CONFIGURED]")
            .field("content", &"[OMITTED]")
            .field("digest", &self.digest)
            .finish()
    }
}

impl SkillDefinition {
    /// The validated skill name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The validated guidance content.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    /// The content digest binding name and content.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Validate and digest-bind one skill definition.
    ///
    /// # Errors
    ///
    /// Returns [`SkillValidationError`] for empty/oversized names,
    /// empty/oversized content, NUL bytes, or digest-primitive failure.
    pub fn new(
        name: &str,
        content: &str,
    ) -> Result<Self, SkillValidationError> {
        if name.is_empty() || name.len() > MAX_SKILL_NAME_BYTES {
            return Err(failure(format!(
                "A skill name must be 1..={MAX_SKILL_NAME_BYTES} bytes."
            )));
        }
        if name.contains('\0') {
            return Err(failure(
                "A skill name must not contain NUL.".to_owned(),
            ));
        }
        if content.is_empty() || content.len() > MAX_SKILL_CONTENT_BYTES {
            return Err(failure(format!(
                "Skill content must be 1..={MAX_SKILL_CONTENT_BYTES} bytes."
            )));
        }
        if content.chars().any(|character| {
            character.is_control() && !matches!(character, '\n' | '\r' | '\t')
        }) {
            return Err(failure(
                "Skill content contains a disallowed control character."
                    .to_owned(),
            ));
        }
        let payload = CanonicalValue::Object(BTreeMap::from([
            ("content".to_owned(), CanonicalValue::Str(content.to_owned())),
            ("name".to_owned(), CanonicalValue::Str(name.to_owned())),
        ]));
        let digest = compute_artifact_digest("SkillDefinition", 1, &payload)
            .map_err(|error| failure(error.message))?
            .value;
        Ok(Self { name: name.to_owned(), content: content.to_owned(), digest })
    }
}

/// The bounded, deterministically ordered declared skill set.
///
/// The entries are private so that the digest binding validated in
/// [`SkillCatalog::new`] cannot be broken by a later caller mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCatalog {
    skills: Vec<SkillDefinition>,
}

impl SkillCatalog {
    /// The validated entries, sorted by name.
    #[must_use]
    pub fn skills(&self) -> &[SkillDefinition] {
        &self.skills
    }

    /// Validate and build a catalog; order-independent (sorted).
    ///
    /// # Errors
    ///
    /// Returns [`SkillValidationError`] for count overflow, duplicate
    /// names, or invalid definitions.
    pub fn new(
        skills: Vec<SkillDefinition>,
    ) -> Result<Self, SkillValidationError> {
        if skills.len() > MAX_SKILL_CATALOG {
            return Err(failure(format!(
                "The skill catalog exceeds the {MAX_SKILL_CATALOG}-skill bound."
            )));
        }
        let mut seen = BTreeSet::new();
        let mut normalized = Vec::with_capacity(skills.len());
        for skill in &skills {
            if skill.name.is_empty()
                || skill.name.chars().any(char::is_control)
                || !seen.insert(skill.name.as_str())
            {
                return Err(failure(
                    "The skill catalog declares an invalid or duplicate name."
                        .to_owned(),
                ));
            }
            let checked = SkillDefinition::new(&skill.name, &skill.content)?;
            if checked.digest != skill.digest {
                return Err(failure(
                    "The skill catalog contains an unbound skill definition."
                        .to_owned(),
                ));
            }
            normalized.push(checked);
        }
        let mut sorted = normalized;
        sorted.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(Self { skills: sorted })
    }

    /// Look up one skill by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SkillDefinition> {
        self.skills.iter().find(|skill| skill.name == name)
    }
}

/// One digest-bound reference handed to the model: guidance identity
/// only, never capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillReference {
    /// The bound content digest.
    pub digest: String,
    /// The skill name.
    pub name: String,
}

/// The result of applying an opt-in selection to the declared catalog:
/// `bound` is a subset of the catalog (intersection), `unknown` names
/// selections the workspace does not declare (diagnostics only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillResolution {
    /// Sorted references that bind.
    pub bound: Vec<SkillReference>,
    /// Sorted selected names outside the catalog.
    pub unknown: Vec<String>,
}

impl SkillResolution {
    /// Typed disposition: `none` or `bound`.
    pub fn disposition(&self) -> &'static str {
        if self.bound.is_empty() { "none" } else { "bound" }
    }
}

/// The declared-name half of a selection resolution: every requested name, the
/// subset the declared set contains, and the subset it does not. No digest is
/// bound here, so a caller that only advertises names (the ordinary session
/// skill catalog) never reads a skill body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillNameSelection {
    /// Sorted, deduplicated requested names.
    pub selected: Vec<String>,
    /// The requested names the declared set contains, sorted.
    pub declared: Vec<String>,
    /// The requested names the declared set does not contain, sorted.
    pub unknown: Vec<String>,
}

/// Resolve an opt-in selection against a declared-name set. `selected` is the
/// workspace document's list (`None` = nothing selected; skills are opt-in, so
/// nothing binds by default).
///
/// This is the ONE name-level selection rule: [`resolve_skill_selection`]
/// calls it for the digest-bound resolution the pinned corpus exercises, and
/// the CLI's names-only advertisement calls it directly, so the two paths
/// cannot disagree about which names resolve.
#[must_use]
pub fn resolve_skill_names(
    declared: &BTreeSet<String>,
    selected: Option<&[String]>,
) -> SkillNameSelection {
    let Some(selected) = selected else {
        return SkillNameSelection {
            selected: Vec::new(),
            declared: Vec::new(),
            unknown: Vec::new(),
        };
    };
    let requested: BTreeSet<&String> = selected.iter().collect();
    let mut names = Vec::with_capacity(requested.len());
    let mut declared_names = Vec::new();
    let mut unknown = Vec::new();
    for name in requested {
        names.push((*name).clone());
        if declared.contains(name) {
            declared_names.push((*name).clone());
        } else {
            unknown.push((*name).clone());
        }
    }
    SkillNameSelection { selected: names, declared: declared_names, unknown }
}

/// Resolve an opt-in selection against the declared catalog. `selected` is the
/// workspace document's list (`None` = nothing selected; skills are opt-in, so
/// nothing binds by default).
///
/// The name-level decision is [`resolve_skill_names`]; this function adds the
/// content digest each bound reference carries.
#[must_use]
pub fn resolve_skill_selection(
    catalog: &SkillCatalog,
    selected: Option<&[String]>,
) -> SkillResolution {
    let declared: BTreeSet<String> =
        catalog.skills().iter().map(|skill| skill.name.clone()).collect();
    let names = resolve_skill_names(&declared, selected);
    let bound = names
        .declared
        .iter()
        .filter_map(|name| {
            catalog.get(name).map(|skill| SkillReference {
                digest: skill.digest.clone(),
                name: skill.name.clone(),
            })
        })
        .collect();
    SkillResolution { bound, unknown: names.unknown }
}

/// Digest-bound evidence for one skill resolution. The payload binds
/// `authority = none`: the digest is only valid for a resolution that
/// grants no capability at all ("Skill != Capability").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillResolutionEvidence {
    /// Sorted references that bind.
    pub bound: Vec<SkillReference>,
    /// Typed disposition (`none` or `bound`).
    pub disposition: String,
    /// The bound resolution digest (includes the no-authority term).
    pub resolution_digest: String,
    /// Sorted selected names outside the catalog.
    pub unknown: Vec<String>,
}

/// Create digest-bound evidence for a skill resolution.
///
/// # Errors
///
/// Returns [`SkillValidationError`] when the digest primitive fails.
pub fn create_skill_resolution_evidence(
    resolution: &SkillResolution,
) -> Result<SkillResolutionEvidence, SkillValidationError> {
    let bound: Vec<CanonicalValue> = resolution
        .bound
        .iter()
        .map(|reference| {
            CanonicalValue::Object(BTreeMap::from([
                (
                    "digest".to_owned(),
                    CanonicalValue::Str(reference.digest.clone()),
                ),
                (
                    "name".to_owned(),
                    CanonicalValue::Str(reference.name.clone()),
                ),
            ]))
        })
        .collect();
    let unknown: Vec<CanonicalValue> = resolution
        .unknown
        .iter()
        .map(|name| CanonicalValue::Str(name.clone()))
        .collect();
    let payload = CanonicalValue::Object(BTreeMap::from([
        ("authority".to_owned(), CanonicalValue::Str("none".to_owned())),
        ("bound".to_owned(), CanonicalValue::Array(bound)),
        (
            "disposition".to_owned(),
            CanonicalValue::Str(resolution.disposition().to_owned()),
        ),
        ("unknown".to_owned(), CanonicalValue::Array(unknown)),
    ]));
    let resolution_digest =
        compute_artifact_digest("SkillResolutionEvidence", 1, &payload)
            .map_err(|error| failure(error.message))?
            .value;
    Ok(SkillResolutionEvidence {
        bound: resolution.bound.clone(),
        disposition: resolution.disposition().to_owned(),
        resolution_digest,
        unknown: resolution.unknown.clone(),
    })
}

/// Deterministic report-safe rendering of skill-resolution evidence.
#[must_use]
pub fn render_skill_resolution_evidence(
    evidence: &SkillResolutionEvidence,
) -> String {
    match evidence.disposition.as_str() {
        "none" => "none skills=0".to_owned(),
        _ => {
            let base = format!(
                "bound skills={} (guidance only)",
                evidence.bound.len()
            );
            if evidence.unknown.is_empty() {
                base
            } else {
                format!("{base} unknown={}", evidence.unknown.len())
            }
        }
    }
}

#[cfg(test)]
mod skills_tests {
    use super::{
        MAX_SKILL_NAME_BYTES, SkillCatalog, SkillDefinition,
        create_skill_resolution_evidence, render_skill_resolution_evidence,
        resolve_skill_names, resolve_skill_selection,
    };
    use std::collections::BTreeSet;

    fn skill(name: &str) -> SkillDefinition {
        SkillDefinition::new(name, &format!("guidance for {name}"))
            .expect("skill")
    }

    #[test]
    fn resolution_is_opt_in_intersecting_and_deterministic() {
        let catalog = SkillCatalog::new(vec![
            skill("zeta"),
            skill("alpha"),
            skill("guest"),
        ])
        .expect("catalog");
        let selection = resolve_skill_selection(
            &catalog,
            Some(&["guest".to_owned(), "ghost".to_owned()]),
        );
        assert_eq!(selection.disposition(), "bound");
        assert_eq!(selection.bound.len(), 1);
        assert_eq!(selection.bound[0].name, "guest");
        assert_eq!(selection.unknown, vec!["ghost".to_owned()]);
        let none = resolve_skill_selection(&catalog, None);
        assert_eq!(none.disposition(), "none");
        assert!(none.bound.is_empty());
        let empty = resolve_skill_selection(&catalog, Some(&[]));
        assert_eq!(empty.disposition(), "none");
        let evidence =
            create_skill_resolution_evidence(&selection).expect("evidence");
        assert_eq!(
            render_skill_resolution_evidence(&evidence),
            "bound skills=1 (guidance only) unknown=1"
        );
        let plain = create_skill_resolution_evidence(
            &resolve_skill_selection(&catalog, Some(&["alpha".to_owned()])),
        )
        .expect("evidence");
        assert_eq!(
            render_skill_resolution_evidence(&plain),
            "bound skills=1 (guidance only)"
        );
    }

    #[test]
    fn catalog_is_order_independent_and_bounded() {
        let first = SkillCatalog::new(vec![skill("zeta"), skill("alpha")])
            .expect("catalog");
        let second = SkillCatalog::new(vec![skill("alpha"), skill("zeta")])
            .expect("catalog");
        assert_eq!(first, second);
        let selection_a = resolve_skill_selection(
            &first,
            Some(&["zeta".to_owned(), "alpha".to_owned()]),
        );
        let selection_b = resolve_skill_selection(
            &second,
            Some(&["alpha".to_owned(), "zeta".to_owned()]),
        );
        let evidence_a =
            create_skill_resolution_evidence(&selection_a).expect("evidence");
        let evidence_b =
            create_skill_resolution_evidence(&selection_b).expect("evidence");
        assert_eq!(evidence_a.resolution_digest, evidence_b.resolution_digest);
        let duplicate = SkillCatalog::new(vec![skill("dup"), skill("dup")]);
        let error = duplicate.expect_err("duplicate refused");
        assert!(error.message.contains("invalid or duplicate name"));
        let error = SkillDefinition::new(
            &"x".repeat(MAX_SKILL_NAME_BYTES + 1),
            "content",
        );
        assert!(
            error.expect_err("oversize refused").message.contains("64 bytes")
        );
    }

    /// S3.2: the names-only selection the CLI uses must agree with the
    /// digest-bound resolution the pinned composition-skills scenarios
    /// exercise, name for name.
    #[test]
    fn names_only_selection_matches_the_digest_bound_resolution() {
        let catalog = SkillCatalog::new(vec![
            skill("zeta"),
            skill("alpha"),
            skill("guest"),
        ])
        .expect("catalog");
        let declared: BTreeSet<String> =
            catalog.skills().iter().map(|s| s.name().to_owned()).collect();
        let selected = vec![
            "ghost".to_owned(),
            "zeta".to_owned(),
            "alpha".to_owned(),
            "alpha".to_owned(),
        ];
        let names = resolve_skill_names(&declared, Some(&selected));
        assert_eq!(
            names.selected,
            vec!["alpha".to_owned(), "ghost".to_owned(), "zeta".to_owned()]
        );
        assert_eq!(
            names.declared,
            vec!["alpha".to_owned(), "zeta".to_owned()]
        );
        assert_eq!(names.unknown, vec!["ghost".to_owned()]);
        let resolution = resolve_skill_selection(&catalog, Some(&selected));
        assert_eq!(
            resolution
                .bound
                .iter()
                .map(|reference| reference.name.clone())
                .collect::<Vec<_>>(),
            names.declared
        );
        assert_eq!(resolution.unknown, names.unknown);
        let absent = resolve_skill_names(&declared, None);
        assert!(absent.selected.is_empty());
        let empty = resolve_skill_names(&declared, Some(&[]));
        assert!(empty.selected.is_empty() && empty.declared.is_empty());
    }
}
