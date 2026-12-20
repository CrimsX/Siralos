//! Strict bounded field validators shared by self-update state codecs.

/// Maximum byte length of a run id stored in a state document.
pub(crate) const MAX_RUN_ID_BYTES: usize = 128;
/// Maximum byte length of one stored plain file name.
const MAX_FILE_NAME_BYTES: usize = 255;

/// Whether one field is a lowercase hexadecimal SHA-256 digest.
pub(crate) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether one run id is bounded and safe to use in a generated file name.
pub(crate) fn is_safe_run_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_RUN_ID_BYTES
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
        })
}

/// Whether one value is a single plain file name without a path component.
pub(crate) fn is_plain_file_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_FILE_NAME_BYTES
        && text != "."
        && text != ".."
        && !text
            .chars()
            .any(|character| matches!(character, '/' | '\\' | ':' | '\0'))
}

#[cfg(test)]
mod tests {
    use super::{is_plain_file_name, is_safe_run_id, is_sha256_hex};

    const DIGEST: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn name_and_identifier_validators_are_strict() {
        assert!(is_sha256_hex(DIGEST));
        assert!(!is_sha256_hex(&DIGEST.to_uppercase()));
        assert!(is_safe_run_id("run-1"));
        assert!(!is_safe_run_id("../run"));
        assert!(is_plain_file_name("siralos.exe"));
        assert!(!is_plain_file_name("a/b"));
        assert!(!is_plain_file_name(".."));
    }
}
