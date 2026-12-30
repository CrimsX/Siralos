//! CLI-owned composition of the R7.4 user configuration.
//!
//! The adapter parses the external file format. This module chooses the
//! explicit path override or the canonical user path.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use siralos_adapters::config::{
    ConfigError, UserConfig, default_user_config_path, load_user_config,
};
use siralos_adapters::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

/// Maximum accepted personal prompt size in bytes.
pub const MAX_USER_PROMPT_BYTES: usize = 64 * 1024;

/// Outcome of loading the optional personal prompt beside the user config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserPromptLoad {
    /// No `prompt.md` exists; use the built-in guidance.
    Absent,
    /// A complete, valid UTF-8 prompt.
    Loaded(String),
    /// A prompt exists but is unreadable, oversized, or not valid UTF-8.
    Invalid(String),
}

/// Load `prompt.md` beside the trusted user configuration.
///
/// The file is read once at session startup through the existing bounded
/// complete-read primitive. A missing or blank file is the built-in fallback; a
/// non-regular, unreadable, oversized, or non-UTF-8 file returns a bounded
/// diagnostic for the existing startup-notice path. No directory or file is
/// created.
#[must_use]
pub fn load_user_prompt(config_path: &Path) -> UserPromptLoad {
    #[cfg(test)]
    if default_user_config_path()
        .is_ok_and(|default_path| default_path == config_path)
    {
        // Unit tests must not consume a developer's real personal prompt.
        return UserPromptLoad::Absent;
    }
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = parent.join("prompt.md");
    match read_complete_file_bounded(&path, MAX_USER_PROMPT_BYTES) {
        BoundedFileRead::Complete(bytes) => match String::from_utf8(bytes) {
            Ok(content) if content.trim().is_empty() => UserPromptLoad::Absent,
            Ok(content) => UserPromptLoad::Loaded(content),
            Err(_) => UserPromptLoad::Invalid(
                "prompt.md is not valid UTF-8".to_owned(),
            ),
        },
        BoundedFileRead::TooLarge => UserPromptLoad::Invalid(format!(
            "prompt.md exceeds the {MAX_USER_PROMPT_BYTES}-byte bound"
        )),
        BoundedFileRead::NotReadable => {
            match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    UserPromptLoad::Absent
                }
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || !metadata.is_file() =>
                {
                    UserPromptLoad::Invalid(
                        "prompt.md must be a regular file".to_owned(),
                    )
                }
                _ => UserPromptLoad::Invalid(
                    "prompt.md could not be read".to_owned(),
                ),
            }
        }
        BoundedFileRead::IoError(error)
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            UserPromptLoad::Absent
        }
        BoundedFileRead::IoError(_) => {
            UserPromptLoad::Invalid("prompt.md could not be read".to_owned())
        }
    }
}

/// Maximum accepted workspace-root project guidance size in bytes.
pub const MAX_PROJECT_GUIDANCE_BYTES: usize = 64 * 1024;

/// Outcome of loading the optional workspace-root `AGENTS.md` at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectGuidanceLoad {
    /// No `AGENTS.md` exists, or it is blank.
    Absent,
    /// A complete, valid UTF-8 project guidance file.
    Loaded(String),
    /// The file exists but is not a regular readable bounded UTF-8 file.
    Invalid(String),
}

/// Load optional project guidance from the workspace root at startup.
///
/// Only `<workspace>/AGENTS.md` is read here. Nested files are discovered at
/// read time through the interactive session's bounded path-scoped discovery
/// and arrive as `HostReminder` items. Links and reparse points are refused.
/// A missing or blank file is the no-guidance fallback; an invalid file returns
/// a bounded diagnostic for the startup-notice path.
#[must_use]
pub fn load_project_guidance(workspace_root: &Path) -> ProjectGuidanceLoad {
    let path = workspace_root.join("AGENTS.md");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ProjectGuidanceLoad::Absent;
        }
        Err(_) => {
            return ProjectGuidanceLoad::Invalid(
                "AGENTS.md could not be read".to_owned(),
            );
        }
        Ok(metadata)
            if is_link_or_reparse(&metadata) || !metadata.is_file() =>
        {
            return ProjectGuidanceLoad::Invalid(
                "AGENTS.md must be a regular file".to_owned(),
            );
        }
        Ok(_) => {}
    }
    match read_complete_file_bounded(&path, MAX_PROJECT_GUIDANCE_BYTES) {
        BoundedFileRead::Complete(bytes) => match String::from_utf8(bytes) {
            Ok(content) if content.trim().is_empty() => {
                ProjectGuidanceLoad::Absent
            }
            Ok(content) => ProjectGuidanceLoad::Loaded(content),
            Err(_) => ProjectGuidanceLoad::Invalid(
                "AGENTS.md is not valid UTF-8".to_owned(),
            ),
        },
        BoundedFileRead::TooLarge => ProjectGuidanceLoad::Invalid(format!(
            "AGENTS.md exceeds the {MAX_PROJECT_GUIDANCE_BYTES}-byte bound"
        )),
        BoundedFileRead::NotReadable => ProjectGuidanceLoad::Invalid(
            "AGENTS.md could not be read".to_owned(),
        ),
        BoundedFileRead::IoError(error)
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            ProjectGuidanceLoad::Absent
        }
        BoundedFileRead::IoError(_) => ProjectGuidanceLoad::Invalid(
            "AGENTS.md could not be read".to_owned(),
        ),
    }
}

