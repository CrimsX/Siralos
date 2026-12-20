//! Add Module manifest loading and workspace module record (decision 38).
//!
//! The Add Module picker reads `module-manifest.toml` at the picked
//! folder's ROOT only, validates its fields against the generic
//! `siralos-core::module` package parsers (id, digest, abi, declared
//! capabilities), optionally verifies a named relative component file
//! (bounded, regular, no symlink, digest-matched), and records the
//! installed module in the workspace-root `siralos.toml`
//! (`[modules.<id>] path + digest`). Every failure is typed and
//! performs no installation. This slice is View + Add Module only:
//! `Enable`/`Activate` remain Host-gated and are not implemented here.
//!
//! Decision 114 Q4 — approved atomic-writer surfaces (documented):
//! the five approved temp+verify+rename writers are `siralos.lock`
//! (`crates/siralos-adapters/src/lockfile.rs` `write_workspace_lock` and its
//! install-time `rewrite_workspace_lock`),
//! checkpoint storage (`crates/siralos-adapters/src/workspace/checkpoint.rs`),
//! replay store (`crates/siralos-adapters/src/replay_store.rs`
//! `write_replay_store`), module manifest records
//! (`crates/siralos-adapters/src/module/manifest.rs`
//! `write_record_document` at ~558–596), and the profile config
//! (`crates/siralos-cli/src/interactive.rs` `write_provider_config`
//! per decision 122 C2) — each with conflict/symlink refusal tests
//! (manifest: `record_conflict_is_refused`,
//! `crafted_record_with_absolute_path_is_refused` and symlink checks at
//! ~640–656, 572–580).

use crate::module::host::ModuleHost;
use crate::module::host::ModuleHostBounds;
use crate::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, is_model_protected_workspace_path,
    read_complete_file_bounded,
};
use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, MAX_LOCK_BUILD_FIELD_BYTES,
    MAX_LOCK_BUILD_INPUTS, MAX_LOCK_PATH_BYTES,
};
use siralos_core::identity::sha256_hex;
use siralos_core::module::capability::HostAuthority;
use siralos_core::module::failure::ModuleFailure as CoreModuleFailure;
use siralos_core::module::package::{ModulePackage, ModulePackageId};

const MAX_MODULE_RECORDS: usize = 128;
const MAX_MODULE_FIELD_BYTES: usize = 4096;

use std::fmt;
use std::path::{Path, PathBuf};

/// The manifest file name looked for in the picked folder root.
pub const MODULE_MANIFEST_FILE_NAME: &str = "module-manifest.toml";
/// The workspace module record file name.
pub const SIRALOS_TOML_FILE_NAME: &str = "siralos.toml";
/// Maximum manifest size in bytes (bounded complete read).
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024;
/// Maximum workspace `siralos.toml` size in bytes.
pub const MAX_SIRALOS_TOML_BYTES: usize = 1024 * 1024;
/// Maximum component file bytes accepted at add time.
pub const MAX_COMPONENT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum declared UI component specs per manifest (ADR 0039 §5).
pub const MAX_MANIFEST_UI_SPECS: usize = 8;

/// A structurally valid module manifest parsed from
/// `module-manifest.toml`.
#[derive(Clone, PartialEq, Eq)]
pub struct ModuleManifest {
    package: ModulePackage,
    component: Option<PathBuf>,
    ui_specs: Vec<siralos_core::ui::UiComponentSpec>,
}

impl fmt::Debug for ModuleManifest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModuleManifest")
            .field("package", &"validated")
            .field("component", &self.component.as_ref().map(|_| "<redacted>"))
            .field("ui_specs", &self.ui_specs.len())
            .finish()
    }
}

impl ModuleManifest {
    /// The validated module package identity.
    pub fn package(&self) -> &ModulePackage {
        &self.package
    }

    /// The optional absolute component path the manifest names (always
    /// inside the workspace; never absolute in the source text).
    pub fn component(&self) -> Option<&Path> {
        self.component.as_deref()
    }

    /// Validated module-declared UI component specs (ADR 0039 §5):
    /// data only, rendered by the Host when the module is enabled.
    pub fn ui_specs(&self) -> &[siralos_core::ui::UiComponentSpec] {
        &self.ui_specs
    }
}

/// Why a manifest or module record was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleManifestFailure {
    /// The manifest file is missing, a symlink, or not a regular file.
    ManifestNotReadable,
    /// The manifest exceeds the byte bound.
    ManifestTooLarge,
    /// The manifest could not be decoded as UTF-8.
    ManifestNotUtf8,
    /// The manifest TOML does not parse.
    ManifestSyntax(String),
    /// A manifest field did not fit `siralos-core` validation rules.
    ManifestInvalid(String),
    /// The named component is not usable.
    ComponentUnusable(String),
    /// The component digest does not match the declared package digest.
    ComponentDigestMismatch {
        /// Declared package digest.
        declared: String,
        /// Digest computed from the accepted component bytes.
        computed: String,
    },
    /// A `[modules.<id>.build]` declaration is malformed or out of bounds.
    BuildDeclarationInvalid(String),
    /// A record under the same id already has a different identity.
    RecordConflict(String),
    /// The module record file could not be inspected or written.
    RecordIo(String),
    /// No `siralos.toml` exists yet (a clean empty workspace).
    NoRecord,
}

impl ModuleManifestFailure {
    /// Stable machine-branchable code for this failure class.
    pub fn code(&self) -> &'static str {
        match self {
            Self::ManifestNotReadable => "MANIFEST_NOT_READABLE",
            Self::ManifestTooLarge => "MANIFEST_TOO_LARGE",
            Self::ManifestNotUtf8 => "MANIFEST_NOT_UTF8",
            Self::ManifestSyntax(_) => "MANIFEST_SYNTAX",
            Self::ManifestInvalid(_) => "MANIFEST_INVALID",
            Self::ComponentUnusable(_) => "COMPONENT_UNUSABLE",
            Self::ComponentDigestMismatch { .. } => {
                "COMPONENT_DIGEST_MISMATCH"
            }
            Self::BuildDeclarationInvalid(_) => "BUILD_DECLARATION_INVALID",
            Self::RecordConflict(_) => "RECORD_CONFLICT",
            Self::RecordIo(_) => "RECORD_IO",
            Self::NoRecord => "NO_RECORD",
        }
    }
}

impl fmt::Display for ModuleManifestFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = match self {
            Self::ManifestNotReadable => {
                "module manifest is missing, a symlink, or not a regular file"
            }
            Self::ManifestTooLarge => "module manifest exceeds the byte bound",
            Self::ManifestNotUtf8 => "module manifest is not UTF-8",
            Self::ManifestSyntax(_) => "manifest did not parse",
            Self::ManifestInvalid(_) => "manifest is invalid",
            Self::ComponentUnusable(_) => "component is unusable",
            Self::ComponentDigestMismatch { declared, computed } => {
                return write!(
                    formatter,
                    "component digest does not match the declared package digest: declared {declared}, computed {computed}"
                );
            }
            Self::BuildDeclarationInvalid(_) => "build declaration is invalid",
            Self::RecordConflict(_) => "module record conflict",
            Self::RecordIo(_) => "module record I/O failure",
            Self::NoRecord => {
                return formatter.write_str("no siralos.toml exists yet");
            }
        };
        formatter.write_str(detail)
    }
}

impl std::error::Error for ModuleManifestFailure {}

/// Read and validate `module-manifest.toml` at the picked folder root.
///
/// `folder` must be a workspace-relative path under `root`; the containment is
/// enforced here rather than trusted from the caller: an absolute or escaping
/// folder is refused, the canonical root and folder are compared after
/// canonicalization, and the manifest is lstat-checked, bounded, UTF-8, then
/// parsed as TOML. Unknown top-level keys are ignored; missing required keys
/// and invalid values fail with `ManifestInvalid` (never with the raw TOML
/// diagnostic).
pub fn load_manifest(
    root: &Path,
    folder: &Path,
) -> Result<ModuleManifest, ModuleManifestFailure> {
    if folder.as_os_str().is_empty()
        || folder.components().any(|component| {
            matches!(component, std::path::Component::ParentDir)
        })
    {
        return Err(ModuleManifestFailure::ManifestInvalid(
            "module folder must not escape the workspace".to_owned(),
        ));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|_error| ModuleManifestFailure::ManifestNotReadable)?;
    let joined = if folder.is_absolute() {
        folder.to_path_buf()
    } else {
        let Some(folder_text) = folder.to_str() else {
            return Err(ModuleManifestFailure::ManifestInvalid(
                "module folder must be valid UTF-8".to_owned(),
            ));
        };
        let joined =
            crate::workspace::fs::normalize_join(&canonical_root, folder_text);
        if joined != canonical_root && !joined.starts_with(&canonical_root) {
            return Err(ModuleManifestFailure::ManifestInvalid(
                "module folder is outside the workspace".to_owned(),
            ));
        }
        joined
    };
    let canonical_folder = std::fs::canonicalize(&joined)
        .map_err(|_error| ModuleManifestFailure::ManifestNotReadable)?;
    if canonical_folder != canonical_root
        && !canonical_folder.starts_with(&canonical_root)
    {
        return Err(ModuleManifestFailure::ManifestInvalid(
            "module folder resolves outside the workspace".to_owned(),
        ));
    }
    let manifest_path = canonical_folder.join(MODULE_MANIFEST_FILE_NAME);
    let bytes =
        match read_complete_file_bounded(&manifest_path, MAX_MANIFEST_BYTES) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err(ModuleManifestFailure::ManifestTooLarge);
            }
            BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                return Err(ModuleManifestFailure::ManifestNotReadable);
            }
        };
    let text = String::from_utf8(bytes)
        .map_err(|_| ModuleManifestFailure::ManifestNotUtf8)?;
    let value: toml::Value = toml::from_str(&text).map_err(|_| {
        ModuleManifestFailure::ManifestSyntax(
            "module manifest TOML syntax is invalid".to_owned(),
        )
    })?;
    let table = match value {
        toml::Value::Table(table) => table,
        _ => {
            return Err(ModuleManifestFailure::ManifestInvalid(
                "manifest must be a TOML table".to_owned(),
            ));
        }
    };

    let missing = |key: &str| {
        ModuleManifestFailure::ManifestInvalid(format!(
            "missing required key {key}"
        ))
    };
    let not_string = |key: &str| {
        ModuleManifestFailure::ManifestInvalid(format!(
            "{key} must be a string"
        ))
    };
    let field = |key: &str| -> Result<String, ModuleManifestFailure> {
        match table.get(key) {
            Some(toml::Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(not_string(key)),
            None => Err(missing(key)),
        }
    };
    let id = field("id")?;
    let digest = field("digest")?;
    let abi = field("abi")?;
    let capabilities: Vec<String> = match table.get("capabilities") {
        None => Vec::new(),
        Some(toml::Value::Array(values)) => {
            let mut collected = Vec::with_capacity(values.len());
            for value in values {
                match value {
                    toml::Value::String(text) => collected.push(text.clone()),
                    _ => {
                        return Err(ModuleManifestFailure::ManifestInvalid(
                            "capabilities must be an array of strings"
                                .to_owned(),
                        ));
                    }
                }
            }
            collected
        }
        Some(_) => {
            return Err(ModuleManifestFailure::ManifestInvalid(
                "capabilities must be an array of strings".to_owned(),
            ));
        }
    };
    let component = match table.get("component") {
        None => None,
        Some(toml::Value::String(name)) => {
            let path = Path::new(name);
            if name.is_empty()
                || name.chars().any(char::is_control)
                || name.contains(':')
                || name.contains('\\')
                || path.is_absolute()
                || path.components().count() != 1
                || !siralos_core::workspace::path::validate_relative_path(name)
                    .is_ok()
            {
                return Err(ModuleManifestFailure::ManifestInvalid(
                    "component must be a single relative file name".to_owned(),
                ));
            }
            let relative = workspace_relative(root, &canonical_folder)?;
            let requested = if relative.is_empty() {
                name.replace('\\', "/")
            } else {
                format!("{relative}/{}", name.replace('\\', "/"))
            };
            if is_model_protected_workspace_path(&requested) {
                return Err(ModuleManifestFailure::ManifestInvalid(
                    "component path is protected from model-facing inspection"
                        .to_owned(),
                ));
            }
            // Lexical containment against the canonical root; existence
            // and regular-file checks are the verifier's job (the file
            // may legitimately not exist when the manifest is parsed).
            let canonical_root =
                std::fs::canonicalize(root).map_err(|_| {
                    ModuleManifestFailure::ComponentUnusable(
                        "workspace root is not accessible".to_owned(),
                    )
                })?;
            let resolved = crate::workspace::fs::normalize_join(
                &canonical_root,
                &requested,
            );
            if resolved != canonical_root
                && !resolved.starts_with(&canonical_root)
            {
                return Err(ModuleManifestFailure::ComponentUnusable(
                    "component path is outside the workspace".to_owned(),
                ));
            }
            Some(resolved)
        }
        Some(_) => {
            return Err(ModuleManifestFailure::ManifestInvalid(
                "component must be a string".to_owned(),
            ));
        }
    };

    let package = ModulePackage::parse(&id, &digest, &abi, &capabilities)
        .map_err(|_| {
            ModuleManifestFailure::ManifestInvalid(
                "manifest package identity is invalid".to_owned(),
            )
        })?;
    let ui_specs = parse_manifest_ui_specs(&table)?;
    Ok(ModuleManifest { package, component, ui_specs })
}

