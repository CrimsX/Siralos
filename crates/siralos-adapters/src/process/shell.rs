//! Host-side shell program resolution (decision 183, slice a1).
//!
//! One resolution seam names the fixed shell program the `bash` tool
//! runs, so preparation, the post-approval recheck, and any later launch
//! ask the same question. Resolution searches the host `PATH` (plus
//! `PATHEXT` on Windows), skips empty entries instead of treating
//! them as the current directory, requires an executable file, and
//! canonicalizes the result. Failure is typed and fail closed: an
//! unresolved shell never becomes a command plan.
//!
//! Resolution is not availability. Whether a command may run is still
//! the sandbox backend's live probe in this slice, and later becomes
//! the approval itself.

use std::path::{Path, PathBuf};

/// Fixed shell program name: the model supplies the command word,
/// never the executable.
#[cfg(windows)]
pub const SHELL_PROGRAM_NAME: &str = "cmd";
/// Fixed shell program name: the model supplies the command word,
/// never the executable.
#[cfg(not(windows))]
pub const SHELL_PROGRAM_NAME: &str = "sh";
/// The single flag that takes the command word.
#[cfg(windows)]
pub const SHELL_COMMAND_FLAG: &str = "/c";
/// The single flag that takes the command word.
#[cfg(not(windows))]
pub const SHELL_COMMAND_FLAG: &str = "-c";

/// Extensions tried when a Windows program name carries none (the
/// documented `PATHEXT` default, used when the variable is absent).
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// Why the fixed shell program could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellResolutionError {
    /// No `PATH` entry held an executable file for the program.
    NotFound,
}

impl ShellResolutionError {
    /// The exact externally observable reason.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::NotFound => "the shell program is not resolvable on PATH",
        }
    }
}

impl std::fmt::Display for ShellResolutionError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ShellResolutionError {}

/// One host-side shell resolution seam.
///
/// The same implementation answers preparation and the post-approval
/// recheck, so a change in what the host resolves is observable as a
/// change in the answer rather than as a silently different launch
/// target.
pub trait ShellResolver {
    /// Resolve the fixed shell program to an absolute executable path.
    ///
    /// # Errors
    ///
    /// [`ShellResolutionError::NotFound`] when no `PATH` candidate is
    /// a usable executable file.
    fn resolve(&self) -> Result<PathBuf, ShellResolutionError>;
}

/// The production resolver over the host `PATH`.
///
/// Each call re-reads the environment and the filesystem: nothing is
/// cached, so an install, removal, or reordered `PATH` between two
/// calls changes the next answer honestly.
#[derive(Debug, Clone, Copy, Default)]
pub struct PathShellResolver;

impl ShellResolver for PathShellResolver {
    fn resolve(&self) -> Result<PathBuf, ShellResolutionError> {
        let search_path =
            std::env::var_os("PATH").ok_or(ShellResolutionError::NotFound)?;
        let pathext = std::env::var("PATHEXT").ok();
        let names = candidate_names(SHELL_PROGRAM_NAME, pathext.as_deref());
        for directory in std::env::split_paths(&search_path) {
            // An empty entry names the current directory; searching it
            // would let an unrelated workspace file shadow the shell.
            if directory.as_os_str().is_empty() {
                continue;
            }
            for name in &names {
                let candidate = directory.join(name);
                if !is_executable_file(&candidate) {
                    continue;
                }
                if let Ok(resolved) = std::fs::canonicalize(&candidate) {
                    return Ok(resolved);
                }
            }
        }
        Err(ShellResolutionError::NotFound)
    }
}

/// Candidate file names for one program name: the name itself, plus
/// each `PATHEXT` extension on Windows when the name carries none.
fn candidate_names(program: &str, pathext: Option<&str>) -> Vec<String> {
    let mut names = vec![program.to_owned()];
    if cfg!(windows) && Path::new(program).extension().is_none() {
        let extensions = pathext.unwrap_or(DEFAULT_PATHEXT);
        for extension in extensions.split(';') {
            let extension = extension.trim();
            if extension.is_empty() {
                continue;
            }
            let name = format!("{program}{extension}");
            if !names.iter().any(|known| known.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
    }
    names
}

/// Whether one candidate names a regular file the host may execute.
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        PathShellResolver, SHELL_PROGRAM_NAME, ShellResolutionError,
        ShellResolver, candidate_names,
    };

    #[test]
    fn production_resolution_finds_the_platform_shell() {
        let resolved =
            PathShellResolver.resolve().expect("the host shell resolves");
        assert!(resolved.is_absolute(), "{resolved:?}");
        assert!(resolved.is_file(), "{resolved:?}");
        assert_eq!(
            resolved.file_stem().and_then(|stem| stem.to_str()),
            Some(SHELL_PROGRAM_NAME),
            "{resolved:?}"
        );
    }

    #[test]
    fn candidate_names_follow_the_platform_contract() {
        let names = candidate_names("cmd", Some(".EXE;.CMD"));
        if cfg!(windows) {
            assert_eq!(names, ["cmd", "cmd.EXE", "cmd.CMD"]);
            assert_eq!(
                candidate_names("cmd.exe", Some(".EXE")),
                ["cmd.exe"],
                "a name that already carries an extension is not extended"
            );
            assert_eq!(
                candidate_names("tool", None),
                ["tool", "tool.COM", "tool.EXE", "tool.BAT", "tool.CMD"],
                "an absent PATHEXT falls back to the documented default"
            );
        } else {
            assert_eq!(names, ["cmd"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_executable_files_are_not_candidates() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "siralos-shell-candidate-{}.sh",
            std::process::id()
        ));
        std::fs::write(&path, b"#!/bin/sh\n").expect("fixture");
        std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("mode");
        assert!(!super::is_executable_file(&path));
        std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("mode");
        assert!(super::is_executable_file(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn resolution_failure_is_typed_and_bounded() {
        assert_eq!(
            ShellResolutionError::NotFound.message(),
            "the shell program is not resolvable on PATH"
        );
        assert_eq!(
            ShellResolutionError::NotFound.to_string(),
            "the shell program is not resolvable on PATH"
        );
    }
}