/// Maximum accepted bytes for one folder skill's SKILL.md.
pub const MAX_SKILL_BYTES: usize = 256 * 1024;
/// Maximum number of loaded skills after local overrides.
pub const MAX_SKILL_COUNT: usize = 128;
/// Maximum directory entries inspected under one skills root.
const MAX_SKILL_DIRECTORY_ENTRIES: usize = MAX_SKILL_COUNT * 2;

/// One folder skill loaded from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// Folder name; also the slash-command name without the leading slash.
    pub name: String,
    /// Complete guidance body read from SKILL.md.
    pub content: String,
}

/// Outcome of loading the folder skill catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillsLoad {
    /// Every loaded skill, sorted by name with local overrides applied.
    Loaded(Vec<Skill>),
    /// A skill or skills root is malformed.
    Invalid(String),
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
        })
}

fn read_skill(folder: &Path, name: &str) -> Result<Skill, String> {
    let path = folder.join("SKILL.md");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("skill '{name}': SKILL.md is missing"));
        }
        Err(_) => {
            return Err(format!("skill '{name}': SKILL.md could not be read"));
        }
        Ok(metadata)
            if is_link_or_reparse(&metadata) || !metadata.is_file() =>
        {
            return Err(format!(
                "skill '{name}': SKILL.md must be a regular file"
            ));
        }
        Ok(_) => {}
    }
    match read_complete_file_bounded(&path, MAX_SKILL_BYTES) {
        BoundedFileRead::Complete(bytes) => match String::from_utf8(bytes) {
            Ok(content) if content.trim().is_empty() => {
                Err(format!("skill '{name}': SKILL.md is empty"))
            }
            Ok(content) => Ok(Skill { name: name.to_owned(), content }),
            Err(_) => {
                Err(format!("skill '{name}': SKILL.md is not valid UTF-8"))
            }
        },
        BoundedFileRead::TooLarge => Err(format!(
            "skill '{name}': SKILL.md exceeds the {MAX_SKILL_BYTES}-byte bound"
        )),
        BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
            Err(format!("skill '{name}': SKILL.md could not be read"))
        }
    }
}

fn load_skills_root(
    root: &Path,
    skills: &mut BTreeMap<String, Skill>,
) -> Result<(), String> {
    match std::fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(_) => return Err("skills directory could not be read".to_owned()),
        Ok(metadata)
            if is_link_or_reparse(&metadata) || !metadata.is_dir() =>
        {
            return Err("skills path must be a regular directory".to_owned());
        }
        Ok(_) => {}
    }
    let entries = std::fs::read_dir(root)
        .map_err(|_| "skills directory could not be read".to_owned())?;
    let mut inspected = 0usize;
    let mut own = BTreeMap::new();
    for entry in entries {
        inspected += 1;
        if inspected > MAX_SKILL_DIRECTORY_ENTRIES {
            return Err(format!(
                "skills directory exceeds the {MAX_SKILL_DIRECTORY_ENTRIES}-entry bound"
            ));
        }
        let entry = entry
            .map_err(|_| "skills directory could not be read".to_owned())?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err("skill folder names must be valid UTF-8".to_owned());
        };
        let metadata =
            std::fs::symlink_metadata(entry.path()).map_err(|_| {
                "skills directory entry could not be read".to_owned()
            })?;
        if is_link_or_reparse(&metadata) {
            return Err(
                "skills directory entries must not be links".to_owned()
            );
        }
        if !metadata.is_dir() {
            // Ordinary files beside skill folders are not skills.
            continue;
        }
        if !valid_skill_name(name) {
            return Err(
                "skill folder name must use only ASCII letters, digits, underscore, or hyphen and be at most 64 bytes".to_owned()
            );
        }
        own.insert(name.to_owned(), read_skill(&entry.path(), name)?);
    }
    for (name, skill) in own {
        skills.insert(name, skill);
    }
    Ok(())
}

