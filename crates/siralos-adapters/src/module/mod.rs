//! Production Component Model / WIT host boundary (ADR 0034, Stage 3R
//! R6).
//!
//! `siralos-adapters` owns the executable Module boundary: the
//! versioned WIT world (`wit/module-abi.wit`), component
//! loading/instantiation, exact-byte package verification, guest-call
//! and resource enforcement, and the host-mediated effect adapters.
//! The generic lifecycle/capability semantics live in
//! `siralos-core::module`; nothing here reimplements them.
//!
//! The component receives no ambient authority: the linker grants
//! exactly the `host-effects` import the world declares, and every
//! effect request is validated against the active capability grant
//! with the Host's bounds applied.

mod effects;
mod host;
pub mod manifest;

/// The ABI reserved for the approved scoped prebuilt-outline loader.
///
/// Both the scoped activation path and the generic declarative apply path
/// compare against this one identifier: the generic path rejects it before
/// activation so the artifact can only be loaded through its Host-approved
/// scoped route.
pub const RUST_OUTLINE_ABI: &str = "siralos:rust-source-outline@0.1.0";

pub use effects::{
    EffectMediation, EffectMediationBounds, MAX_EFFECT_COMMAND_BYTES,
    MAX_EFFECT_PATH_BYTES, MediatedAnswer,
};
pub use host::{EffectRequest, ModuleHost, ModuleHostBounds, QueryOutcome};
pub use manifest::{
    LoadedModuleDeclarations, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES,
    MAX_SIRALOS_TOML_BYTES, MODULE_MANIFEST_FILE_NAME, ModuleDeclaration,
    ModuleDeclarationFailure, ModuleManifest, ModuleManifestFailure,
    ModuleRecord, ResolvedModuleDeclaration, SIRALOS_TOML_FILE_NAME,
    install_module, load_manifest, load_module_declarations,
    load_module_records, record_module, resolve_module_declaration,
    verify_component,
};