/// Parse the optional `[ui]` manifest section into validated
/// component specs (ADR 0039 §5). Module input is hostile:
/// oversized, misshaped, or unknown-key sections are typed
/// refusals. Unknown TOP-LEVEL keys stay ignored (legacy
/// tolerance); inside the explicitly new `[ui]` section, unknown
/// entry keys refuse so typos cannot silently drop fields.
fn parse_manifest_ui_specs(
    table: &toml::Table,
) -> Result<Vec<siralos_core::ui::UiComponentSpec>, ModuleManifestFailure> {
    // TOML extraction stays per-surface: this reads the manifest
    // `ui.components` envelope with the `toml` crate, while the
    // workspace document reads `components` with `toml_edit` in
    // the cli. Only the validation rules are shared, in
    // `UiComponentSpec::parse`.
    use siralos_core::ui::{UiComponentSpec, UnvalidatedSpec};
    let invalid = |reason: &str| {
        ModuleManifestFailure::ManifestInvalid(format!(
            "manifest ui section invalid: {reason}"
        ))
    };
    let Some(ui) = table.get("ui") else {
        return Ok(Vec::new());
    };
    let ui = ui.as_table().ok_or_else(|| invalid("`ui` must be a table"))?;
    let Some(components) = ui.get("components") else {
        return Ok(Vec::new());
    };
    let components = components.as_array().ok_or_else(|| {
        invalid("`ui.components` must be an array of tables")
    })?;
    if components.len() > MAX_MANIFEST_UI_SPECS {
        return Err(invalid("too many ui components"));
    }
    let mut specs = Vec::new();
    for entry in components {
        let entry = entry
            .as_table()
            .ok_or_else(|| invalid("ui components must be tables"))?;
        for key in entry.keys() {
            match key.as_str() {
                "id" | "title" | "feed" | "enabled" | "placement"
                | "max_rows" | "max_cols" | "params" => {}
                _ => {
                    return Err(invalid("ui components carry unknown keys"));
                }
            }
        }
        let string = |key: &str| -> Result<String, ModuleManifestFailure> {
            match entry.get(key) {
                Some(toml::Value::String(value)) => Ok(value.clone()),
                _ => Err(invalid("ui component fields must be strings")),
            }
        };
        let params = match entry.get("params") {
            None => Vec::new(),
            Some(toml::Value::Table(table)) => {
                let mut collected = Vec::new();
                for (key, value) in table {
                    match value {
                        toml::Value::String(text) => {
                            collected.push((key.clone(), text.clone()));
                        }
                        _ => {
                            return Err(invalid(
                                "ui component params must be strings",
                            ));
                        }
                    }
                }
                collected
            }
            Some(_) => {
                return Err(invalid("ui component params must be a table"));
            }
        };
        let raw = UnvalidatedSpec {
            id: string("id")?,
            title: string("title")?,
            feed: string("feed")?,
            enabled: match entry.get("enabled") {
                None => true,
                Some(toml::Value::Boolean(flag)) => *flag,
                Some(_) => {
                    return Err(invalid(
                        "ui component `enabled` must be a boolean",
                    ));
                }
            },
            placement: string("placement")?,
            max_rows: match entry.get("max_rows") {
                None => siralos_core::ui::DEFAULT_SPEC_MAX_ROWS,
                Some(toml::Value::Integer(size)) => *size,
                Some(_) => {
                    return Err(invalid(
                        "ui component size hints must be integers",
                    ));
                }
            },
            max_cols: match entry.get("max_cols") {
                None => siralos_core::ui::DEFAULT_SPEC_MAX_COLS,
                Some(toml::Value::Integer(size)) => *size,
                Some(_) => {
                    return Err(invalid(
                        "ui component size hints must be integers",
                    ));
                }
            },
            params,
        };
        specs.push(UiComponentSpec::parse(&raw).map_err(|error| {
            invalid(&format!("ui component invalid: {}", error.message()))
        })?);
    }
    Ok(specs)
}

/// Express an absolute folder path as its workspace-relative string.
fn workspace_relative(
    root: &Path,
    folder: &Path,
) -> Result<String, ModuleManifestFailure> {
    let canonical_root = std::fs::canonicalize(root).map_err(|_| {
        ModuleManifestFailure::ComponentUnusable(
            "workspace root is not accessible".to_owned(),
        )
    })?;
    let canonical_folder = std::fs::canonicalize(folder).map_err(|_| {
        ModuleManifestFailure::ComponentUnusable(
            "picked folder is not accessible".to_owned(),
        )
    })?;
    let relative =
        canonical_folder.strip_prefix(&canonical_root).map_err(|_| {
            ModuleManifestFailure::ComponentUnusable(
                "picked folder is outside the workspace".to_owned(),
            )
        })?;
    let relative = relative.to_str().ok_or_else(|| {
        ModuleManifestFailure::ComponentUnusable(
            "picked folder path is not valid UTF-8".to_owned(),
        )
    })?;
    Ok(relative.replace('\\', "/").trim_start_matches("./").to_owned())
}

/// Verify the optional named component: exists, regular file, not a
/// symlink, bounded, and its SHA-256 equals the declared package
/// digest.
pub fn verify_component(
    manifest: &ModuleManifest,
) -> Result<(), ModuleManifestFailure> {
    let Some(path) = manifest.component() else {
        return Ok(());
    };
    let declared = manifest.package().digest().as_str();
    if let Some(parent) = path.parent() {
        // The component name is lexically contained at parse time. Re-checking
        // that the parent is still a real directory narrows the window; it is
        // still a pathname check, so an ancestor substituted after
        // `load_manifest` canonicalized is NOT covered here. This is the
        // documented residual race, not a guarantee this code makes.
        match std::fs::symlink_metadata(parent) {
            Ok(metadata)
                if crate::workspace::fs::is_link_or_reparse(&metadata)
                    || !metadata.is_dir() =>
            {
                return Err(ModuleManifestFailure::ComponentUnusable(
                    "component directory must be a real directory".to_owned(),
                ));
            }
            Ok(_) => {}
            Err(_) => {
                return Err(ModuleManifestFailure::ComponentUnusable(
                    "component directory is unavailable".to_owned(),
                ));
            }
        }
    }
    let bytes = match read_complete_file_bounded(path, MAX_COMPONENT_BYTES) {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return Err(ModuleManifestFailure::ComponentUnusable(
                "component exceeds the byte bound".to_owned(),
            ));
        }
        BoundedFileRead::NotReadable => {
            return Err(ModuleManifestFailure::ComponentUnusable(
                "component is missing, a symlink, or not a regular file"
                    .to_owned(),
            ));
        }
        BoundedFileRead::IoError(_) => {
            return Err(ModuleManifestFailure::ComponentUnusable(
                "component could not be read".to_owned(),
            ));
        }
    };
    let computed = sha256_hex(&bytes);
    if computed != declared {
        return Err(ModuleManifestFailure::ComponentDigestMismatch {
            declared: declared.to_owned(),
            computed,
        });
    }
    Ok(())
}

/// One `[modules.<id>]` record persisted in workspace `siralos.toml`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleRecord {
    /// The installed module package id.
    pub id: String,
    /// Workspace-relative folder of the module source (using `/`
    /// separators; never an absolute path).
    pub path: String,
    /// The recorded package digest, spelled `sha256:<hex>`.
    pub digest: String,
}

impl fmt::Debug for ModuleRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModuleRecord")
            .field("id", &"<redacted>")
            .field("path", &"<redacted>")
            .field("digest", &self.digest)
            .finish()
    }
}

/// One declared build input: a workspace-relative path plus the exact
/// digest of its bytes.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BuildInputDeclaration {
    /// The workspace-relative input path.
    pub path: String,
    /// The declared input digest, spelled `sha256:<hex>`.
    pub digest: String,
}

impl fmt::Debug for BuildInputDeclaration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BuildInputDeclaration")
            .field("path", &"<redacted>")
            .field("digest", &self.digest)
            .finish()
    }
}

/// One `[modules.<id>.build]` declaration: how the module's bytes are
/// produced from named inputs.
///
/// The declaration is the reproducible-build claim, not a trust claim. It
/// names the recipe, the pinned toolchain, the target, the exact inputs in
/// declaration order, and the output the build is expected to produce.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BuildDeclaration {
    /// The build recipe identifier (for example `cargo-vendored/1`).
    pub recipe: String,
    /// The pinned toolchain identity.
    pub toolchain: String,
    /// The build target triple.
    pub target: String,
    /// The declared inputs in declaration order; paths are unique.
    pub inputs: Vec<BuildInputDeclaration>,
    /// The workspace-relative output path.
    pub output_path: String,
    /// The declared output digest, spelled `sha256:<hex>`.
    pub output_digest: String,
}

impl fmt::Debug for BuildDeclaration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BuildDeclaration")
            .field("recipe", &self.recipe)
            .field("toolchain", &self.toolchain)
            .field("target", &self.target)
            .field("inputs", &self.inputs.len())
            .field("outputPath", &"<redacted>")
            .field("outputDigest", &self.output_digest)
            .finish()
    }
}

/// One `[modules.<id>]` declaration read from workspace `siralos.toml`.
///
/// A declaration is the desired-state input: `path` is always required,
/// while `digest` may be omitted and resolved from the module manifest at
/// rebuild time. A present digest remains an independent pin and must match
/// the manifest. `build` optionally declares how the module was produced.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleDeclaration {
    /// The declared module package id.
    pub id: String,
    /// Workspace-relative folder of the module source.
    pub path: String,
    /// Optional recorded package digest, spelled `sha256:<hex>`.
    pub digest: Option<String>,
    /// Optional declared build identity.
    pub build: Option<BuildDeclaration>,
}

impl fmt::Debug for ModuleDeclaration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModuleDeclaration")
            .field("id", &"<redacted>")
            .field("path", &"<redacted>")
            .field("digest", &self.digest.as_ref().map(|_| "<recorded>"))
            .field("build", &self.build.is_some())
            .finish()
    }
}

/// One declaration that failed bounded shape validation while the rest of
/// the document remained readable. The id is retained for diagnostics only.
#[derive(Clone, PartialEq, Eq)]
pub struct ModuleDeclarationFailure {
    /// The declared id when the table key itself is readable.
    pub id: String,
    /// The typed shape failure.
    pub failure: ModuleManifestFailure,
}

