#![cfg(windows)]
#![allow(unsafe_code)]
//! Handle-based directory enumeration (ADR 0041; tests only today).
//!
//! `cap_std::fs::Dir::entries()` cannot serve the Phase 2a proof: on Windows it
//! reaches `cap_primitives::fs::read_base_dir`, which rebuilds a pathname with
//! `concatenate` and calls `std::fs::read_dir(full_path)`
//! (`cap-primitives-4.0.2/src/windows/fs/read_dir_inner.rs:21-30`; 4.0.3 is
//! identical). That is a name route, not a handle route.
//!
//! This module is the one audited unsafe file ADR 0041 permits. It exposes a
//! SAFE, private surface: it enumerates the directory a caller already opened
//! and returns owned entry records. No pathname is reconstructed, reopened, or
//! re-checked here.
//!
//! Cursor ownership: Windows resumes enumeration on the handle across calls, so
//! every scan starts with `FileIdBothDirectoryRestartInfo`. Two scans over one
//! handle therefore both begin at the first entry.
//!
//! Buffer: 8-byte aligned and bounded. It grows only on `ERROR_MORE_DATA`, up to
//! [`MAX_BUFFER_BYTES`], after which the call fails with a typed error instead
//! of growing without limit.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use cap_std::fs::Dir;
use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ID_BOTH_DIR_INFO, FileIdBothDirectoryInfo,
    FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
};

/// The initial enumeration buffer: one page is plenty for a first batch.
const INITIAL_BUFFER_BYTES: usize = 4096;
/// The ceiling the buffer may grow to on `ERROR_MORE_DATA`.
pub(crate) const MAX_BUFFER_BYTES: usize = 1 << 20;
/// Offset of `FileName` inside a `FILE_ID_BOTH_DIR_INFO` record.
const FILE_NAME_OFFSET: usize =
    std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
/// `FILE_ATTRIBUTE_DIRECTORY` and `FILE_ATTRIBUTE_REPARSE_POINT`.
pub(crate) const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// One entry as the kernel reported it, for the caller to gate and project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandleEntry {
    /// The entry's name, exactly as the directory handle reported it.
    pub(crate) name: String,
    /// Raw `FILE_ATTRIBUTE_*` bits from the record.
    pub(crate) attributes: u32,
    /// Logical size in bytes (`EndOfFile`).
    pub(crate) size: u64,
}

impl HandleEntry {
    /// Whether the record names a directory.
    pub(crate) fn is_directory(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// Whether the record is a reparse point (symlink, junction, mount point).
    pub(crate) fn is_reparse_point(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

/// Enumerate one directory from its already-open handle.
///
/// Returns at most `max_entries` names plus whether the bound truncated the
/// listing. `.` and `..` are dropped; a record whose name is not valid UTF-16
/// is skipped rather than altered.
pub(crate) fn entries(
    dir: &Dir,
    max_entries: usize,
) -> io::Result<(Vec<HandleEntry>, bool)> {
    entries_with_initial_buffer(dir, max_entries, INITIAL_BUFFER_BYTES)
}

/// [`entries`] with an explicit first buffer size, so the `ERROR_MORE_DATA`
/// retry can be forced deterministically in a test.
pub(crate) fn entries_with_initial_buffer(
    dir: &Dir,
    max_entries: usize,
    initial_bytes: usize,
) -> io::Result<(Vec<HandleEntry>, bool)> {
    let file = dir.try_clone()?.into_std_file();
    let handle = file.as_raw_handle() as HANDLE;
    // `u64` keeps the buffer 8-byte aligned, which is the alignment the
    // FILE_ID_BOTH_DIR_INFO contract requires.
    let mut buffer: Vec<u64> = vec![0; initial_bytes.max(8).div_ceil(8)];
    let mut entries: Vec<HandleEntry> = Vec::new();
    let mut truncated = false;
    let mut restarted = false;
    'scan: loop {
        let class = if restarted {
            FileIdBothDirectoryInfo
        } else {
            FileIdBothDirectoryRestartInfo
        };
        let bytes = buffer.len() * 8;
        // SAFETY: `handle` is a live directory handle owned by `file` for the
        // whole call; `buffer` is 8-byte aligned, `bytes` is its real length in
        // bytes cast to the u32 the API takes, and the call only writes into
        // that allocation.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                class,
                buffer.as_mut_ptr().cast(),
                bytes as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_MORE_DATA) => {
                    // Nothing was consumed, so a restart call is still correct.
                    if bytes >= MAX_BUFFER_BYTES {
                        return Err(io::Error::other(
                            "directory enumeration exceeded its buffer bound",
                        ));
                    }
                    let grown = (bytes * 2).min(MAX_BUFFER_BYTES);
                    buffer.resize(grown.div_ceil(8), 0);
                    continue 'scan;
                }
                Some(ERROR_NO_MORE_FILES) => break 'scan,
                _ => return Err(error),
            }
        }
        restarted = true;
        let mut parsed = 0usize;
        let mut offset = 0usize;
        while offset + FILE_NAME_OFFSET <= bytes {
            let Some(record) = read_record(&buffer, bytes, offset)? else {
                break;
            };
            parsed += 1;
            if record.name != "." && record.name != ".." {
                entries.push(HandleEntry {
                    name: record.name,
                    attributes: record.attributes,
                    size: record.size,
                });
                if entries.len() == max_entries {
                    truncated = true;
                    break 'scan;
                }
            }
            if record.next == 0 {
                break;
            }
            let next_offset = offset + record.next as usize;
            if next_offset <= offset || next_offset >= bytes {
                return Err(io::Error::other(
                    "directory enumeration returned a malformed record chain",
                ));
            }
            offset = next_offset;
        }
        if parsed == 0 {
            break 'scan;
        }
    }
    Ok((entries, truncated))
}

