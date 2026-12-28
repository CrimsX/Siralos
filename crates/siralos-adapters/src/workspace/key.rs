//! Stable per-workspace directory key for host-owned state.

use std::path::Path;

use siralos_core::identity::sha256_hex;

#[cfg(windows)]
const WINDOWS_UTF16_DOMAIN_V2: &[u8] =
    b"siralos.workspace-fingerprint.windows-utf16-v2\0";

/// Derive a 64-character lowercase hex workspace key from the canonical path.
///
/// Unix hashes the exact path bytes. Windows hashes the UTF-8 path when it is
/// valid Unicode and exact UTF-16LE code units otherwise.
#[must_use]
pub fn workspace_key(canonical_workspace: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        sha256_hex(canonical_workspace.as_os_str().as_bytes())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let os_path = canonical_workspace.as_os_str();
        if os_path.to_str().is_some() {
            sha256_hex(os_path.to_string_lossy().as_bytes())
        } else {
            let mut preimage = WINDOWS_UTF16_DOMAIN_V2.to_vec();
            for unit in os_path.encode_wide() {
                preimage.extend_from_slice(&unit.to_le_bytes());
            }
            sha256_hex(&preimage)
        }
    }
}