impl fmt::Debug for ModuleDeclarationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModuleDeclarationFailure")
            .field("id", &"<redacted>")
            .field("failure", &self.failure.code())
            .finish()
    }
}

/// The bounded parse result for `[modules.<id>]` declarations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedModuleDeclarations {
    /// Valid declarations, sorted by id.
    pub declarations: Vec<ModuleDeclaration>,
    /// Per-entry shape failures; the valid declarations still apply.
    pub failures: Vec<ModuleDeclarationFailure>,
}

/// One resolved declaration: the desired record plus its verified manifest.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedModuleDeclaration {
    /// The resolved record (the digest is always present).
    pub record: ModuleRecord,
    /// The manifest whose package identity and optional component were
    /// verified against the record.
    pub manifest: ModuleManifest,
}

impl fmt::Debug for ResolvedModuleDeclaration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedModuleDeclaration")
            .field("record", &self.record)
            .field("manifest", &self.manifest)
            .finish()
    }
}

/// Install one loaded manifest through the production host boundary.
///
/// The host reads the exact component bytes (bounded, regular file,
/// no symlink) and verifies the declared digest itself; the lifecycle
/// transitions to `Installed`. Installation carries no authority gain:
/// the host starts with an empty authority, and `Enable`/`Activate`
/// remain separate Host-gated steps. When the manifest names no
/// component there are no bytes to verify, so the declared manifest
/// identity is recorded as-is (still typed, never silence).
pub fn install_module(
    manifest: &ModuleManifest,
    workspace_root: &Path,
    folder: &Path,
) -> Result<(), ModuleManifestFailure> {
    let record = ModuleRecord {
        id: manifest.package().id().as_str().to_owned(),
        path: workspace_relative(workspace_root, folder)?,
        digest: format!("sha256:{}", manifest.package().digest().as_str()),
    };
    let current_records = load_module_records(workspace_root)?;
    if current_records.iter().any(|existing| {
        existing.id == record.id
            && (existing.path != record.path
                || existing.digest != record.digest)
    }) {
        return Err(ModuleManifestFailure::RecordConflict(
            "module record conflict".to_owned(),
        ));
    }
    if let Some(component) = manifest.component() {
        let abi = manifest.package().abi().clone();
        let authority = HostAuthority::parse(&[]).map_err(|_| {
            ModuleManifestFailure::ManifestInvalid(
                "component authority is invalid".to_owned(),
            )
        })?;
        let mut host = ModuleHost::new(
            abi,
            authority,
            component.to_path_buf(),
            workspace_root.to_path_buf(),
            ModuleHostBounds::default(),
        );
        host.install(manifest.package().clone()).map_err(
            |error| match error {
                CoreModuleFailure::IdentityMismatch { .. } => {
                    ModuleManifestFailure::ComponentDigestMismatch {
                        declared: manifest
                            .package()
                            .digest()
                            .as_str()
                            .to_owned(),
                        computed: "mismatch".to_owned(),
                    }
                }
                _ => ModuleManifestFailure::ComponentUnusable(
                    "component installation failed".to_owned(),
                ),
            },
        )?;
        verify_component(manifest)?;
    }
    record_module(workspace_root, &record)
}

/// Read the workspace module declarations from `siralos.toml`.
///
/// A missing file means no modules are declared (empty, not an error).
/// Unreadable, oversized, non-UTF-8, or structurally malformed documents
/// fail typed; an individual malformed entry is retained in `failures`
/// while the remaining valid entries still load. This keeps one bad
/// declaration from hiding every healthy module, without silently ignoring
/// the bad one.
pub fn load_module_declarations(
    root: &Path,
) -> Result<LoadedModuleDeclarations, ModuleManifestFailure> {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let Some(text) = read_record_text(&path)? else {
        return Ok(LoadedModuleDeclarations::default());
    };
    if text.trim().is_empty() {
        return Ok(LoadedModuleDeclarations::default());
    }
    let value: toml::Value = toml::from_str(&text).map_err(|_| {
        ModuleManifestFailure::ManifestSyntax(
            "siralos.toml syntax is invalid".to_owned(),
        )
    })?;
    let Some(modules_value) = value.get("modules") else {
        return Ok(LoadedModuleDeclarations::default());
    };
    let toml::Value::Table(modules) = modules_value else {
        return Err(ModuleManifestFailure::ManifestSyntax(
            "the [modules] entry must be a table".to_owned(),
        ));
    };
    if modules.len() > MAX_MODULE_RECORDS {
        return Err(ModuleManifestFailure::RecordConflict(
            "module declaration count exceeds the safety bound".to_owned(),
        ));
    }
    let mut loaded = LoadedModuleDeclarations::default();
    for (id, entry) in modules {
        let fields = module_declaration_fields(entry);
        let (path, digest) = match fields {
            Ok(fields) => fields,
            Err(failure) => {
                loaded.failures.push(ModuleDeclarationFailure {
                    id: id.clone(),
                    failure,
                });
                continue;
            }
        };
        if let Err(failure) = validate_declaration(id, path, digest) {
            loaded
                .failures
                .push(ModuleDeclarationFailure { id: id.clone(), failure });
            continue;
        }
        let build = match module_build_fields(entry) {
            Ok(build) => build,
            Err(failure) => {
                loaded.failures.push(ModuleDeclarationFailure {
                    id: id.clone(),
                    failure,
                });
                continue;
            }
        };
        if let Some(build) = &build {
            if let Err(failure) = validate_build(build) {
                loaded.failures.push(ModuleDeclarationFailure {
                    id: id.clone(),
                    failure,
                });
                continue;
            }
        }
        loaded.declarations.push(ModuleDeclaration {
            id: id.clone(),
            path: path.to_owned(),
            digest: digest.map(str::to_owned),
            build,
        });
    }
    loaded.declarations.sort();
    loaded.failures.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(loaded)
}

/// Resolve one declaration against its manifest and optional component.
///
/// The manifest id must match the declared id. A declared digest, when
/// present, must match the manifest digest; when absent the manifest digest
/// becomes the resolved record digest. A named component is re-read and
/// digest-verified here (and again by `ModuleHost::install`).
pub fn resolve_module_declaration(
    root: &Path,
    declaration: &ModuleDeclaration,
) -> Result<ResolvedModuleDeclaration, ModuleManifestFailure> {
    validate_declaration(
        &declaration.id,
        &declaration.path,
        declaration.digest.as_deref(),
    )?;
    if let Some(build) = &declaration.build {
        validate_build(build)?;
    }
    let manifest = load_manifest(root, Path::new(&declaration.path))?;
    if manifest.package().id().as_str() != declaration.id {
        return Err(ModuleManifestFailure::RecordConflict(
            "module manifest id does not match its declaration".to_owned(),
        ));
    }
    let manifest_digest = manifest.package().digest().as_str();
    if let Some(declared) = declaration.digest.as_deref() {
        let declared = declared.strip_prefix("sha256:").unwrap_or(declared);
        if declared != manifest_digest {
            return Err(ModuleManifestFailure::RecordConflict(
                "module declaration digest does not match its manifest"
                    .to_owned(),
            ));
        }
    }
    verify_component(&manifest)?;
    Ok(ResolvedModuleDeclaration {
        record: ModuleRecord {
            id: declaration.id.clone(),
            path: declaration.path.clone(),
            digest: format!("sha256:{manifest_digest}"),
        },
        manifest,
    })
}

/// Read the workspace module records from `siralos.toml`.
///
/// This legacy accessor requires every record to carry a digest. Product
/// callers use [`load_module_declarations`] plus
/// [`resolve_module_declaration`] so a digest may be resolved from the
/// manifest. The record writer and its conflict tests still use this shape.
pub fn load_module_records(
    root: &Path,
) -> Result<Vec<ModuleRecord>, ModuleManifestFailure> {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let Some(text) = read_record_text(&path)? else {
        return Ok(Vec::new());
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: toml::Value = toml::from_str(&text).map_err(|_| {
        ModuleManifestFailure::ManifestSyntax(
            "siralos.toml syntax is invalid".to_owned(),
        )
    })?;
    let Some(modules_value) = value.get("modules") else {
        return Ok(Vec::new());
    };
    let toml::Value::Table(modules) = modules_value else {
        return Err(ModuleManifestFailure::ManifestSyntax(
            "the [modules] entry must be a table".to_owned(),
        ));
    };
    if modules.len() > MAX_MODULE_RECORDS {
        return Err(ModuleManifestFailure::RecordConflict(
            "module record count exceeds the safety bound".to_owned(),
        ));
    }
    let mut records = Vec::with_capacity(modules.len());
    for (id, entry) in modules {
        let (path, digest) = module_record_fields(entry)?;
        validate_record(id, path, digest)?;
        records.push(ModuleRecord {
            id: id.clone(),
            path: path.to_owned(),
            digest: digest.to_owned(),
        });
    }
    records.sort();
    Ok(records)
}

/// Borrow the two required string fields from one stored record entry.
fn module_record_fields(
    entry: &toml::Value,
) -> Result<(&str, &str), ModuleManifestFailure> {
    let fields = entry.as_table().ok_or_else(|| {
        ModuleManifestFailure::RecordConflict(
            "module record entry must be a table".to_owned(),
        )
    })?;
    let path =
        fields.get("path").and_then(toml::Value::as_str).ok_or_else(|| {
            ModuleManifestFailure::RecordConflict(
                "module record requires a string path".to_owned(),
            )
        })?;
    let digest = fields
        .get("digest")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            ModuleManifestFailure::RecordConflict(
                "module record requires a string digest".to_owned(),
            )
        })?;
    Ok((path, digest))
}

/// Borrow the required `path` and optional `digest` fields from one
/// declaration entry.
fn module_declaration_fields(
    entry: &toml::Value,
) -> Result<(&str, Option<&str>), ModuleManifestFailure> {
    let fields = entry.as_table().ok_or_else(|| {
        ModuleManifestFailure::RecordConflict(
            "module declaration entry must be a table".to_owned(),
        )
    })?;
    let path =
        fields.get("path").and_then(toml::Value::as_str).ok_or_else(|| {
            ModuleManifestFailure::RecordConflict(
                "module declaration requires a string path".to_owned(),
            )
        })?;
    let digest = match fields.get("digest") {
        None => None,
        Some(toml::Value::String(digest)) => Some(digest.as_str()),
        Some(_) => {
            return Err(ModuleManifestFailure::RecordConflict(
                "module declaration digest must be a string".to_owned(),
            ));
        }
    };
    Ok((path, digest))
}