/// Load all folder skills from the trusted user state and the workspace.
///
/// The global root is the skills folder beside the trusted user
/// configuration (~/.siralos/skills). The local root is
/// <workspace>/.agents/skills. A local folder with the same name replaces
/// the global one. Extra files or folders inside a skill folder are ignored.
#[must_use]
pub fn load_skills(config_path: &Path, workspace_root: &Path) -> SkillsLoad {
    let mut skills = BTreeMap::new();
    if let Some(global) = global_skills_root(config_path)
        && let Err(reason) = load_skills_root(&global, &mut skills)
    {
        return SkillsLoad::Invalid(reason);
    }
    let local = workspace_root.join(".agents").join("skills");
    if let Err(reason) = load_skills_root(&local, &mut skills) {
        return SkillsLoad::Invalid(reason);
    }
    if skills.len() > MAX_SKILL_COUNT {
        return SkillsLoad::Invalid(format!(
            "skill catalog exceeds the {MAX_SKILL_COUNT}-skill bound"
        ));
    }
    SkillsLoad::Loaded(skills.into_values().collect())
}

fn global_skills_root(config_path: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    if default_user_config_path()
        .is_ok_and(|default_path| default_path == config_path)
    {
        // Unit tests must not consume a developer's real personal skills.
        return None;
    }
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Some(parent.join("skills"))
}

/// Configuration loaded and composed for the CLI bootstrap boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedUserConfig {
    /// The chosen path, retained for diagnostics and status reporting.
    pub path: PathBuf,
    /// The structurally validated user configuration.
    pub config: UserConfig,
}

/// A failure at the adapter or CLI composition boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigurationError {
    /// External file loading or structural validation failed.
    Load(ConfigError),
}

impl ConfigurationError {
    /// Stable diagnostic category.
    pub const fn category(&self) -> &'static str {
        match self {
            Self::Load(error) => error.category().as_str(),
        }
    }

    /// Return the precise user-facing detail.
    pub fn detail(&self) -> String {
        match self {
            Self::Load(error) => error.to_string(),
        }
    }
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail())
    }
}

impl std::error::Error for ConfigurationError {}

impl From<ConfigError> for ConfigurationError {
    fn from(error: ConfigError) -> Self {
        Self::Load(error)
    }
}

/// Resolve the trusted user-configuration path without creating anything.
///
/// The frontends resolve this once so their route writers observe the same
/// file composition reads.
///
/// # Errors
///
/// Returns [`ConfigurationError`] when the default state directory cannot be
/// resolved.
pub fn user_config_path(
    path_override: Option<&Path>,
) -> Result<PathBuf, ConfigurationError> {
    match path_override {
        Some(path) => Ok(path.to_path_buf()),
        None => Ok(default_user_config_path()?),
    }
}

