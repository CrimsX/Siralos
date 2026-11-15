//! Replay-only fixture sources: deterministic, network-free stand-ins that
//! the differential harness drives `reference-identity` and `research-policy`
//! scenarios through.
//!
//! Phase 1 C extraction: these fakes lived in the product crates
//! (`siralos_adapters::reference` and `siralos_adapters::research`) only
//! because the harness imported them. Caller evidence at the extraction
//! commit: the sole consumers were this crate's `harness.rs` re-exports and
//! `subjects/r13_reference.rs`; no product crate, unit test, or public doc
//! referenced them. The real resolver, the real normalization, and the
//! deterministic fake provider stay in the product crates — only the replay
//! fixtures moved.

use siralos_adapters::research::{
    BuildResearchDocumentOptions, build_research_document,
    classify_content_type,
};
use siralos_core::reference::{
    ReferenceResolutionOutcome, RepositoryRef, ResolvedReferenceIdentity,
    normalize_repository_origin,
};
use siralos_core::research::{
    CancellationSignal, ResearchBounds, ResearchContentType, ResearchOutcome,
    ResearchProvenance, ResearchRequest, ResearchSourceKind,
    ResearchSourcePort,
};
use std::collections::{BTreeMap, BTreeSet};

/// One fixture entry of the fake repository backend.
#[derive(Debug, Clone, Default)]
pub struct FakeRepositoryFixtureEntry {
    /// Known commit ids (full or abbreviated, exactly as declared).
    pub commits: BTreeSet<String>,
    /// Tag -> commit mapping.
    pub tags: BTreeMap<String, String>,
    /// Branch -> commit mapping.
    pub branches: BTreeMap<String, String>,
}

/// Deterministic, network-free repository backend for tests and the
/// behavior harness: `origin -> { commits, tags, branches }`. Mutable
/// refs (branches) are refused unless `allowMutableRefs` is set,
/// mirroring the registry policy as defense in depth.
#[derive(Default)]
pub struct FakeRepositoryBackend {
    fixture: BTreeMap<String, FakeRepositoryFixtureEntry>,
}

impl FakeRepositoryBackend {
    #[must_use]
    /// Construct the fake over an explicit fixture set.
    pub fn new(fixture: BTreeMap<String, FakeRepositoryFixtureEntry>) -> Self {
        Self { fixture }
    }

    /// Resolve one declared ref against the fixture with exact reasons.
    pub fn resolve_commit(
        &self,
        origin: &str,
        r#ref: &RepositoryRef,
        allow_mutable_refs: bool,
    ) -> ReferenceResolutionOutcome {
        let Some(repository) = self.fixture.get(origin) else {
            return ReferenceResolutionOutcome::Failed {
                reason: format!("Unknown repository origin \"{origin}\"."),
            };
        };
        match r#ref {
            RepositoryRef::Commit { commit } => {
                if !is_commit_sha(commit) {
                    return ReferenceResolutionOutcome::Failed {
                        reason: format!("Malformed commit \"{commit}\"."),
                    };
                }
                if !repository.commits.contains(commit) {
                    return ReferenceResolutionOutcome::Failed {
                        reason: format!("Unknown commit \"{commit}\"."),
                    };
                }
                ReferenceResolutionOutcome::Resolved {
                    identity: ResolvedReferenceIdentity::Repository {
                        origin: origin.to_owned(),
                        commit: commit.clone(),
                        requested_ref: r#ref.clone(),
                    },
                }
            }
            RepositoryRef::Tag { tag } => match repository.tags.get(tag) {
                None => ReferenceResolutionOutcome::Failed {
                    reason: format!("Unknown tag \"{tag}\"."),
                },
                Some(commit) => ReferenceResolutionOutcome::Resolved {
                    identity: ResolvedReferenceIdentity::Repository {
                        origin: origin.to_owned(),
                        commit: commit.clone(),
                        requested_ref: r#ref.clone(),
                    },
                },
            },
            RepositoryRef::Branch { branch } => {
                if !allow_mutable_refs {
                    return ReferenceResolutionOutcome::Refused {
                        reason: siralos_adapters::reference::MUTABLE_REF_REFUSAL_MESSAGE
                            .to_owned(),
                    };
                }
                match repository.branches.get(branch) {
                    None => ReferenceResolutionOutcome::Failed {
                        reason: format!("Unknown branch \"{branch}\"."),
                    },
                    Some(commit) => ReferenceResolutionOutcome::Resolved {
                        identity: ResolvedReferenceIdentity::Repository {
                            origin: origin.to_owned(),
                            commit: commit.clone(),
                            requested_ref: r#ref.clone(),
                        },
                    },
                }
            }
        }
    }
}