/// One decoded record, plus where the chain goes next.
struct Record {
    next: u32,
    name: String,
    attributes: u32,
    size: u64,
}

/// Decode one `FILE_ID_BOTH_DIR_INFO` record at `offset`.
///
/// `Ok(None)` means the buffer ended before a complete header; the caller stops
/// walking. A record that claims a name extending past the buffer, or a chain
/// offset that cannot advance, is an error rather than a silent truncation.
fn read_record(
    buffer: &[u64],
    bytes: usize,
    offset: usize,
) -> io::Result<Option<Record>> {
    if offset + FILE_NAME_OFFSET > bytes {
        return Ok(None);
    }
    // SAFETY: `offset + FILE_NAME_OFFSET <= bytes` was just checked, so the
    // fixed header (which ends at FILE_NAME_OFFSET) lies inside the allocation
    // the API wrote. Each read is unaligned by type but the address is within
    // bounds, and every scalar is read from its declared field offset.
    let (next, attributes, size, name_length) = unsafe {
        let base = buffer.as_ptr().cast::<u8>().add(offset);
        let next = ptr::read_unaligned(
            base.add(std::mem::offset_of!(
                FILE_ID_BOTH_DIR_INFO,
                NextEntryOffset
            ))
            .cast::<u32>(),
        );
        let attributes = ptr::read_unaligned(
            base.add(std::mem::offset_of!(
                FILE_ID_BOTH_DIR_INFO,
                FileAttributes
            ))
            .cast::<u32>(),
        );
        let size = ptr::read_unaligned(
            base.add(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile))
                .cast::<i64>(),
        );
        let name_length = ptr::read_unaligned(
            base.add(std::mem::offset_of!(
                FILE_ID_BOTH_DIR_INFO,
                FileNameLength
            ))
            .cast::<u32>(),
        );
        (next, attributes, size, name_length)
    };
    let name_length = name_length as usize;
    if name_length % 2 != 0 || offset + FILE_NAME_OFFSET + name_length > bytes
    {
        return Err(io::Error::other(
            "directory enumeration returned a malformed entry name",
        ));
    }
    // SAFETY: the name range was just bounded against `bytes`, the buffer is
    // 8-byte aligned so the u16 start is a valid aligned offset for a u16
    // slice, and the slice lives only for this call.
    let units = unsafe {
        std::slice::from_raw_parts(
            buffer
                .as_ptr()
                .cast::<u8>()
                .add(offset + FILE_NAME_OFFSET)
                .cast::<u16>(),
            name_length / 2,
        )
    };
    let Ok(name) = String::from_utf16(units) else {
        // A name that is not valid UTF-16 cannot be addressed by the string
        // surfaces above this module, so it is skipped rather than altered.
        return Ok(None);
    };
    Ok(Some(Record { next, name, attributes, size: size as u64 }))
}
