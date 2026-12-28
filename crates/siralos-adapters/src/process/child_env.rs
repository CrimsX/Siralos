//! Pure child-environment and stream helpers for approved shell plans.
//!
//! This module owns the explicit environment allowlist builder (never the
//! parent environment verbatim) and bounded stream truncation with explicit
//! flags. It spawns nothing and makes no availability claim.

/// Parent environment names kept for the child, matched
/// case-insensitively (Windows names are case-insensitive; the
/// conservative match applies everywhere).
///
/// The home and temporary-directory names pass through unchanged:
/// decision 183 retired the private run directory, so there is no
/// Siralos-controlled HOME or TEMP to substitute. `USERPROFILE` is the
/// Windows home name; `HOME` covers the POSIX form.
const CHILD_ENV_KEPT: &[&str] = &[
    "PATH",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "HOME",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "TERM",
];

/// Siralos-controlled values that always win over the parent.
const CHILD_ENV_FIXED: &[(&str, &str)] = &[
    ("NO_COLOR", "1"),
    ("FORCE_COLOR", "0"),
    ("TERM", "dumb"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// Case-insensitive name equality for environment matching.
fn env_name_eq(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// Whether one name belongs to the plan environment vocabulary: a kept
/// parent name or a fixed Siralos value.
///
/// The permission-only runner uses this to refuse a `CommandPlan` whose
/// environment was not allowlist-built, so the credential allowlist
/// cannot be bypassed below the plan builder.
#[must_use]
pub fn is_plan_env_name(name: &str) -> bool {
    CHILD_ENV_KEPT.iter().any(|kept| env_name_eq(kept, name))
        || CHILD_ENV_FIXED.iter().any(|(fixed, _)| env_name_eq(fixed, name))
}

/// Whether an environment name is denied under the SECURITY.md
/// credential-isolation contract: secret-shaped suffixes,
/// provider/cloud prefixes, repository-control names, proxy names,
/// editor-path overrides, and loader-injection names. Denial wins
/// over the keep list.
#[must_use]
pub fn is_denied_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    for suffix in ["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD"] {
        if upper.ends_with(suffix) {
            return true;
        }
    }
    for prefix in [
        "AWS_",
        "AZURE_",
        "GOOGLE_",
        "GIT_",
        "NPM_CONFIG",
        "DYLD_",
        "LD_",
        "GODOT",
    ] {
        if upper.starts_with(prefix) {
            return true;
        }
    }
    matches!(
        upper.as_str(),
        "GH_TOKEN"
            | "SSH_AUTH_SOCK"
            | "NPM_TOKEN"
            | "NODE_AUTH_TOKEN"
            | "SIRALOS_CONFIG"
            | "NODE_OPTIONS"
            | "BASH_ENV"
            | "ENV"
            | "CDPATH"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
    )
}

/// Build the exact child environment: kept parent names minus
/// denied names, then caller-controlled overrides, then the fixed
/// Siralos values. Later layers replace same-name entries; nothing else
/// survives. Pure over injected pairs, so tests never touch the real
/// process environment.
///
/// Decision 183 removed the private run directory: no override supplies a
/// controlled home or temporary directory, so an allowlisted HOME and
/// TEMP/TMP pass through from the parent unchanged. Controlled overrides
/// remain a seam for a later decision that reintroduces one.
#[must_use]
pub fn build_child_env(
    parent: &[(String, String)],
    controlled: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut place = |name: String, value: String| {
        if let Some(slot) =
            env.iter_mut().find(|(kept, _)| env_name_eq(kept, &name))
        {
            slot.1 = value;
        } else {
            env.push((name, value));
        }
    };
    for (name, value) in parent {
        if is_denied_env_name(name) {
            continue;
        }
        if CHILD_ENV_KEPT.iter().any(|kept| env_name_eq(kept, name)) {
            place(name.clone(), value.clone());
        }
    }
    for (name, value) in controlled {
        if is_denied_env_name(name) {
            continue;
        }
        place(name.clone(), value.clone());
    }
    for (name, value) in CHILD_ENV_FIXED {
        place((*name).to_owned(), (*value).to_owned());
    }
    env
}

/// Cut one stream to its cap, flagging truncation. Byte-exact: the
/// caller reports the flag, never a silent prefix.
#[must_use]
pub fn truncate_bounded(bytes: &[u8], max_bytes: usize) -> (Vec<u8>, bool) {
    if bytes.len() <= max_bytes {
        (bytes.to_vec(), false)
    } else {
        (bytes[..max_bytes].to_vec(), true)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_child_env, is_denied_env_name, is_plan_env_name,
        truncate_bounded,
    };

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn denied_env_names_cover_the_credential_contract() {
        for secret in [
            "SIRALOS_TEST_API_KEY",
            "github_token",
            "NPM_TOKEN",
            "AWS_REGION",
            "GIT_DIR",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "HTTP_PROXY",
            "NODE_OPTIONS",
            "GODOT_EDITOR_PATH",
            "GODOT4_EDITOR_PATH",
            "BASH_ENV",
        ] {
            assert!(is_denied_env_name(secret), "{secret}");
        }
        for innocent in ["PATH", "HOME", "LANG", "MY_APP_MODE"] {
            assert!(!is_denied_env_name(innocent), "{innocent}");
        }
    }

    #[test]
    fn env_builder_keeps_allowlist_drops_secrets_applies_controlled() {
        let parent = [
            pair("PATH", "/bin"),
            pair("TERM", "xterm"),
            pair("SIRALOS_TEST_API_KEY", "canary"),
            pair("UNRELATED_VAR", "dropped"),
        ];
        let controlled = [pair("HOME", "/private/home")];
        let env = build_child_env(&parent, &controlled);
        let get = |name: &str| {
            env.iter().find(|(kept, _)| kept == name).map(|(_, v)| v)
        };
        assert_eq!(get("PATH").map(String::as_str), Some("/bin"));
        // Siralos-controlled values always win, even over kept names.
        assert_eq!(get("TERM").map(String::as_str), Some("dumb"));
        assert_eq!(get("HOME").map(String::as_str), Some("/private/home"));
        assert_eq!(get("NO_COLOR").map(String::as_str), Some("1"));
        assert!(get("SIRALOS_TEST_API_KEY").is_none());
        assert!(get("UNRELATED_VAR").is_none());
        // A denied controlled name cannot smuggle itself in either.
        let smuggled = build_child_env(&[], &[pair("AWS_KEY", "x")]);
        assert!(smuggled.iter().all(|(name, _)| name != "AWS_KEY"));
    }

    #[test]
    fn home_and_temp_pass_through_without_a_private_run_directory() {
        let parent = [
            pair("HOME", "/home/testuser"),
            pair("USERPROFILE", "C:/Users/test"),
            pair("TEMP", "/tmp/parent"),
            pair("TMP", "/tmp/parent"),
            pair("TMPDIR", "/tmp/parent"),
        ];
        let env = build_child_env(&parent, &[]);
        let get = |name: &str| {
            env.iter()
                .find(|(kept, _)| kept == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("HOME"), Some("/home/testuser"));
        assert_eq!(get("USERPROFILE"), Some("C:/Users/test"));
        assert_eq!(get("TEMP"), Some("/tmp/parent"));
        assert_eq!(get("TMP"), Some("/tmp/parent"));
        assert_eq!(get("TMPDIR"), Some("/tmp/parent"));
        // No Siralos-controlled replacement is invented for either.
        assert!(env.iter().all(|(name, _)| !name.starts_with("SIRALOS_")));
    }

    #[test]
    fn plan_environment_vocabulary_is_kept_plus_fixed_names() {
        for name in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "TERM",
            "NO_COLOR",
            "GIT_TERMINAL_PROMPT",
        ] {
            assert!(is_plan_env_name(name), "{name}");
        }
        for name in [
            "AWS_SECRET_ACCESS_KEY",
            "SIRALOS_TEST_API_KEY",
            "HTTP_PROXY",
            "UNRELATED_VAR",
        ] {
            assert!(!is_plan_env_name(name), "{name}");
        }
    }

    #[test]
    fn truncation_flags_every_cut_and_nothing_else() {
        assert_eq!(truncate_bounded(b"", 4), (b"".to_vec(), false));
        assert_eq!(truncate_bounded(b"abc", 3), (b"abc".to_vec(), false));
        assert_eq!(truncate_bounded(b"abcd", 3), (b"abc".to_vec(), true));
        assert_eq!(truncate_bounded(b"a", 0), (b"".to_vec(), true));
        assert_eq!(truncate_bounded(b"", 0), (b"".to_vec(), false));
    }
}