/// Borrow the optional `[modules.<id>.build]` block from one declaration
/// entry.
///
/// The block is strict: an unknown key is refused rather than ignored, so a
/// field the lock digest does not bind can never sit in the document.
fn module_build_fields(
    entry: &toml::Value,
) -> Result<Option<BuildDeclaration>, ModuleManifestFailure> {
    let fields = entry.as_table().ok_or_else(|| {
        ModuleManifestFailure::RecordConflict(
            "module declaration entry must be a table".to_owned(),
        )
    })?;
    let Some(build) = fields.get("build") else {
        return Ok(None);
    };
    let invalid = |message: &str| {
        ModuleManifestFailure::BuildDeclarationInvalid(message.to_owned())
    };
    let Some(build) = build.as_table() else {
        return Err(invalid("the build entry must be a table"));
    };
    for key in build.keys() {
        if !matches!(
            key.as_str(),
            "recipe" | "toolchain" | "target" | "inputs" | "output"
        ) {
            return Err(invalid("the build entry contains an unknown field"));
        }
    }
    let field = |key: &str| -> Result<&str, ModuleManifestFailure> {
        build.get(key).and_then(toml::Value::as_str).ok_or_else(|| {
            ModuleManifestFailure::BuildDeclarationInvalid(format!(
                "the build entry requires a string {key}"
            ))
        })
    };
    let recipe = field("recipe")?;
    let toolchain = field("toolchain")?;
    let target = field("target")?;
    let Some(inputs) = build.get("inputs") else {
        return Err(invalid("the build entry requires an inputs array"));
    };
    let Some(inputs) = inputs.as_array() else {
        return Err(invalid("the build inputs entry must be an array"));
    };
    if inputs.len() > MAX_LOCK_BUILD_INPUTS {
        return Err(invalid("the build input count exceeds the safety bound"));
    }
    let mut declared_inputs = Vec::with_capacity(inputs.len());
    for input in inputs {
        let Some(input) = input.as_table() else {
            return Err(invalid("each build input must be a table"));
        };
        for key in input.keys() {
            if !matches!(key.as_str(), "path" | "digest") {
                return Err(invalid(
                    "a build input contains an unknown field",
                ));
            }
        }
        let path = input
            .get("path")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| invalid("a build input requires a string path"))?;
        let digest =
            input.get("digest").and_then(toml::Value::as_str).ok_or_else(
                || invalid("a build input requires a string digest"),
            )?;
        declared_inputs.push(BuildInputDeclaration {
            path: path.to_owned(),
            digest: digest.to_owned(),
        });
    }
    let Some(output) = build.get("output") else {
        return Err(invalid("the build entry requires an output table"));
    };
    let Some(output) = output.as_table() else {
        return Err(invalid("the build output entry must be a table"));
    };
    for key in output.keys() {
        if !matches!(key.as_str(), "path" | "digest") {
            return Err(invalid("the build output contains an unknown field"));
        }
    }
    let output_path = output
        .get("path")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| invalid("the build output requires a string path"))?;
    let output_digest = output
        .get("digest")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| invalid("the build output requires a string digest"))?;
    Ok(Some(BuildDeclaration {
        recipe: recipe.to_owned(),
        toolchain: toolchain.to_owned(),
        target: target.to_owned(),
        inputs: declared_inputs,
        output_path: output_path.to_owned(),
        output_digest: output_digest.to_owned(),
    }))
}

fn is_build_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_LOCK_PATH_BYTES
        && !path.chars().any(char::is_control)
        && !path.contains(':')
        && !path.contains('\\')
        && siralos_core::workspace::path::validate_relative_path(path).is_ok()
}

/// Validate one declared build identity's bounded shape.
///
/// The conversion owns every rule, so parse time and lock time cannot drift:
/// this is the same check, run earlier so a bad declaration never becomes a
/// `ModuleDeclaration`.
fn validate_build(
    build: &BuildDeclaration,
) -> Result<(), ModuleManifestFailure> {
    LockBuildIdentity::try_from(build).map(|_identity| ())
}

/// Convert one parsed declaration into the lock's identity shape.
///
/// This is the single conversion: it owns the `sha256:` prefix strip and the
/// shape checks, so no caller re-implements them.
///
/// The declaration layer is deliberately stricter than the lock's own path
/// rule: it also refuses `:` and `\\` because the declaration is untrusted
/// text that becomes an operating-system path, while the lock only has to
/// round-trip a path it was handed.
impl TryFrom<&BuildDeclaration> for LockBuildIdentity {
    type Error = ModuleManifestFailure;

    fn try_from(
        build: &BuildDeclaration,
    ) -> Result<Self, ModuleManifestFailure> {
        let invalid = |message: String| {
            ModuleManifestFailure::BuildDeclarationInvalid(message)
        };
        for (value, name) in [
            (&build.recipe, "recipe"),
            (&build.toolchain, "toolchain"),
            (&build.target, "target"),
        ] {
            if value.is_empty()
                || value.len() > MAX_LOCK_BUILD_FIELD_BYTES
                || value.chars().any(char::is_control)
            {
                return Err(invalid(format!(
                    "the build {name} must be 1..={MAX_LOCK_BUILD_FIELD_BYTES} bytes without controls"
                )));
            }
        }
        if build.inputs.len() > MAX_LOCK_BUILD_INPUTS {
            return Err(invalid(
                "the build input count exceeds the safety bound".to_owned(),
            ));
        }
        let strip = |digest: &str| -> Option<String> {
            digest
                .strip_prefix("sha256:")
                .and_then(|hex| is_hex64(hex).then(|| hex.to_owned()))
        };
        let mut inputs = Vec::with_capacity(build.inputs.len());
        for (index, input) in build.inputs.iter().enumerate() {
            if !is_build_path(&input.path) {
                return Err(invalid(
                    "a build input path must be a bounded workspace-relative path"
                        .to_owned(),
                ));
            }
            let Some(digest) = strip(&input.digest) else {
                return Err(invalid(
                    "a build input digest must be spelled sha256:<64 lowercase hex>"
                        .to_owned(),
                ));
            };
            if build.inputs[..index]
                .iter()
                .any(|earlier| earlier.path == input.path)
            {
                return Err(invalid(format!(
                    "the build declares input path {} more than once",
                    input.path
                )));
            }
            inputs.push(LockBuildInput { path: input.path.clone(), digest });
        }
        if !is_build_path(&build.output_path) {
            return Err(invalid(
                "the build output path must be a bounded workspace-relative path"
                    .to_owned(),
            ));
        }
        let Some(output_digest) = strip(&build.output_digest) else {
            return Err(invalid(
                "the build output digest must be spelled sha256:<64 lowercase hex>"
                    .to_owned(),
            ));
        };
        if build.inputs.iter().any(|input| input.path == build.output_path) {
            return Err(invalid(
                "the build output must not also be one of its inputs"
                    .to_owned(),
            ));
        }
        Ok(LockBuildIdentity {
            module_id: String::new(),
            recipe: build.recipe.clone(),
            toolchain: build.toolchain.clone(),
            target: build.target.clone(),
            inputs,
            output_path: build.output_path.clone(),
            output_digest,
        })
    }
}

/// Validate one declaration's bounded shape without resolving it.
fn validate_declaration(
    id: &str,
    path: &str,
    digest: Option<&str>,
) -> Result<(), ModuleManifestFailure> {
    ModulePackageId::parse(id).map_err(|_| {
        ModuleManifestFailure::RecordConflict(
            "module declaration id is invalid".to_owned(),
        )
    })?;
    let path_ok = path.len() <= MAX_MODULE_FIELD_BYTES
        && !path.chars().any(char::is_control)
        && !path.contains(':')
        && !path.contains('\\')
        && siralos_core::workspace::path::validate_relative_path(path).is_ok()
        && !is_model_protected_workspace_path(path);
    let digest_ok = digest.is_none_or(|digest| {
        digest.len() == "sha256:".len() + 64
            && digest.starts_with("sha256:")
            && is_hex64(&digest["sha256:".len()..])
    });
    if !path_ok || !digest_ok {
        return Err(ModuleManifestFailure::RecordConflict(
            "module declaration has an invalid path or digest".to_owned(),
        ));
    }
    Ok(())
}

/// Validate one record's bounded shape without resolving or rendering it.
fn validate_record(
    id: &str,
    path: &str,
    digest: &str,
) -> Result<(), ModuleManifestFailure> {
    ModulePackageId::parse(id).map_err(|_| {
        ModuleManifestFailure::RecordConflict(
            "module record id is invalid".to_owned(),
        )
    })?;
    let path_ok = path.len() <= MAX_MODULE_FIELD_BYTES
        && !path.chars().any(char::is_control)
        && !path.contains(':')
        && !path.contains('\\')
        && siralos_core::workspace::path::validate_relative_path(path).is_ok()
        && !is_model_protected_workspace_path(path);
    let digest_ok = digest.len() == "sha256:".len() + 64
        && digest.starts_with("sha256:")
        && is_hex64(&digest["sha256:".len()..]);
    if !path_ok || !digest_ok {
        return Err(ModuleManifestFailure::RecordConflict(
            "module record has an invalid path or digest".to_owned(),
        ));
    }
    Ok(())
}

fn validate_module_table(
    modules: &toml::Table,
) -> Result<(), ModuleManifestFailure> {
    if modules.len() > MAX_MODULE_RECORDS {
        return Err(ModuleManifestFailure::RecordConflict(
            "module record count exceeds the safety bound".to_owned(),
        ));
    }
    for (id, entry) in modules {
        // Existing entries are declarations the loader accepts, so a
        // digest may be omitted. The incoming record is validated as a
        // strict record by `record_module` before this check.
        let (path, digest) = module_declaration_fields(entry)?;
        validate_declaration(id, path, digest)?;
    }
    Ok(())
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Read one bounded, UTF-8 file. A missing file yields `None`; a
/// symlink or non-regular file is a typed refusal (the caller never
/// writes through a substituted pathname).
fn read_record_text(
    path: &Path,
) -> Result<Option<String>, ModuleManifestFailure> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(_error) => {
            return Err(ModuleManifestFailure::RecordIo(
                "siralos.toml is unreadable".to_owned(),
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ModuleManifestFailure::RecordConflict(
            "siralos.toml must be a regular file; refusing symlink or special file"
                .to_owned(),
        ));
    }
    match read_complete_file_bounded(path, MAX_SIRALOS_TOML_BYTES) {
        BoundedFileRead::Complete(bytes) => {
            String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| ModuleManifestFailure::ManifestNotUtf8)
        }
        BoundedFileRead::TooLarge => Err(ModuleManifestFailure::RecordIo(
            "siralos.toml exceeds the byte bound".to_owned(),
        )),
        BoundedFileRead::NotReadable => Err(ModuleManifestFailure::RecordConflict(
            "siralos.toml must be a regular file; refusing symlink or special file"
                .to_owned(),
        )),
        BoundedFileRead::IoError(_error) => Err(ModuleManifestFailure::RecordIo(
            "siralos.toml is unreadable".to_owned(),
        )),
    }
}

/// Write the module record document atomically against the exact source
/// revision. An existing target is committed only when its SHA-256 still
/// matches; an initially absent target must still be absent at commit.
///
/// The document is staged with [`crate::atomic::stage_atomic`] and swapped in
/// with [`crate::atomic::StagedWrite::commit_if_digest`] or
/// [`crate::atomic::StagedWrite::commit_if_absent`]. The target is never opened
/// for write: either commit refuses a symlink or special-file target before the
/// swap, so such a target is refused rather than followed or replaced. Any
/// failure removes the staged file.
fn write_record_document(
    root: &Path,
    document: &toml::Table,
    expected_digest: Option<&str>,
) -> Result<(), ModuleManifestFailure> {
    let serialized = toml::to_string(document).map_err(|_| {
        ModuleManifestFailure::RecordIo(
            "siralos.toml could not be serialized".to_owned(),
        )
    })?;
    if serialized.len() > MAX_SIRALOS_TOML_BYTES {
        return Err(ModuleManifestFailure::RecordConflict(
            "serialized module record document exceeds the byte bound"
                .to_owned(),
        ));
    }
    let staged = crate::atomic::stage_atomic(
        root,
        SIRALOS_TOML_FILE_NAME,
        &format!("{MUTATION_TEMP_PREFIX}siralos-toml"),
        serialized.as_bytes(),
        None,
    )
    .map_err(|error| match error {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile { .. } => {
            ModuleManifestFailure::RecordConflict(
                "siralos.toml must be a regular file; refusing symlink or special file"
                    .to_owned(),
            )
        }
        _ => ModuleManifestFailure::RecordIo(
            "siralos.toml could not be staged".to_owned(),
        ),
    })?;
    let commit = match expected_digest {
        Some(expected_digest) => staged.commit_if_digest(expected_digest),
        None => staged.commit_if_absent(),
    };
    commit.map_err(|error| match error {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile { .. } => {
            ModuleManifestFailure::RecordConflict(
                "siralos.toml must be a regular file; refusing symlink or special file"
                    .to_owned(),
            )
        }
        crate::atomic::AtomicWriteFailure::TargetChanged { .. } => {
            ModuleManifestFailure::RecordConflict(
                "siralos.toml changed before replacement".to_owned(),
            )
        }
        _ => ModuleManifestFailure::RecordIo(
            "siralos.toml could not be replaced".to_owned(),
        ),
    })?;
    Ok(())
}