fn is_commit_sha(commit: &str) -> bool {
    (7..=64).contains(&commit.len())
        && commit.bytes().all(|b| {
            b.is_ascii_digit()
                || (b'a'..=b'f').contains(&b)
                || (b'A'..=b'F').contains(&b)
        })
}

// ---------------------------------------------------------------------------
// Fake godot-docs research source.
// ---------------------------------------------------------------------------

/// One fixture page of the fake godot-docs source.
#[derive(Debug, Clone)]
pub struct GodotDocsPageFixture {
    /// Document title.
    pub title: String,
    /// (heading, text) pairs rendered as ATX-markdown.
    pub sections: Vec<(Option<String>, String)>,
}

/// Explicit fallback chain entry per requested version.
#[derive(Debug, Clone)]
pub struct GodotDocsFallback {
    /// used_version.
    pub used_version: String,
    /// Exact reference-failure reason.
    pub reason: String,
}

/// Fixture set for the fake godot-docs source: version -> topic -> page.
#[derive(Default)]
pub struct GodotDocsFixture {
    /// versions.
    pub versions: BTreeMap<String, BTreeMap<String, GodotDocsPageFixture>>,
    /// fallbacks.
    pub fallbacks: BTreeMap<String, GodotDocsFallback>,
}

fn render_page_markdown(page: &GodotDocsPageFixture) -> String {
    page.sections
        .iter()
        .map(|(heading, text)| match heading {
            None => text.clone(),
            Some(heading) => format!("# {heading}\n\n{text}"),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Fake godot-docs source: serves version-matched topics from fixtures;
/// unknown versions fall back through the fixture's explicit chain with
/// `fallback: true` + reason. Unknown topics fail closed ("not found").
pub struct FakeGodotDocsSource {
    /// fixture.
    pub fixture: GodotDocsFixture,
    /// Injected fixed clock for provenance timestamps.
    pub now_ms: u64,
}

impl ResearchSourcePort for FakeGodotDocsSource {
    fn kind(&self) -> ResearchSourceKind {
        ResearchSourceKind::GodotDocs
    }

    /// Stable identifier.
    fn id(&self) -> &str {
        "godot-docs-fake"
    }

    /// Human/model-facing label.
    fn label(&self) -> &str {
        "Fake Godot docs"
    }

    /// fetch.
    fn fetch(
        &self,
        request: &ResearchRequest,
        bounds: &ResearchBounds,
        signal: &CancellationSignal,
    ) -> ResearchOutcome {
        if signal.aborted {
            return ResearchOutcome::Cancelled;
        }
        let requested_version =
            request.version.clone().unwrap_or_else(|| "stable".to_owned());
        let topic = request.topic.as_deref().unwrap_or("").trim().to_owned();
        if topic.is_empty() {
            return ResearchOutcome::Failed { reason: "not found".to_owned() };
        }
        if let Some(page) = self
            .fixture
            .versions
            .get(&requested_version)
            .and_then(|topics| topics.get(&topic))
        {
            return self.serve_page(
                request,
                bounds,
                page,
                &requested_version,
                false,
                None,
            );
        }
        if let Some(fallback) = self.fixture.fallbacks.get(&requested_version)
        {
            if let Some(page) = self
                .fixture
                .versions
                .get(&fallback.used_version)
                .and_then(|topics| topics.get(&topic))
            {
                return self.serve_page(
                    request,
                    bounds,
                    page,
                    &fallback.used_version,
                    true,
                    Some(&fallback.reason),
                );
            }
        }
        ResearchOutcome::Failed { reason: "not found".to_owned() }
    }
}

impl FakeGodotDocsSource {
    /// serve_page.
    fn serve_page(
        &self,
        request: &ResearchRequest,
        bounds: &ResearchBounds,
        page: &GodotDocsPageFixture,
        used_version: &str,
        fallback: bool,
        fallback_reason: Option<&str>,
    ) -> ResearchOutcome {
        let raw_text = render_page_markdown(page);
        let resource = format!(
            "docs:{used_version}:{}",
            request.topic.as_deref().unwrap_or("").trim()
        );
        let provenance = ResearchProvenance {
            source: request.source.clone(),
            requested_ref: None,
            resolved_revision: None,
            requested_version: request.version.clone(),
            used_version: Some(used_version.to_owned()),
            fallback,
            fallback_reason: fallback_reason.map(str::to_owned),
            fetched_at_ms: self.now_ms,
            resource,
        };
        let document = build_research_document(BuildResearchDocumentOptions {
            source: &request.source,
            title: Some(&page.title),
            content_type: ResearchContentType::TextMarkdown,
            raw_text: &raw_text,
            provenance,
            bounds: *bounds,
            now: self.now_ms,
        });
        ResearchOutcome::Document { document: Box::new(document) }
    }
}

// ---------------------------------------------------------------------------
// Fake GitHub repository research source.
// ---------------------------------------------------------------------------

/// One fixture file of the fake repository research source.
#[derive(Debug, Clone)]
pub struct FakeRepositoryFileFixture {
    /// Classified content type.
    pub content_type: String,
    /// body.
    pub body: String,
}

/// Fixture set keyed by canonical `owner/repo`: ref -> path -> file.
#[derive(Default)]
pub struct FakeRepositoryResearchFixture {
    /// repos.
    pub repos: BTreeMap<
        String,
        BTreeMap<String, BTreeMap<String, FakeRepositoryFileFixture>>,
    >,
}

/// Validate an untrusted repository resource path (exact reference
/// reasons).
pub fn validate_research_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("a repository research request requires a non-empty path"
            .to_owned());
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err("the resource path must be relative with forward slashes"
            .to_owned());
    }
    if path.split('/').any(|segment| segment == ".." || segment == ".") {
        return Err(
            "the resource path must not contain \"..\" or \".\" segments"
                .to_owned(),
        );
    }
    Ok(())
}

fn is_full_commit_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Fake GitHub repository research source: serves fixture file content at
/// `path`+`ref`, with provenance mirroring the real GitHub source
/// (40-hex commit refs carry `resolvedRevision`; branches/tags leave it
/// null). Unclassifiable fixture content types fail closed.
pub struct FakeRepositorySource {
    /// fixture.
    pub fixture: FakeRepositoryResearchFixture,
    /// Injected fixed clock for provenance timestamps.
    pub now_ms: u64,
}

impl ResearchSourcePort for FakeRepositorySource {
    fn kind(&self) -> ResearchSourceKind {
        ResearchSourceKind::Repository
    }

    /// Stable identifier.
    fn id(&self) -> &str {
        "github-fake"
    }

    /// Human/model-facing label.
    fn label(&self) -> &str {
        "Fake GitHub repository research"
    }

    /// fetch.
    fn fetch(
        &self,
        request: &ResearchRequest,
        bounds: &ResearchBounds,
        signal: &CancellationSignal,
    ) -> ResearchOutcome {
        if signal.aborted {
            return ResearchOutcome::Cancelled;
        }
        let origin = match normalize_repository_origin(&request.query) {
            Ok(origin) => origin,
            Err(reason) => {
                return ResearchOutcome::Refused {
                    reason: format!("invalid repository origin: {reason}"),
                };
            }
        };
        let repo_key = origin
            .strip_prefix("https://github.com/")
            .unwrap_or(&origin)
            .to_owned();
        let Some(repo) = self.fixture.repos.get(&repo_key) else {
            return ResearchOutcome::Failed {
                reason: format!(
                    "repository \"{repo_key}\" is not in the fixture set"
                ),
            };
        };
        let Some(path) = &request.path else {
            return ResearchOutcome::Refused {
                reason:
                    "a repository research request requires a path (or a release topic)"
                        .to_owned(),
            };
        };
        if let Err(reason) = validate_research_path(path) {
            return ResearchOutcome::Refused { reason };
        }
        let r#ref = request.r#ref.clone().unwrap_or_else(|| "HEAD".to_owned());
        let Some(file) = repo.get(&r#ref).and_then(|paths| paths.get(path))
        else {
            return ResearchOutcome::Failed {
                reason: "resource not found".to_owned(),
            };
        };
        let Some(content_type) =
            classify_content_type(Some(&file.content_type))
        else {
            return ResearchOutcome::UnsupportedContent {
                reason: format!(
                    "unsupported content type {}",
                    file.content_type
                ),
            };
        };
        let resolved_revision = if is_full_commit_sha(&r#ref) {
            Some(r#ref.clone())
        } else {
            None
        };
        let ref_name = r#ref.as_str();
        let provenance = ResearchProvenance {
            source: request.source.clone(),
            requested_ref: request.r#ref.clone(),
            resolved_revision,
            requested_version: None,
            used_version: None,
            fallback: false,
            fallback_reason: None,
            fetched_at_ms: self.now_ms,
            resource: format!("files:{ref_name}:{path}"),
        };
        let document = build_research_document(BuildResearchDocumentOptions {
            source: &request.source,
            title: None,
            content_type,
            raw_text: &file.body,
            provenance,
            bounds: *bounds,
            now: self.now_ms,
        });
        ResearchOutcome::Document { document: Box::new(document) }
    }
}
