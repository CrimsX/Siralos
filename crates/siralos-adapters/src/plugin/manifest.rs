//! Strict module-folder discovery and manifest validation.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{MAX_MODULE_DIRECTORY_ENTRIES, MAX_MODULES, PluginHostError};
use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};

/// Fixed manifest file name inside one module folder.
pub(crate) const MODULE_MANIFEST_FILE_NAME: &str = "module.toml";
/// Maximum manifest bytes.
const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// Maximum module version bytes.
const MAX_VERSION_BYTES: usize = 64;
/// Maximum command bytes.
const MAX_COMMAND_BYTES: usize = 256;

/// Validated module manifest.
#[derive(Debug, Clone)]
pub(crate) struct ModuleManifest {
    pub(crate) version: String,
    pub(crate) command: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: u32,
    version: String,
    command: String,
}

/// Whether a folder name is a valid module name.
pub(crate) fn valid_module_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let mut separator = false;
    for (index, byte) in value.bytes().enumerate() {
        let is_separator = matches!(byte, b'_' | b'-');
        let ok =
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || is_separator;
        if !ok || (is_separator && (index == 0 || separator)) {
            return false;
        }
        separator = is_separator;
    }
    !separator
}

fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_VERSION_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'+' | b'-')
        })
}

/// List module folders under one root in deterministic name order.
///
/// A missing root is an empty catalog. An existing root must be a real
/// directory; symlink entries are refused. Ordinary files beside module
/// folders are ignored.
pub(crate) fn module_directories(
    root: &Path,
) -> Result<Vec<(String, PathBuf)>, PluginHostError> {
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(_) => {
            return Err(PluginHostError::new(
                "modules directory is unreadable",
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PluginHostError::new(
            "modules path must be a regular directory",
        ));
    }
    let entries = std::fs::read_dir(root).map_err(|_| {
        PluginHostError::new("modules directory is unreadable")
    })?;
    let mut directories = Vec::new();
    let mut inspected = 0usize;
    for entry in entries {
        inspected += 1;
        if inspected > MAX_MODULE_DIRECTORY_ENTRIES {
            return Err(PluginHostError::new(
                "modules directory contains too many entries",
            ));
        }
        let entry = entry.map_err(|_| {
            PluginHostError::new("modules directory is unreadable")
        })?;
        let name = entry.file_name().into_string().map_err(|_| {
            PluginHostError::new("module folder names must be valid UTF-8")
        })?;
        let metadata = std::fs::symlink_metadata(entry.path())
            .map_err(|_| PluginHostError::new("module entry is unreadable"))?;
        if metadata.file_type().is_symlink() {
            return Err(PluginHostError::new(
                "module entries must not be links",
            ));
        }
        if !metadata.is_dir() {
            continue;
        }
        if !valid_module_name(&name) {
            return Err(PluginHostError::new(
                "module folder names must use lowercase ASCII letters, digits, underscore, or hyphen and be at most 64 bytes",
            ));
        }
        directories.push((name, entry.path()));
    }
    directories.sort_by(|left, right| left.0.cmp(&right.0));
    if directories.len() > MAX_MODULES {
        return Err(PluginHostError::new("too many module folders"));
    }
    Ok(directories)
}

/// Read and validate one module manifest.
pub(crate) fn read_manifest(
    name: &str,
    folder: &Path,
) -> Result<ModuleManifest, PluginHostError> {
    let path = folder.join(MODULE_MANIFEST_FILE_NAME);
    let bytes = match read_complete_file_bounded(&path, MAX_MANIFEST_BYTES) {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge
        | BoundedFileRead::NotReadable
        | BoundedFileRead::IoError(_) => {
            return Err(super::module_error(
                name,
                "manifest is missing or unreadable",
            ));
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| {
        super::module_error(name, "manifest is not valid UTF-8")
    })?;
    let raw: RawManifest = toml::from_str(&text)
        .map_err(|_| super::module_error(name, "manifest is invalid"))?;
    if raw.format != 1 {
        return Err(super::module_error(name, "unsupported manifest format"));
    }
    if !valid_version(&raw.version) {
        return Err(super::module_error(name, "manifest version is invalid"));
    }
    let _ = resolve_executable(folder, &raw.command).map_err(|_| {
        super::module_error(name, "manifest command is invalid")
    })?;
    Ok(ModuleManifest { version: raw.version, command: raw.command })
}

/// Resolve and validate the executable inside one module folder.
pub(crate) fn resolve_executable(
    folder: &Path,
    command: &str,
) -> Result<PathBuf, PluginHostError> {
    if command.is_empty()
        || command.len() > MAX_COMMAND_BYTES
        || command.contains('\0')
        || command.starts_with('/')
        || command.starts_with('\\')
    {
        return Err(PluginHostError::new("module command is invalid"));
    }
    let mut executable = folder.to_path_buf();
    for component in command.split(['/', '\\']) {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.contains(':')
        {
            return Err(PluginHostError::new("module command is invalid"));
        }
        executable.push(component);
    }
    let metadata = std::fs::symlink_metadata(&executable)
        .map_err(|_| PluginHostError::new("module executable is missing"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PluginHostError::new(
            "module executable must be a regular file",
        ));
    }
    let canonical_folder = std::fs::canonicalize(folder)
        .map_err(|_| PluginHostError::new("module folder is unreadable"))?;
    let canonical_executable =
        std::fs::canonicalize(&executable).map_err(|_| {
            PluginHostError::new("module executable is unreadable")
        })?;
    if !canonical_executable.starts_with(&canonical_folder) {
        return Err(PluginHostError::new(
            "module executable must stay inside its folder",
        ));
    }
    Ok(canonical_executable)
}