/// One prepared in-place workspace module-record update.
///
/// `bytes` is the complete replacement document. `expected_digest` is the
/// SHA-256 of the exact source bytes it was derived from, so the caller's
/// atomic commit can refuse a document that changed after it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedModuleRecordUpdate {
    bytes: Vec<u8>,
    expected_digest: String,
}

impl PreparedModuleRecordUpdate {
    /// The complete replacement bytes.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The SHA-256 of the source document these bytes replace.
    pub(crate) fn expected_digest(&self) -> &str {
        &self.expected_digest
    }
}

/// Prepare an in-place digest update for one existing module record.
///
/// The document is read through the same bounded, no-symlink reader the add
/// path uses, the target record must exist and carry `path` and `digest`
/// fields, and only that one `digest` value changes: every other table, module,
/// and build declaration is preserved structurally. An equal digest yields
/// `Ok(None)`, so a caller can leave the file byte-identical.
///
/// # Errors
///
/// Returns RECORD_IO when `siralos.toml` is absent or unreadable,
/// RECORD_CONFLICT when the document or the target record is not a shape this
/// writer may edit, and MANIFEST_NOT_UTF8 when the document is not UTF-8.
pub(crate) fn prepare_module_digest_update(
    root: &Path,
    id: &str,
    digest: &str,
) -> Result<Option<PreparedModuleRecordUpdate>, ModuleManifestFailure> {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let text = read_record_text(&path)?.ok_or_else(|| {
        ModuleManifestFailure::RecordIo(
            "siralos.toml is required to update a module record".to_owned(),
        )
    })?;
    let mut document: toml::Table = toml::from_str(&text).map_err(|_| {
        ModuleManifestFailure::RecordConflict(
            "siralos.toml does not parse".to_owned(),
        )
    })?;
    let modules = match document.remove("modules") {
        Some(toml::Value::Table(modules)) => modules,
        None => {
            return Err(ModuleManifestFailure::RecordConflict(
                "siralos.toml names no modules".to_owned(),
            ));
        }
        Some(_) => {
            return Err(ModuleManifestFailure::RecordConflict(
                "[modules] must be a table".to_owned(),
            ));
        }
    };
    let Some(entry) = modules.get(id).and_then(toml::Value::as_table) else {
        return Err(ModuleManifestFailure::RecordConflict(
            "the module record does not exist".to_owned(),
        ));
    };
    let stored_path =
        entry.get("path").and_then(toml::Value::as_str).ok_or_else(|| {
            ModuleManifestFailure::RecordConflict(
                "module record requires a string path".to_owned(),
            )
        })?;
    let stored_digest = entry
        .get("digest")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            ModuleManifestFailure::RecordConflict(
                "module record requires a string digest".to_owned(),
            )
        })?;
    if stored_digest == digest {
        return Ok(None);
    }
    validate_record(id, stored_path, digest)?;
    let mut modules = modules;
    let Some(toml::Value::Table(mut entry)) = modules.remove(id) else {
        return Err(ModuleManifestFailure::RecordConflict(
            "the module record is not a table".to_owned(),
        ));
    };
    entry.insert("digest".to_owned(), toml::Value::String(digest.to_owned()));
    modules.insert(id.to_owned(), toml::Value::Table(entry));
    document.insert("modules".to_owned(), toml::Value::Table(modules));
    let bytes = toml::to_string(&toml::Value::Table(document))
        .map_err(|_| {
            ModuleManifestFailure::RecordIo(
                "siralos.toml could not be serialized".to_owned(),
            )
        })?
        .into_bytes();
    if bytes.len() > MAX_SIRALOS_TOML_BYTES {
        return Err(ModuleManifestFailure::RecordConflict(
            "serialized module record document exceeds the byte bound"
                .to_owned(),
        ));
    }
    Ok(Some(PreparedModuleRecordUpdate {
        bytes,
        expected_digest: sha256_hex(text.as_bytes()),
    }))
}