/// Load and compose the user configuration for the CLI.
///
/// The default path is resolved read-only. An explicit override is used
/// verbatim. A missing file returns defaults and does not create its parent.
pub fn load_user_configuration(
    path_override: Option<&Path>,
) -> Result<ComposedUserConfig, ConfigurationError> {
    let path = match path_override {
        Some(path) => path.to_path_buf(),
        None => default_user_config_path()?,
    };
    let config = load_user_config(&path)?;
    Ok(ComposedUserConfig { path, config })
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_SKILL_BYTES, MAX_USER_PROMPT_BYTES, SkillsLoad, UserPromptLoad,
        default_user_config_path, load_skills, load_user_configuration,
        load_user_prompt,
    };
    use std::fs::{create_dir, create_dir_all, write};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("siralos-cli-r7-4-{label}-{nonce}"))
    }

    #[test]
    fn explicit_override_is_composed_without_directory_creation() {
        let directory = temp_path("override");
        create_dir(&directory).expect("directory");
        let path = directory.join("config.json");
        let composed = load_user_configuration(Some(&path)).expect("defaults");
        assert_eq!(composed.path, path);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn personal_prompt_is_absent_loaded_and_rejected_beside_the_config() {
        let directory = temp_path("prompt");
        create_dir(&directory).expect("directory");
        let config = directory.join("config.json");
        let prompt = directory.join("prompt.md");

        assert_eq!(load_user_prompt(&config), UserPromptLoad::Absent);
        write(&prompt, "PROMPT-A").expect("prompt A");
        assert_eq!(
            load_user_prompt(&config),
            UserPromptLoad::Loaded("PROMPT-A".to_owned())
        );
        write(&prompt, " \n\t").expect("blank prompt");
        assert_eq!(load_user_prompt(&config), UserPromptLoad::Absent);
        std::fs::remove_file(&prompt).expect("remove prompt");
        create_dir(&prompt).expect("prompt directory");
        assert!(matches!(
            load_user_prompt(&config),
            UserPromptLoad::Invalid(reason)
                if reason.contains("regular file")
        ));
        std::fs::remove_dir(&prompt).expect("remove prompt directory");
        write(&prompt, [0xff_u8, 0xfe]).expect("invalid UTF-8");
        assert!(matches!(
            load_user_prompt(&config),
            UserPromptLoad::Invalid(reason) if reason.contains("UTF-8")
        ));
        write(&prompt, vec![b'a'; MAX_USER_PROMPT_BYTES + 1])
            .expect("oversized prompt");
        assert!(matches!(
            load_user_prompt(&config),
            UserPromptLoad::Invalid(reason) if reason.contains("byte bound")
        ));
        if let Ok(default_config) = default_user_config_path() {
            assert_eq!(
                load_user_prompt(&default_config),
                UserPromptLoad::Absent,
                "tests must not read the developer's real personal prompt"
            );
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn folder_skills_load_globally_locally_and_override_by_name() {
        let base = temp_path("folder-skills");
        let state = base.join("state");
        let workspace = base.join("workspace");
        let global = state.join("skills");
        let local = workspace.join(".agents").join("skills");
        for directory in [
            global.join("alpha"),
            global.join("zeta"),
            local.join("alpha"),
            local.join("beta"),
        ] {
            create_dir_all(&directory).expect("skill folder");
        }
        write(global.join("alpha").join("SKILL.md"), "GLOBAL ALPHA")
            .expect("global alpha");
        write(global.join("zeta").join("SKILL.md"), "ZETA BODY")
            .expect("global zeta");
        write(global.join("README.md"), "ignored root file")
            .expect("root file");
        write(local.join("alpha").join("SKILL.md"), "LOCAL ALPHA")
            .expect("local alpha");
        write(local.join("beta").join("SKILL.md"), "BETA BODY")
            .expect("local beta");
        create_dir_all(local.join("alpha").join("references"))
            .expect("ignored resources");
        write(
            local.join("alpha").join("references").join("extra.md"),
            "ignored resource",
        )
        .expect("resource file");
        let config = state.join("config.json");
        let loaded = load_skills(&config, &workspace);
        let skills = match loaded {
            SkillsLoad::Loaded(skills) => skills,
            other => panic!("expected loaded skills, got {other:?}"),
        };
        let summary: Vec<(&str, &str)> = skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.content.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("alpha", "LOCAL ALPHA"),
                ("beta", "BETA BODY"),
                ("zeta", "ZETA BODY"),
            ]
        );

        write(local.join("alpha").join("SKILL.md"), [0xff_u8, 0xfe])
            .expect("invalid UTF-8");
        assert!(matches!(
            load_skills(&config, &workspace),
            SkillsLoad::Invalid(reason) if reason.contains("not valid UTF-8")
        ));

        write(local.join("alpha").join("SKILL.md"), "LOCAL ALPHA")
            .expect("restore alpha");
        std::fs::remove_file(local.join("beta").join("SKILL.md"))
            .expect("remove beta body");
        assert!(matches!(
            load_skills(&config, &workspace),
            SkillsLoad::Invalid(reason)
                if reason.contains("'beta'") && reason.contains("missing")
        ));

        write(
            local.join("beta").join("SKILL.md"),
            vec![b'a'; MAX_SKILL_BYTES + 1],
        )
        .expect("oversized beta");
        assert!(matches!(
            load_skills(&config, &workspace),
            SkillsLoad::Invalid(reason)
                if reason.contains("'beta'") && reason.contains("byte bound")
        ));

        create_dir_all(local.join("Bad Name")).expect("invalid name folder");
        assert!(matches!(
            load_skills(&config, &workspace),
            SkillsLoad::Invalid(reason) if reason.contains("name must use")
        ));
        let _ = std::fs::remove_dir_all(base);
    }
}