/// Merge one module record into the workspace `siralos.toml`,
/// preserving every other section and record (structurally; comments
/// and original formatting are not preserved by the TOML round-trip).
/// The incoming record and existing module table must satisfy the record
/// count and field bounds before any merge or serialization. Creating the
/// file when absent is fine; an existing record under the same id with a
/// different package identity conflicts (typed refusal, no write).
pub fn record_module(
    root: &Path,
    record: &ModuleRecord,
) -> Result<(), ModuleManifestFailure> {
    validate_record(&record.id, &record.path, &record.digest)?;
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let source = read_record_text(&path)?;
    let expected_digest =
        source.as_ref().map(|text| sha256_hex(text.as_bytes()));
    let text = source.unwrap_or_default();
    let mut document: toml::Table = if text.trim().is_empty() {
        toml::Table::new()
    } else {
        toml::from_str(&text).map_err(|_| {
            // Fail closed on any parse error of a pre-existing file:
            // never silently rewrite an unparseable record file.
            ModuleManifestFailure::RecordConflict(
                "siralos.toml does not parse".to_owned(),
            )
        })?
    };
    // The root module-record table is independent from every other root
    // table; remove only this exact key before validating and merging it.
    let modules = match document.remove("modules") {
        None => toml::Table::new(),
        Some(toml::Value::Table(modules)) => modules,
        Some(_) => {
            return Err(ModuleManifestFailure::RecordConflict(
                "[modules] must be a table".to_owned(),
            ));
        }
    };
    validate_module_table(&modules)?;
    if modules.len() >= MAX_MODULE_RECORDS && !modules.contains_key(&record.id)
    {
        return Err(ModuleManifestFailure::RecordConflict(
            "module record count exceeds the safety bound".to_owned(),
        ));
    }
    let conflict = match modules.get(&record.id) {
        None => false,
        Some(toml::Value::Table(existing)) => {
            let same_path = existing
                .get("path")
                .and_then(toml::Value::as_str)
                .is_some_and(|value| value == record.path);
            let same_digest = existing
                .get("digest")
                .and_then(toml::Value::as_str)
                .is_some_and(|value| value == record.digest);
            !(same_path && same_digest)
        }
        Some(_) => true,
    };
    if conflict {
        return Err(ModuleManifestFailure::RecordConflict(
            "module is already recorded with a different identity".to_owned(),
        ));
    }
    let mut modules = modules;
    let mut entry = toml::Table::new();
    entry.insert("path".to_owned(), toml::Value::String(record.path.clone()));
    entry.insert(
        "digest".to_owned(),
        toml::Value::String(record.digest.clone()),
    );
    modules.insert(record.id.clone(), toml::Value::Table(entry));
    document.insert("modules".to_owned(), toml::Value::Table(modules));
    write_record_document(root, &document, expected_digest.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{create_dir_all, read, remove_dir_all, write};
    use std::time::{SystemTime, UNIX_EPOCH};

    const ABI: &str = "siralos:domain-abi@1.0.0";

    fn workspace() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "siralos-module-tests-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        create_dir_all(&path).expect("temp root");
        path
    }

    fn digest_hex(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn document_with_module_count(count: usize) -> String {
        let mut document =
            String::from("[note]\nplugins = [\"selected\"]\n\n");
        for index in 0..count {
            document.push_str(&format!(
                "[modules.module{index:03}]\npath = \"plugins/plugin{index:03}\"\ndigest = \"sha256:{}\"\n",
                digest_hex((index % 256) as u8),
            ));
        }
        document
    }

    fn manifest_text(
        id: &str,
        digest: &str,
        abi: &str,
        component: Option<&str>,
    ) -> String {
        let component = match component {
            Some(name) => format!("component = \"{name}\"\n"),
            None => String::new(),
        };
        format!(
            "id = \"{id}\"\ndigest = \"{digest}\"\nabi = \"{abi}\"\n{component}"
        )
    }

    const UNSAFE_PLUGIN_RECORD_PATHS: &[&str] = &[
        "../private-plugin-marker",
        "plugins/../private-plugin-marker",
        "plugins/private-plugin-marker/..",
        "AGENTS.md",
        "nested/AGENTS.md",
        ".siralos/private-plugin-marker",
        "nested/.siralos/private-plugin-marker",
    ];

    fn module_record_document(path: &str) -> String {
        format!(
            "[modules.godot]\npath = \"{path}\"\ndigest = \"sha256:{}\"\n",
            digest_hex(0x42),
        )
    }

    fn assert_generic_record_rejections(
        outcomes: Vec<(&'static str, Result<(), ModuleManifestFailure>)>,
    ) {
        let observed = outcomes
            .iter()
            .map(|(path, result)| match result {
                Ok(()) => format!("{path}: accepted"),
                Err(failure) => {
                    format!("{path}: {failure} (code {})", failure.code())
                }
            })
            .collect::<Vec<_>>();
        assert!(
            outcomes.iter().all(|(_, result)| result.is_err()),
            "every unsafe module record path must be rejected: {observed:#?}",
        );

        for (path, result) in outcomes {
            let failure = result.expect_err("unsafe record path was rejected");
            assert_eq!(failure.code(), "RECORD_CONFLICT");
            let diagnostic = failure.to_string();
            for marker in
                ["..", "AGENTS.md", ".siralos", "private-plugin-marker"]
            {
                assert!(
                    !diagnostic.contains(marker),
                    "diagnostic echoed {marker:?} for {path:?}: {diagnostic}",
                );
            }
        }
    }

    #[test]
    fn load_manifest_accepts_valid_manifest() {
        let temp = workspace();
        create_dir_all(temp.join("plugins/godot")).unwrap();
        let manifest_path =
            temp.join("plugins/godot").join(MODULE_MANIFEST_FILE_NAME);
        write(
            &manifest_path,
            manifest_text(
                "godot",
                &digest_hex(0xab),
                ABI,
                Some("godot.component.wasm"),
            ),
        )
        .expect("write manifest");
        create_dir_all(temp.join("plugins/godot")).expect("folder");
        write(temp.join("plugins/godot/godot.component.wasm"), b"any bytes")
            .expect("component");
        let manifest = load_manifest(&temp, &temp.join("plugins/godot"));
        assert!(manifest.is_ok(), "{manifest:?}");
        let manifest = manifest.expect("loads");
        assert_eq!(manifest.package().id().as_str(), "godot");
        assert_eq!(manifest.package().digest().as_str(), &digest_hex(0xab));
        assert!(manifest.component().is_some());
        let debug = format!("{manifest:?}");
        assert!(!debug.contains("godot"));
        assert!(debug.contains("<redacted>"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_refuses_folders_outside_the_workspace() {
        let temp = workspace();
        let outside = workspace();
        write(
            outside.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", &digest_hex(0xab), ABI, None),
        )
        .expect("write manifest outside");
        // A caller cannot use the public loader to read a manifest that is not
        // inside the declared workspace root.
        let failure = load_manifest(&temp, &outside).unwrap_err();
        assert_eq!(failure.code(), "MANIFEST_INVALID");
        let escape =
            Path::new("..").join(outside.file_name().unwrap_or_default());
        let failure = load_manifest(&temp, &escape).unwrap_err();
        assert_eq!(failure.code(), "MANIFEST_INVALID");
        let _ = remove_dir_all(temp);
        let _ = remove_dir_all(outside);
    }

    fn non_unicode_component() -> std::ffi::OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![b'x', 0xff])
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0x0078u16, 0xD800u16])
        }
    }

    #[test]
    fn workspace_relative_refuses_a_non_unicode_folder_path() {
        let temp = workspace();
        let invalid = temp.join(non_unicode_component());
        create_dir_all(&invalid).expect("non-unicode folder");

        let failure = workspace_relative(&temp, &invalid)
            .expect_err("a non-Unicode folder path is refused");

        match &failure {
            ModuleManifestFailure::ComponentUnusable(reason) => {
                assert_eq!(reason, "picked folder path is not valid UTF-8");
                assert!(
                    !reason.contains(&temp.to_string_lossy().to_string()),
                    "the refusal stays path-free: {reason}"
                );
            }
            other => panic!("unexpected failure: {other:?}"),
        }
        assert_eq!(failure.code(), "COMPONENT_UNUSABLE");
        let valid = temp.join("plugins").join("godot");
        create_dir_all(&valid).expect("valid folder");
        assert_eq!(
            workspace_relative(&temp, &valid).expect("valid relative"),
            "plugins/godot"
        );
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_detects_missing_manifest() {
        let temp = workspace();
        let manifest = load_manifest(&temp, &temp);
        assert_eq!(
            manifest.unwrap_err(),
            ModuleManifestFailure::ManifestNotReadable
        );
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_rejects_invalid_digest() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", "not-a-digest", ABI, None),
        )
        .expect("write manifest");
        let failure = load_manifest(&temp, &temp).unwrap_err();
        assert_eq!(failure.code(), "MANIFEST_INVALID");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn manifest_and_record_documents_reject_non_utf8() {
        let temp = workspace();
        std::fs::write(temp.join(MODULE_MANIFEST_FILE_NAME), [0xff])
            .expect("write manifest");
        assert_eq!(
            load_manifest(&temp, &temp).expect_err("manifest refused"),
            ModuleManifestFailure::ManifestNotUtf8,
        );

        std::fs::write(temp.join(SIRALOS_TOML_FILE_NAME), [0xff])
            .expect("write record document");
        assert_eq!(
            load_module_records(&temp).expect_err("record document refused"),
            ModuleManifestFailure::ManifestNotUtf8,
        );
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x42)),
        };
        assert_eq!(
            record_module(&temp, &record).expect_err("write refused"),
            ModuleManifestFailure::ManifestNotUtf8,
        );
        assert_eq!(
            std::fs::read(temp.join(SIRALOS_TOML_FILE_NAME)).expect("read"),
            [0xff],
        );
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_rejects_control_characters_in_component_path() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text(
                "godot",
                &digest_hex(0xab),
                ABI,
                Some(r"\u0007component.wasm"),
            ),
        )
        .expect("write manifest");

        let failure = load_manifest(&temp, &temp)
            .expect_err("control character must be rejected");

        assert_eq!(failure.code(), "MANIFEST_INVALID");
        assert!(!failure.to_string().contains("component.wasm"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_rejects_parent_component_paths_generically() {
        let temp = workspace();
        for component in ["..", "../outside", r"nested\\component.wasm"] {
            write(
                temp.join(MODULE_MANIFEST_FILE_NAME),
                manifest_text(
                    "godot",
                    &digest_hex(0xab),
                    ABI,
                    Some(component),
                ),
            )
            .expect("write manifest");

            let failure = load_manifest(&temp, &temp)
                .expect_err("parent component path must be rejected");
            assert_eq!(
                failure.code(),
                "MANIFEST_INVALID",
                "component {component:?}",
            );
            let diagnostic = failure.to_string();
            for marker in
                ["..", "outside", "nested", "component.wasm", "godot"]
            {
                assert!(
                    !diagnostic.contains(marker),
                    "diagnostic echoed {marker:?} for {component:?}: \
                     {diagnostic}",
                );
            }
        }
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_manifest_ignores_unknown_keys() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            format!(
                "id = \"godot\"\ndigest = \"{}\"\nabi = \"{ABI}\"\nunknown = 42\n",
                digest_hex(0x01)
            ),
        )
        .expect("write manifest");
        assert!(load_manifest(&temp, &temp).is_ok());
        let _ = remove_dir_all(temp);
    }

    fn ui_manifest_text(specs: &str) -> String {
        format!(
            "id = \"godot\"\ndigest = \"{}\"\nabi = \"{ABI}\"\ncapabilities = [\"workspace-read\"]\n{specs}",
            digest_hex(0x01)
        )
    }

    const UI_ONE_SPEC: &str = "[ui]\n[[ui.components]]\nid = \"panel-one\"\ntitle = \"One\"\nfeed = \"tools.catalog\"\nenabled = true\nplacement = \"tab\"\nmax_rows = 20\nmax_cols = 60\n";

    #[test]
    fn manifest_ui_section_parses_validated_specs() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            ui_manifest_text(&format!(
                "{UI_ONE_SPEC}[[ui.components]]\nid = \"panel-two\"\ntitle = \"Two\"\nfeed = \"workspace.list\"\nplacement = \"cell:0,0\"\n"
            )),
        )
        .expect("write manifest");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        let specs = manifest.ui_specs();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].id(), "panel-one");
        assert_eq!(specs[0].title(), "One");
        assert!(specs[0].enabled());
        assert_eq!(specs[1].id(), "panel-two");
        // Defaults apply where the manifest omits keys.
        assert!(specs[1].enabled());
        assert_eq!(specs[1].max_rows(), 20);
        assert_eq!(specs[1].max_cols(), 60);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn manifest_without_ui_section_has_no_specs() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", &digest_hex(0x01), ABI, None),
        )
        .expect("write manifest");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        assert!(manifest.ui_specs().is_empty());
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn manifest_ui_section_refusals_are_typed() {
        let temp = workspace();
        let cases = [
            // Nine specs exceed the per-manifest bound.
            ("oversized", "[ui]\n".to_owned() + &"[[ui.components]]\nid = \"x\"\ntitle = \"x\"\nfeed = \"tools.catalog\"\nplacement = \"tab\"\n".repeat(9)),
            // Unknown feed.
            (
                "feed",
                format!(
                    "{UI_ONE_SPEC}[[ui.components]]\nid = \"bad\"\ntitle = \"b\"\nfeed = \"nope\"\nplacement = \"tab\"\n"
                ),
            ),
            // Unknown entry key.
            (
                "keys",
                format!(
                    "{UI_ONE_SPEC}[[ui.components]]\nid = \"bad\"\ntitle = \"b\"\nfeed = \"tools.catalog\"\nplacement = \"tab\"\nfuture = 1\n"
                ),
            ),
            // Non-table entries.
            (
                "entries",
                "[ui]\ncomponents = [42]\n".to_owned(),
            ),
            // Non-array components.
            ("array", "[ui]\ncomponents = 42\n".to_owned()),
        ];
        for (label, specs) in cases {
            write(
                temp.join(MODULE_MANIFEST_FILE_NAME),
                ui_manifest_text(&specs),
            )
            .expect("write manifest");
            assert_eq!(
                load_manifest(&temp, &temp).expect_err("must refuse").code(),
                "MANIFEST_INVALID",
                "{label}"
            );
        }
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn component_digest_mismatch_is_typed() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", &digest_hex(0xab), ABI, Some("c.wasm")),
        )
        .expect("write manifest");
        write(temp.join("c.wasm"), b"component bytes").expect("component");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        let failure = verify_component(&manifest).unwrap_err();
        assert_eq!(failure.code(), "COMPONENT_DIGEST_MISMATCH");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn component_unreadable_is_typed() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text(
                "godot",
                &digest_hex(0xab),
                ABI,
                Some("missing.wasm"),
            ),
        )
        .expect("write manifest");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        let failure = verify_component(&manifest).unwrap_err();
        assert_eq!(failure.code(), "COMPONENT_UNUSABLE");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn install_module_record_conflict_precedes_missing_component() {
        let temp = workspace();
        let folder = temp.join("plugins/godot");
        create_dir_all(&folder).expect("module folder");
        let component_path = folder.join("missing.wasm");
        let candidate_digest = digest_hex(0xab);
        write(
            folder.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text(
                "godot",
                &candidate_digest,
                ABI,
                Some("missing.wasm"),
            ),
        )
        .expect("candidate manifest");
        let manifest =
            load_manifest(&temp, &folder).expect("candidate manifest loads");
        assert!(!component_path.exists());

        let existing_digest = digest_hex(0xcd);
        let existing = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/other".to_owned(),
            digest: format!("sha256:{existing_digest}"),
        };
        record_module(&temp, &existing).expect("existing record");
        let record_path = temp.join(SIRALOS_TOML_FILE_NAME);
        let original_record =
            read(&record_path).expect("read existing record");

        let failure = install_module(&manifest, &temp, &folder)
            .expect_err("persisted conflict must win over missing component");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert_ne!(failure.code(), "COMPONENT_UNUSABLE");
        let diagnostic = failure.to_string();
        for marker in [
            "godot",
            "plugins/godot",
            "plugins/other",
            "missing.wasm",
            existing_digest.as_str(),
            candidate_digest.as_str(),
        ] {
            assert!(
                !diagnostic.contains(marker),
                "diagnostic echoed {marker:?}: {diagnostic}",
            );
        }
        assert_eq!(read(record_path).expect("reread record"), original_record);
        assert!(!component_path.exists());
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn component_without_declared_path_passes_verification() {
        let temp = workspace();
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", &digest_hex(0xab), ABI, None),
        )
        .expect("write manifest");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        assert!(verify_component(&manifest).is_ok());
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn component_digest_match_verifies() {
        let temp = workspace();
        let bytes = b"exact component bytes".to_vec();
        let digest = sha256_hex(&bytes);
        write(
            temp.join(MODULE_MANIFEST_FILE_NAME),
            manifest_text("godot", &digest, ABI, Some("c.wasm")),
        )
        .expect("write manifest");
        write(temp.join("c.wasm"), &bytes).expect("component");
        let manifest = load_manifest(&temp, &temp).expect("manifest loads");
        assert!(verify_component(&manifest).is_ok());
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn module_records_load_from_missing_file_as_empty() {
        let temp = workspace();
        let records = load_module_records(&temp).expect("loads");
        assert!(records.is_empty());
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn declarations_allow_omitted_digest_and_isolate_entry_failures() {
        let temp = workspace();
        create_dir_all(temp.join("plugins/good")).expect("good folder");
        write(
            temp.join("plugins/good/module-manifest.toml"),
            manifest_text("good", &digest_hex(0x11), ABI, None),
        )
        .expect("good manifest");
        write(
            temp.join("siralos.toml"),
            "[modules.good]\npath = \"plugins/good\"\n\n[modules.bad]\npath = \"../escape\"\n\n[modules.typed]\npath = \"plugins/typed\"\ndigest = 7\n",
        )
        .expect("declarations");

        let loaded =
            load_module_declarations(&temp).expect("load declarations");
        assert_eq!(loaded.declarations.len(), 1);
        assert_eq!(loaded.declarations[0].id, "good");
        assert_eq!(loaded.declarations[0].digest, None);
        let failed_ids: Vec<&str> = loaded
            .failures
            .iter()
            .map(|failure| failure.id.as_str())
            .collect();
        assert_eq!(failed_ids, vec!["bad", "typed"]);

        let resolved =
            resolve_module_declaration(&temp, &loaded.declarations[0])
                .expect("manifest digest resolves the record");
        assert_eq!(
            resolved.record.digest,
            format!("sha256:{}", digest_hex(0x11))
        );
        assert_eq!(resolved.record.path, "plugins/good");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn declaration_digest_mismatch_is_typed_before_apply() {
        let temp = workspace();
        create_dir_all(temp.join("plugins/good")).expect("good folder");
        write(
            temp.join("plugins/good/module-manifest.toml"),
            manifest_text("good", &digest_hex(0x22), ABI, None),
        )
        .expect("good manifest");
        let declaration = ModuleDeclaration {
            id: "good".to_owned(),
            path: "plugins/good".to_owned(),
            digest: Some(format!("sha256:{}", digest_hex(0x33))),
            build: None,
        };
        let failure = resolve_module_declaration(&temp, &declaration)
            .expect_err("a pinned digest must match the manifest");
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_and_reread_roundtrip() {
        let temp = workspace();
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0xcd)),
        };
        record_module(&temp, &record).expect("records");
        let records = load_module_records(&temp).expect("loads");
        assert_eq!(records, vec![record]);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_preserves_unrelated_sections() {
        let temp = workspace();
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            "[unrelated]\nkey = \"kept\"\ntitle = \"other\"\n",
        )
        .expect("write");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        record_module(&temp, &record).expect("records");
        let text = std::fs::read_to_string(temp.join(SIRALOS_TOML_FILE_NAME))
            .expect("read");
        assert!(text.contains("key = \"kept\""));
        assert!(text.contains("[modules.godot]"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_preserves_independent_sibling_tables() {
        let temp = workspace();
        // S3.2/S3.3: the closed document keys are top-level tables beside the
        // module records, and every sibling table must survive an unrelated
        // module record write byte-for-byte in meaning.
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            "[context]\nkind = \"live\"\n\n[note]\nkept = [\"selected\"]\n\n[modules.existing]\npath = \"plugins/existing\"\ndigest = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        )
        .expect("write");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0xcd)),
        };

        record_module(&temp, &record).expect("records");

        let text = std::fs::read_to_string(temp.join(SIRALOS_TOML_FILE_NAME))
            .expect("read");
        let document: toml::Table = toml::from_str(&text).expect("valid TOML");
        let note = document
            .get("note")
            .and_then(toml::Value::as_table)
            .expect("sibling table");
        let kept = note
            .get("kept")
            .and_then(toml::Value::as_array)
            .expect("sibling array");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].as_str(), Some("selected"));
        assert_eq!(
            document
                .get("context")
                .and_then(toml::Value::as_table)
                .and_then(|context| context.get("kind"))
                .and_then(toml::Value::as_str),
            Some("live"),
        );
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_rejects_invalid_fields_before_writing() {
        let temp = workspace();
        let records = [
            ModuleRecord {
                id: "UPPER-case".to_owned(),
                path: "plugins/godot".to_owned(),
                digest: format!("sha256:{}", digest_hex(0x01)),
            },
            ModuleRecord {
                id: "godot".to_owned(),
                path: "a".repeat(MAX_MODULE_FIELD_BYTES + 1),
                digest: format!("sha256:{}", digest_hex(0x01)),
            },
            ModuleRecord {
                id: "godot".to_owned(),
                path: "plugins/\u{0007}godot".to_owned(),
                digest: format!("sha256:{}", digest_hex(0x01)),
            },
            ModuleRecord {
                id: "godot".to_owned(),
                path: "plugins/godot".to_owned(),
                digest: "not-a-digest".to_owned(),
            },
        ];

        for record in records {
            let failure = record_module(&temp, &record).expect_err("refused");
            assert_eq!(failure.code(), "RECORD_CONFLICT");
            assert!(!temp.join(SIRALOS_TOML_FILE_NAME).exists());
        }
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_rejects_module_count_over_limit_before_rewrite() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let original = document_with_module_count(MAX_MODULE_RECORDS);
        write(&path, &original).expect("write");
        let record = ModuleRecord {
            id: "plugin999".to_owned(),
            path: "plugins/plugin999".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x99)),
        };

        let failure = record_module(&temp, &record).expect_err("refused");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert!(!failure.to_string().contains("plugin999"));
        assert!(!failure.to_string().contains("plugins/plugin999"));
        assert_eq!(std::fs::read_to_string(path).expect("read"), original);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_write_refuses_serialized_document_over_byte_bound() {
        let temp = workspace();
        let mut note = toml::Table::new();
        note.insert(
            "padding".to_owned(),
            toml::Value::String("a".repeat(MAX_SIRALOS_TOML_BYTES + 1)),
        );
        let mut document = toml::Table::new();
        document.insert("note".to_owned(), toml::Value::Table(note));

        let failure = write_record_document(&temp, &document, None)
            .expect_err("refused");

        match &failure {
            ModuleManifestFailure::RecordConflict(reason) => {
                assert!(reason.contains("serialized"));
            }
            other => panic!("unexpected failure: {other:?}"),
        }
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert!(!temp.join(SIRALOS_TOML_FILE_NAME).exists());
        assert_eq!(std::fs::read_dir(&temp).expect("entries").count(), 0);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_write_refuses_stale_source_digest() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let original = "[note]\nname = \"before\"\n";
        write(&path, original).expect("write original");
        let expected_digest = sha256_hex(original.as_bytes());
        let concurrent = "[note]\nname = \"concurrent\"\n";
        write(&path, concurrent).expect("write concurrent");
        let document: toml::Table =
            toml::from_str(concurrent).expect("valid TOML");

        let failure =
            write_record_document(&temp, &document, Some(&expected_digest))
                .expect_err("stale source refused");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), concurrent,);
        assert_eq!(std::fs::read_dir(&temp).expect("entries").count(), 1);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_write_refuses_target_that_appears() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let concurrent = "[note]\nname = \"concurrent\"\n";
        write(&path, concurrent).expect("write concurrent");
        let replacement: toml::Table =
            toml::from_str("[note]\nname = \"replacement\"\n")
                .expect("valid TOML");

        let failure = write_record_document(&temp, &replacement, None)
            .expect_err("refused");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), concurrent,);
        assert_eq!(std::fs::read_dir(&temp).expect("entries").count(), 1);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_diagnostics_do_not_echo_toml_id_or_path() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        let debug = format!("{record:?}");
        assert!(!debug.contains("godot"));
        assert!(!debug.contains("plugins/godot"));
        assert!(debug.contains("<redacted>"));

        write(&path, "private_marker = ???\n").expect("write malformed TOML");
        let diagnostic =
            record_module(&temp, &record).expect_err("refused").to_string();
        assert!(!diagnostic.contains("private_marker"));

        write(
            &path,
            "[modules.UPPER-private]\npath = \"plugins/private\"\ndigest = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        )
        .expect("write bad id");
        let diagnostic =
            load_module_records(&temp).expect_err("refused").to_string();
        assert!(!diagnostic.contains("UPPER-private"));
        assert!(!diagnostic.contains("plugins/private"));

        write(
            &path,
            "[modules.godot]\npath = \"C:/private/workspace\"\ndigest = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        )
        .expect("write bad path");
        let diagnostic =
            load_module_records(&temp).expect_err("refused").to_string();
        assert!(!diagnostic.contains("godot"));
        assert!(!diagnostic.contains("C:/private/workspace"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_io_diagnostic_does_not_echo_workspace_path() {
        let temp = workspace();
        let missing_root = temp.join("private-workspace");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };

        let failure =
            record_module(&missing_root, &record).expect_err("refused");

        assert_eq!(failure.code(), "RECORD_IO");
        assert!(!failure.to_string().contains("private-workspace"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_second_module_is_appended() {
        let temp = workspace();
        let first = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        let second = ModuleRecord {
            id: "konstruct".to_owned(),
            path: "plugins/konstruct".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x02)),
        };
        record_module(&temp, &first).expect("first");
        record_module(&temp, &second).expect("second");
        let records = load_module_records(&temp).expect("loads");
        assert_eq!(records, vec![first, second]);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_module_accepts_a_digestless_sibling_without_inventing_its_digest()
     {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let original = "[modules.declared]\npath = \"plugins/declared\"\n\n[note]\nkept = \"yes\"\n";
        write(&path, original).expect("seed digestless declaration");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };

        record_module(&temp, &record).expect("unrelated record is accepted");

        let text = std::fs::read_to_string(&path).expect("document");
        let parsed: toml::Value = toml::from_str(&text).expect("toml");
        let sibling = parsed["modules"]["declared"]
            .as_table()
            .expect("digestless sibling table");
        assert_eq!(sibling["path"].as_str(), Some("plugins/declared"));
        assert!(
            !sibling.contains_key("digest"),
            "the existing sibling stays digest-less: {text}"
        );
        assert_eq!(
            parsed["modules"]["godot"]["digest"].as_str(),
            Some(record.digest.as_str())
        );
        assert_eq!(parsed["note"]["kept"].as_str(), Some("yes"));

        let loaded =
            load_module_declarations(&temp).expect("declarations load");
        assert!(loaded.failures.is_empty(), "{:?}", loaded.failures);
        let declared = loaded
            .declarations
            .iter()
            .find(|declaration| declaration.id == "declared")
            .expect("digestless declaration is loaded");
        assert_eq!(declared.path, "plugins/declared");
        assert_eq!(declared.digest, None);
        let added = loaded
            .declarations
            .iter()
            .find(|declaration| declaration.id == "godot")
            .expect("new record is loaded");
        assert_eq!(added.digest.as_deref(), Some(record.digest.as_str()));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_module_refuses_malformed_siblings_without_rewriting_the_document()
     {
        let valid = format!("sha256:{}", digest_hex(0xaa));
        let documents = [
            format!(
                "[modules.PRIVATEbadid]\npath = \"plugins/private\"\ndigest = \"{valid}\"\n"
            ),
            format!(
                "[modules.badpath]\npath = \"C:/private/workspace\"\ndigest = \"{valid}\"\n"
            ),
            "[modules.baddigest]\npath = \"plugins/bad\"\ndigest = \"not-a-digest\"\n"
                .to_owned(),
            format!("[modules.missingpath]\ndigest = \"{valid}\"\n"),
        ];
        for document in documents {
            let temp = workspace();
            let path = temp.join(SIRALOS_TOML_FILE_NAME);
            write(&path, &document).expect("seed malformed sibling");
            let record = ModuleRecord {
                id: "godot".to_owned(),
                path: "plugins/godot".to_owned(),
                digest: format!("sha256:{}", digest_hex(0x01)),
            };

            let failure = record_module(&temp, &record)
                .expect_err("a malformed sibling is refused");

            assert_eq!(failure.code(), "RECORD_CONFLICT");
            let diagnostic = failure.to_string();
            assert!(!diagnostic.contains("PRIVATEbadid"), "{diagnostic}");
            assert!(!diagnostic.contains("private/workspace"), "{diagnostic}");
            assert!(!diagnostic.contains("plugins/bad"), "{diagnostic}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                document,
                "a refused malformed sibling leaves the original bytes untouched"
            );
            assert_eq!(
                std::fs::read_dir(&temp).expect("entries").count(),
                1,
                "a refused record writes no temporary file"
            );
            let _ = remove_dir_all(temp);
        }
    }

    #[test]
    fn record_module_refuses_a_digestless_same_id_sibling() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        let original = "[modules.godot]\npath = \"plugins/godot\"\n";
        write(&path, original).expect("seed digestless record");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };

        let failure = record_module(&temp, &record)
            .expect_err("a digestless same-id record still conflicts");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        match &failure {
            ModuleManifestFailure::RecordConflict(reason) => {
                assert!(reason.contains("different identity"), "{reason}")
            }
            other => panic!("unexpected failure: {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).expect("read"), original);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_module_records_still_requires_a_digest() {
        let temp = workspace();
        let path = temp.join(SIRALOS_TOML_FILE_NAME);
        write(&path, "[modules.declared]\npath = \"plugins/declared\"\n")
            .expect("seed digestless declaration");

        let loaded =
            load_module_declarations(&temp).expect("declarations load");
        assert_eq!(loaded.declarations.len(), 1);
        assert_eq!(loaded.declarations[0].digest, None);
        assert!(loaded.failures.is_empty(), "{:?}", loaded.failures);

        let failure = load_module_records(&temp)
            .expect_err("the record accessor still requires a digest");
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        match &failure {
            ModuleManifestFailure::RecordConflict(reason) => {
                assert!(reason.contains("digest"), "{reason}")
            }
            other => panic!("unexpected failure: {other:?}"),
        }
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_same_identity_is_idempotent() {
        let temp = workspace();
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        record_module(&temp, &record).expect("first");
        record_module(&temp, &record).expect("second (same identity)");
        let records = load_module_records(&temp).expect("loads");
        assert_eq!(records, vec![record]);
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_conflicting_identity_is_refused() {
        let temp = workspace();
        let first = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        let conflicting = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x02)),
        };
        record_module(&temp, &first).expect("first");
        let failure = record_module(&temp, &conflicting).unwrap_err();
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_symlink_target_is_refused_without_touching_it() {
        #[cfg(unix)]
        {
            let temp = workspace();
            let target = temp.join("elsewhere.toml");
            write(&target, b"[unrelated]\nkey = \"original\"\n")
                .expect("target");
            std::os::unix::fs::symlink(
                &target,
                temp.join(SIRALOS_TOML_FILE_NAME),
            )
            .expect("symlink");
            let record = ModuleRecord {
                id: "godot".to_owned(),
                path: "plugins/godot".to_owned(),
                digest: format!("sha256:{}", digest_hex(0x01)),
            };
            let failure = record_module(&temp, &record).unwrap_err();
            assert_eq!(failure.code(), "RECORD_CONFLICT");
            let target_text =
                std::fs::read_to_string(&target).expect("target unchanged");
            assert!(target_text.contains("original"));
            let _ = remove_dir_all(temp);
        }
    }

    #[test]
    fn record_directory_target_is_refused() {
        let temp = workspace();
        std::fs::create_dir(temp.join(SIRALOS_TOML_FILE_NAME)).expect("dir");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        let failure = record_module(&temp, &record).unwrap_err();
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn record_oversized_siralos_toml_is_refused() {
        let temp = workspace();
        let oversized = vec![b'x'; MAX_SIRALOS_TOML_BYTES + 1];
        write(temp.join(SIRALOS_TOML_FILE_NAME), &oversized).expect("file");
        let record = ModuleRecord {
            id: "godot".to_owned(),
            path: "plugins/godot".to_owned(),
            digest: format!("sha256:{}", digest_hex(0x01)),
        };
        let failure = record_module(&temp, &record).unwrap_err();
        assert_eq!(failure.code(), "RECORD_IO");
        // The target must be untouched (still the original oversized bytes).
        assert_eq!(
            std::fs::metadata(temp.join(SIRALOS_TOML_FILE_NAME))
                .expect("file still exists")
                .len(),
            (MAX_SIRALOS_TOML_BYTES + 1) as u64
        );
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn crafted_record_with_bad_id_poison_is_refused() {
        let temp = workspace();
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            "[modules.UPPER-case]\npath = \"plugins/x\"\ndigest = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        )
        .expect("file");
        let failure = load_module_records(&temp).unwrap_err();
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn crafted_record_with_bad_digest_shape_is_refused() {
        let temp = workspace();
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            "[modules.godot]\npath = \"plugins/x\"\ndigest = \"md5:deadbeef\"\n",
        )
        .expect("file");
        let failure = load_module_records(&temp).unwrap_err();
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn crafted_record_with_absolute_path_is_refused() {
        let temp = workspace();
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            "[modules.godot]\npath = \"C:/outside\"\ndigest = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        )
        .expect("file");
        let failure = load_module_records(&temp).unwrap_err();
        assert_eq!(failure.code(), "RECORD_CONFLICT");
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_module_records_rejects_escaped_control_path() {
        let temp = workspace();
        write(
            temp.join(SIRALOS_TOML_FILE_NAME),
            module_record_document(r"plugins/\u0007godot"),
        )
        .expect("write module record");

        let failure =
            load_module_records(&temp).expect_err("control path refused");

        assert_eq!(failure.code(), "RECORD_CONFLICT");
        assert!(!failure.to_string().contains("godot"));
        let _ = remove_dir_all(temp);
    }

    #[test]
    fn load_module_records_rejects_unsafe_paths_generically() {
        let outcomes = UNSAFE_PLUGIN_RECORD_PATHS
            .iter()
            .map(|path| {
                let temp = workspace();
                write(
                    temp.join(SIRALOS_TOML_FILE_NAME),
                    module_record_document(path),
                )
                .expect("write module record");
                let result = load_module_records(&temp).map(|_| ());
                let _ = remove_dir_all(temp);
                (*path, result)
            })
            .collect();

        assert_generic_record_rejections(outcomes);
    }

    #[test]
    fn record_module_rejects_unsafe_paths_generically() {
        let outcomes = UNSAFE_PLUGIN_RECORD_PATHS
            .iter()
            .map(|path| {
                let temp = workspace();
                let record = ModuleRecord {
                    id: "godot".to_owned(),
                    path: (*path).to_owned(),
                    digest: format!("sha256:{}", digest_hex(0x42)),
                };
                let result = record_module(&temp, &record);
                let wrote_record = temp.join(SIRALOS_TOML_FILE_NAME).exists();
                let _ = remove_dir_all(temp);
                (*path, result, wrote_record)
            })
            .collect::<Vec<_>>();

        assert!(
            outcomes.iter().all(|(_, result, _)| result.is_err()),
            "every unsafe module record path must be rejected: {outcomes:#?}",
        );
        assert!(
            outcomes.iter().all(|(_, _, wrote_record)| !wrote_record),
            "a rejected module record path must not be written: {outcomes:#?}",
        );
        assert_generic_record_rejections(
            outcomes
                .into_iter()
                .map(|(path, result, _)| (path, result))
                .collect(),
        );
    }
}

#[cfg(test)]
mod build_declaration_tests {
    use super::*;
    use std::fs::{create_dir_all, remove_dir_all, write};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A fresh scratch directory. The sequence keeps two tests that start in
    /// the same clock tick from sharing one directory.
    fn workspace() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("siralos-build-decl-{nonce}-{sequence}"));
        create_dir_all(&path).expect("temp root");
        path
    }

    fn hex(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn document(build: &str) -> String {
        format!(
            "[modules.rust-outline]\npath = \"plugins/rust-outline\"\ndigest = \"sha256:{}\"\n\n[modules.rust-outline.build]\n{build}",
            hex(0xaa),
        )
    }

    fn valid_build() -> String {
        format!(
            "recipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\n\n[[modules.rust-outline.build.inputs]]\npath = \"Cargo.toml\"\ndigest = \"sha256:{}\"\n\n[[modules.rust-outline.build.inputs]]\npath = \"Cargo.lock\"\ndigest = \"sha256:{}\"\n\n[modules.rust-outline.build.output]\npath = \"plugins/rust-outline/outline.wasm\"\ndigest = \"sha256:{}\"\n",
            hex(0x11),
            hex(0x22),
            hex(0x33),
        )
    }

    fn load(document: &str) -> LoadedModuleDeclarations {
        let root = workspace();
        write(root.join(SIRALOS_TOML_FILE_NAME), document).expect("document");
        let loaded = load_module_declarations(&root).expect("loads");
        let _ = remove_dir_all(root);
        loaded
    }

    #[test]
    fn every_parsed_build_declaration_converts_to_a_lock_identity() {
        let loaded = load(&document(&valid_build()));
        assert!(loaded.failures.is_empty(), "{:#?}", loaded.failures);
        let declaration = &loaded.declarations[0];
        let build = declaration.build.as_ref().expect("declared build");
        let identity = LockBuildIdentity::try_from(build)
            .expect("a declaration that parsed must convert");
        assert_eq!(identity.recipe, build.recipe);
        assert_eq!(identity.toolchain, build.toolchain);
        assert_eq!(identity.target, build.target);
        assert_eq!(
            identity
                .inputs
                .iter()
                .map(|input| (input.path.as_str(), input.digest.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Cargo.toml", hex(0x11).as_str()),
                ("Cargo.lock", hex(0x22).as_str()),
            ],
            "the conversion strips the sha256: prefix and keeps input order",
        );
        assert_eq!(identity.output_path, build.output_path);
        assert_eq!(identity.output_digest, hex(0x33));
        // `validate` is the lock boundary; only the module id is filled by the
        // caller, so a converted identity is lockable once that is set.
        let mut with_id = identity.clone();
        assert!(with_id.validate().is_err(), "empty module id is refused");
        with_id.module_id = declaration.id.clone();
        assert!(with_id.validate().is_ok(), "{with_id:?}");
    }

    #[test]
    fn a_declared_build_parses_with_ordered_inputs() {
        let loaded = load(&document(&valid_build()));
        assert!(loaded.failures.is_empty(), "{:#?}", loaded.failures);
        assert_eq!(loaded.declarations.len(), 1);
        let build = loaded.declarations[0]
            .build
            .as_ref()
            .expect("a build is declared");
        assert_eq!(build.recipe, "cargo-vendored/1");
        assert_eq!(build.toolchain, "1.97.1");
        assert_eq!(build.target, "wasm32-wasip2");
        assert_eq!(
            build
                .inputs
                .iter()
                .map(|input| input.path.as_str())
                .collect::<Vec<_>>(),
            ["Cargo.toml", "Cargo.lock"],
            "declaration order is preserved",
        );
        assert_eq!(build.inputs[0].digest, format!("sha256:{}", hex(0x11)));
        assert_eq!(build.output_path, "plugins/rust-outline/outline.wasm",);
        assert_eq!(build.output_digest, format!("sha256:{}", hex(0x33)));
    }

    #[test]
    fn a_declaration_without_a_build_keeps_none() {
        let loaded = load(&format!(
            "[modules.rust-outline]\npath = \"plugins/rust-outline\"\ndigest = \"sha256:{}\"\n",
            hex(0xaa),
        ));
        assert_eq!(loaded.declarations.len(), 1);
        assert!(loaded.declarations[0].build.is_none());
    }

    fn refusal(build: &str) -> String {
        let loaded = load(&document(build));
        assert!(
            loaded.declarations.is_empty(),
            "the declaration must not load: {:#?}",
            loaded.declarations,
        );
        assert_eq!(loaded.failures.len(), 1);
        loaded.failures[0].failure.code().to_owned()
    }

    #[test]
    fn an_unknown_build_key_is_refused() {
        let mut build = valid_build();
        build.push_str("flavor = \"release\"\n");
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn an_unknown_input_key_is_refused() {
        let build = valid_build().replace(
            "path = \"Cargo.toml\"",
            "path = \"Cargo.toml\"\nchecksum = \"no\"",
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn duplicate_input_paths_are_refused() {
        let build = valid_build()
            .replace("path = \"Cargo.lock\"", "path = \"Cargo.toml\"");
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn an_absolute_input_path_is_refused() {
        let build = valid_build().replace(
            "path = \"Cargo.toml\"",
            "path = \"C:/outside/Cargo.toml\"",
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn an_escaping_input_path_is_refused() {
        let build = valid_build()
            .replace("path = \"Cargo.toml\"", "path = \"../Cargo.toml\"");
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn a_malformed_input_digest_is_refused() {
        let build = valid_build()
            .replace(&format!("sha256:{}", hex(0x11)), "sha256:not-hex");
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn an_output_that_is_also_an_input_is_refused() {
        let build = valid_build().replace(
            "path = \"plugins/rust-outline/outline.wasm\"",
            "path = \"Cargo.toml\"",
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn more_inputs_than_the_bound_is_refused() {
        let mut inputs = String::new();
        for index in 0..=MAX_LOCK_BUILD_INPUTS {
            inputs.push_str(&format!(
                "\n[[modules.rust-outline.build.inputs]]\npath = \"in{index}.toml\"\ndigest = \"sha256:{}\"\n",
                hex(0x11),
            ));
        }
        let build = format!(
            "recipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\n{inputs}\n[modules.rust-outline.build.output]\npath = \"plugins/rust-outline/outline.wasm\"\ndigest = \"sha256:{}\"\n",
            hex(0x33),
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn an_oversize_build_path_is_refused() {
        let build = valid_build().replace(
            "path = \"Cargo.toml\"",
            &format!("path = \"{}\"", "p".repeat(MAX_LOCK_PATH_BYTES + 1)),
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn a_missing_output_is_refused() {
        let build = format!(
            "recipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\n\n[[modules.rust-outline.build.inputs]]\npath = \"Cargo.toml\"\ndigest = \"sha256:{}\"\n",
            hex(0x11),
        );
        assert_eq!(refusal(&build), "BUILD_DECLARATION_INVALID");
    }

    #[test]
    fn a_build_that_is_not_a_table_is_refused() {
        assert_eq!(refusal("build = \"nope\"\n"), "BUILD_DECLARATION_INVALID");
    }
}

#[cfg(test)]
mod prepared_update_tests;
