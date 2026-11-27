#![cfg(windows)]
#![allow(unsafe_code)]
//! Handle-based directory enumeration (ADR 0041; Windows scoped list/search).
//!
//! `cap_std::fs::Dir::entries()` cannot serve the Phase 2a proof: on Windows it
//! reaches `cap_primitives::fs::read_base_dir`, which rebuilds a pathname with
//! `concatenate` and calls `std::fs::read_dir(full_path)`
//! (`cap-primitives-4.0.2/src/windows/fs/read_dir_inner.rs:21-30`; 4.0.3 is
//! identical). That is a name route, not a handle route.
//!
//! This module is the enumeration half of ADR 0041's two audited unsafe files.
//! It exposes a SAFE, private surface: it enumerates the directory a caller
//! already opened and returns owned entry records. No pathname is
//! reconstructed, reopened, or re-checked here.
//!
//! The only unsafe operation is the Win32 query itself; the record bytes are
//! copied into a plain byte buffer and every field is decoded with safe
//! `from_ne_bytes` reads, so the parser is unit-testable without a kernel.
//!
//! Cursor ownership: Windows resumes enumeration on the handle across calls, so
//! every scan starts with `FileIdBothDirectoryRestartInfo`. Sequential scans
//! over one held handle therefore both begin at the first entry.
//!
//! Buffer: 8-byte aligned and bounded. It grows only on `ERROR_MORE_DATA`, up to
//! the scan's ceiling (1 MiB by default), after which the call fails with a
//! typed error instead of growing without limit.

use std::io;
use std::os::windows::io::AsRawHandle;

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
/// The default ceiling the buffer may grow to on `ERROR_MORE_DATA`.
pub(crate) const DEFAULT_MAX_BUFFER_BYTES: usize = 1 << 20;
/// The smallest buffer Windows accepts: one fixed record header.
const MIN_BUFFER_BYTES: usize = std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>();
/// Offset of `FileName` inside a `FILE_ID_BOTH_DIR_INFO` record; also the size
/// of the fixed header every record must contain.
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

/// One scan's result, including the record work it charged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScanResult {
    /// The representable entries, in kernel order.
    pub(crate) entries: Vec<HandleEntry>,
    /// Whether the record budget was exhausted.
    pub(crate) truncated: bool,
    /// Record slots charged against the caller's budget: every non-dot record
    /// examined, including records whose name could not be decoded.
    pub(crate) records: usize,
    /// Charged records whose name could not be decoded. They consume a slot
    /// and yield no entry; a caller accounting for skipped work adds them to
    /// its skipped count.
    pub(crate) undecodable: usize,
    /// Whether the record that exhausted the budget was undecodable. On
    /// overflow that record only proves the overflow and contributes no skip.
    pub(crate) truncated_by_undecodable: bool,
}

impl ScanResult {
    /// Charged undecodable records that were within the budget, excluding the
    /// lookahead record that merely established overflow.
    pub(crate) fn in_budget_undecodable(&self) -> usize {
        self.undecodable
            .saturating_sub(usize::from(self.truncated_by_undecodable))
    }
}

/// Why a scan stopped between batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanStop {
    /// The caller's cancellation signal fired.
    Cancelled,
    /// The caller's deadline passed.
    Deadline,
}

/// A scan that either finished or stopped between batches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScanOutcome {
    /// The scan ran to its own end.
    Complete(ScanResult),
    /// The caller's stop check fired between batches.
    Stopped(ScanStop),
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
    Ok(scan(dir, max_entries)?.into_pair())
}

/// [`entries`] with explicit buffer limits.
///
/// `initial_bytes` must be at least [`MIN_BUFFER_BYTES`] and no larger than
/// `max_bytes`; both are checked before anything is allocated, so a bad size is
/// a typed refusal here instead of `ERROR_BAD_LENGTH` from the kernel.
#[cfg(test)]
pub(crate) fn entries_with_limits(
    dir: &Dir,
    max_entries: usize,
    initial_bytes: usize,
    max_bytes: usize,
) -> io::Result<(Vec<HandleEntry>, bool)> {
    Ok(scan_with_limits(dir, max_entries, initial_bytes, max_bytes)?
        .into_pair())
}

/// [`entries`] keeping the charged record count, so a traversal that shares one
/// budget across directories can debit the work it actually caused.
pub(crate) fn scan(dir: &Dir, max_entries: usize) -> io::Result<ScanResult> {
    match scan_with_stop(dir, max_entries, &|| None)? {
        ScanOutcome::Complete(result) => Ok(result),
        ScanOutcome::Stopped(_) => Err(io::Error::other(
            "directory enumeration stopped without a stop check",
        )),
    }
}

impl ScanResult {
    /// The list route's shape: entries plus the truncation flag.
    fn into_pair(self) -> (Vec<HandleEntry>, bool) {
        (self.entries, self.truncated)
    }
}

/// [`scan`] that polls a synchronous stop check between Win32 batches.
///
/// The check runs before every query, again before a `ERROR_MORE_DATA` retry,
/// and once more before a completed batch is handled — so a stop is observed
/// even when the batch came back empty or exactly filled the record budget.
pub(crate) fn scan_with_stop(
    dir: &Dir,
    max_entries: usize,
    stop: &dyn Fn() -> Option<ScanStop>,
) -> io::Result<ScanOutcome> {
    scan_with_limits_and_stop(
        dir,
        max_entries,
        INITIAL_BUFFER_BYTES,
        DEFAULT_MAX_BUFFER_BYTES,
        stop,
    )
}

/// [`scan`] with explicit buffer limits.
#[cfg(test)]
pub(crate) fn scan_with_limits(
    dir: &Dir,
    max_entries: usize,
    initial_bytes: usize,
    max_bytes: usize,
) -> io::Result<ScanResult> {
    match scan_with_limits_and_stop(
        dir,
        max_entries,
        initial_bytes,
        max_bytes,
        &|| None,
    )? {
        ScanOutcome::Complete(result) => Ok(result),
        ScanOutcome::Stopped(_) => Err(io::Error::other(
            "directory enumeration stopped without a stop check",
        )),
    }
}

fn scan_with_limits_and_stop(
    dir: &Dir,
    max_entries: usize,
    initial_bytes: usize,
    max_bytes: usize,
    stop: &dyn Fn() -> Option<ScanStop>,
) -> io::Result<ScanOutcome> {
    if initial_bytes < MIN_BUFFER_BYTES {
        return Err(io::Error::other(
            "directory enumeration initial buffer is below the minimum",
        ));
    }
    if initial_bytes % 8 != 0 || max_bytes % 8 != 0 {
        return Err(io::Error::other(
            "directory enumeration buffer limits must be multiples of eight",
        ));
    }
    if initial_bytes > max_bytes {
        return Err(io::Error::other(
            "directory enumeration initial buffer exceeds its ceiling",
        ));
    }
    let file = dir.try_clone()?.into_std_file();
    let handle = file.as_raw_handle() as HANDLE;
    // `u64` keeps the buffer 8-byte aligned, which is the alignment the
    // FILE_ID_BOTH_DIR_INFO contract requires.
    let mut buffer: Vec<u64> = vec![0; initial_bytes.div_ceil(8)];
    let mut entries: Vec<HandleEntry> = Vec::new();
    let mut truncated = false;
    let mut restarted = false;
    let mut undecodable = 0usize;
    let mut truncated_by_undecodable = false;
    let mut budget = max_entries;
    'scan: loop {
        if let Some(reason) = stop() {
            return Ok(ScanOutcome::Stopped(reason));
        }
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
                    if bytes >= max_bytes {
                        return Err(io::Error::other(
                            "directory enumeration exceeded its buffer bound",
                        ));
                    }
                    if let Some(reason) = stop() {
                        return Ok(ScanOutcome::Stopped(reason));
                    }
                    let grown = (bytes * 2).min(max_bytes);
                    buffer.resize(grown.div_ceil(8), 0);
                    continue 'scan;
                }
                Some(ERROR_NO_MORE_FILES) => break 'scan,
                _ => return Err(error),
            }
        }
        restarted = true;
        // A completed batch still observes the stop, even when it is empty or
        // the record budget is now exactly exhausted.
        if let Some(reason) = stop() {
            return Ok(ScanOutcome::Stopped(reason));
        }
        let view = words_to_bytes(&buffer, bytes);
        let batch =
            walk_batch(&view, &mut budget, &mut undecodable, &mut entries)?;
        if batch.exhausted {
            truncated = true;
            truncated_by_undecodable = batch.exhausted_by_undecodable;
            break 'scan;
        }
        if batch.parsed == 0 {
            break 'scan;
        }
    }
    // One last poll: EOF, an empty batch, and record-cap exhaustion all reach
    // this point, so a stop that arrived during the final batch is observed
    // before the scan reports completion.
    if let Some(reason) = stop() {
        return Ok(ScanOutcome::Stopped(reason));
    }
    Ok(ScanOutcome::Complete(ScanResult {
        entries,
        truncated,
        records: max_entries.saturating_sub(budget),
        undecodable,
        truncated_by_undecodable,
    }))
}

/// The native-endian byte view of the words the kernel filled.
///
/// A copy rather than a pointer cast: the parser then works on plain bytes and
/// needs no unsafe code of its own.
fn words_to_bytes(words: &[u64], bytes: usize) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_ne_bytes()).take(bytes).collect()
}

/// Walk every record in one filled buffer, appending representable entries.
///
/// `budget` is the scan's remaining record budget, shared across every batch.
/// One slot is charged for each record except `.` and `..` — including a record
/// whose name cannot be decoded — so the bound counts records examined, not
/// names returned. Returns how many records were examined and whether the
/// budget is now exhausted. End-of-enumeration detection uses `parsed`, so a
/// batch of skipped names still does not look like the end of the scan.
/// How one batch of records ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Batch {
    /// Records examined, dot entries included.
    parsed: usize,
    /// Whether the record budget was exhausted.
    exhausted: bool,
    /// Whether the record that exhausted the budget was undecodable, so the
    /// caller can tell a real overflow from a skipped lookahead.
    exhausted_by_undecodable: bool,
}

fn walk_batch(
    bytes: &[u8],
    budget: &mut usize,
    undecodable: &mut usize,
    entries: &mut Vec<HandleEntry>,
) -> io::Result<Batch> {
    let mut parsed = 0usize;
    let mut offset = 0usize;
    while offset + FILE_NAME_OFFSET <= bytes.len() {
        let Some(record) = read_record(bytes, offset)? else {
            break;
        };
        parsed += 1;
        let dot_entry =
            matches!(record.name.as_deref(), Some(".") | Some(".."));
        if !dot_entry {
            if *budget == 0 {
                return Ok(Batch {
                    parsed,
                    exhausted: true,
                    exhausted_by_undecodable: false,
                });
            }
            *budget -= 1;
            let undecodable_record = record.name.is_none();
            match record.name {
                Some(name) => entries.push(HandleEntry {
                    name,
                    attributes: record.attributes,
                    size: record.size,
                }),
                // A charged record that yields no entry. The caller adds it to
                // its skipped accounting; it still consumed a budget slot.
                None => *undecodable += 1,
            }
            if *budget == 0 {
                return Ok(Batch {
                    parsed,
                    exhausted: true,
                    exhausted_by_undecodable: undecodable_record,
                });
            }
        }
        if record.next == 0 {
            break;
        }
        offset += record.next as usize;
    }
    Ok(Batch { parsed, exhausted: false, exhausted_by_undecodable: false })
}

/// One decoded record, plus where the chain goes next.
struct Record {
    next: u32,
    /// `None` when the name is not valid UTF-16; the caller skips the name but
    /// still advances.
    name: Option<String>,
    attributes: u32,
    size: u64,
}

/// A safe native-endian read of one field at `offset`.
fn field<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    let mut value = [0u8; N];
    value.copy_from_slice(&bytes[offset..offset + N]);
    value
}

/// Decode one `FILE_ID_BOTH_DIR_INFO` record at `offset`.
///
/// `Ok(None)` means the buffer ended before a complete header. A nonzero next
/// offset that is misaligned, does not advance, or leaves no room for the next
/// header is an error, as is a name that overruns its own record.
fn read_record(bytes: &[u8], offset: usize) -> io::Result<Option<Record>> {
    if offset + FILE_NAME_OFFSET > bytes.len() {
        return Ok(None);
    }
    let next = u32::from_ne_bytes(field::<4>(
        bytes,
        offset + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, NextEntryOffset),
    ));
    let attributes = u32::from_ne_bytes(field::<4>(
        bytes,
        offset + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes),
    ));
    let size = i64::from_ne_bytes(field::<8>(
        bytes,
        offset + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile),
    ));
    let name_length = u32::from_ne_bytes(field::<4>(
        bytes,
        offset + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength),
    )) as usize;

    // The record's own extent: the next record, or the end of the buffer.
    let record_end = if next == 0 {
        bytes.len()
    } else {
        let next_offset =
            offset.checked_add(next as usize).ok_or_else(|| {
                io::Error::other(
                    "directory enumeration returned a malformed record chain",
                )
            })?;
        if next_offset % 8 != 0 {
            return Err(io::Error::other(
                "directory enumeration returned an unaligned record chain",
            ));
        }
        if next_offset <= offset {
            return Err(io::Error::other(
                "directory enumeration returned a record chain that cannot advance",
            ));
        }
        if next_offset + FILE_NAME_OFFSET > bytes.len() {
            return Err(io::Error::other(
                "directory enumeration returned a record chain with no room for the next header",
            ));
        }
        next_offset
    };
    if name_length % 2 != 0
        || offset + FILE_NAME_OFFSET + name_length > record_end
    {
        return Err(io::Error::other(
            "directory enumeration returned a record name outside its record",
        ));
    }
    let name_start = offset + FILE_NAME_OFFSET;
    let units: Vec<u16> = (0..name_length / 2)
        .map(|index| {
            u16::from_ne_bytes(field::<2>(bytes, name_start + index * 2))
        })
        .collect();
    Ok(Some(Record {
        next,
        // A name that is not valid UTF-16 cannot be addressed by the string
        // surfaces above this module, so it is skipped rather than altered.
        name: String::from_utf16(&units).ok(),
        attributes,
        size: size as u64,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        FILE_NAME_OFFSET, ScanOutcome, ScanResult, ScanStop, scan_with_stop,
        walk_batch,
    };
    use crate::test_support::unique;
    use std::cell::Cell;

    /// Append one record, padded to the 8-byte chain alignment the API uses.
    fn push_record(out: &mut Vec<u8>, next: u32, name: &[u16]) -> usize {
        let start = out.len();
        let mut record = vec![0u8; FILE_NAME_OFFSET];
        record[0..4].copy_from_slice(&next.to_ne_bytes());
        record[56..60].copy_from_slice(&0u32.to_ne_bytes());
        record[60..64]
            .copy_from_slice(&((name.len() as u32) * 2).to_ne_bytes());
        for unit in name {
            record.extend_from_slice(&unit.to_ne_bytes());
        }
        while record.len() % 8 != 0 {
            record.push(0);
        }
        out.extend_from_slice(&record);
        start
    }

    fn name(value: &str) -> Vec<u16> {
        value.encode_utf16().collect()
    }

    #[test]
    fn a_valid_chain_walks_every_record() {
        let mut bytes = Vec::new();
        let first = push_record(&mut bytes, 0, &name("first.txt"));
        let second = push_record(&mut bytes, 0, &name("second.txt"));
        // Link the first record to the second.
        let next = (second - first) as u32;
        bytes[first..first + 4].copy_from_slice(&next.to_ne_bytes());
        let mut entries = Vec::new();
        let mut budget = 10;
        let mut undecodable = 0usize;
        let batch =
            walk_batch(&bytes, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert_eq!(batch.parsed, 2);
        assert!(!batch.exhausted);
        let names: Vec<&str> =
            entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["first.txt", "second.txt"]);
    }

    #[test]
    fn a_misaligned_next_offset_is_rejected() {
        let mut bytes = Vec::new();
        push_record(&mut bytes, 0, &name("first.txt"));
        bytes[0..4].copy_from_slice(&3u32.to_ne_bytes());
        let mut budget = 10;
        let mut undecodable = 0usize;
        let error =
            walk_batch(&bytes, &mut budget, &mut undecodable, &mut Vec::new())
                .unwrap_err();
        assert!(error.to_string().contains("unaligned"), "{error}");
    }

    #[test]
    fn a_next_offset_with_no_room_for_a_header_is_rejected() {
        let mut bytes = Vec::new();
        push_record(&mut bytes, 0, &name("first.txt"));
        // Aligned and advancing, but nearer the end of the buffer than a whole
        // header allows.
        let next = (bytes.len() - 8) as u32;
        bytes[0..4].copy_from_slice(&next.to_ne_bytes());
        let mut budget = 10;
        let mut undecodable = 0usize;
        let error =
            walk_batch(&bytes, &mut budget, &mut undecodable, &mut Vec::new())
                .unwrap_err();
        assert!(error.to_string().contains("no room"), "{error}");
    }

    #[test]
    fn a_name_that_overruns_its_record_is_rejected() {
        let mut bytes = Vec::new();
        let first = push_record(&mut bytes, 0, &name("first.txt"));
        let second = push_record(&mut bytes, 0, &name("second.txt"));
        let next = (second - first) as u32;
        bytes[first..first + 4].copy_from_slice(&next.to_ne_bytes());
        // The first record claims a name that runs past its own boundary into
        // the second record, while still fitting inside the buffer overall, so
        // only the record-local bound can reject it.
        let crossing = (next as usize - FILE_NAME_OFFSET + 8) as u32;
        bytes[first + 60..first + 64].copy_from_slice(&crossing.to_ne_bytes());
        let mut budget = 10;
        let mut undecodable = 0usize;
        let error =
            walk_batch(&bytes, &mut budget, &mut undecodable, &mut Vec::new())
                .unwrap_err();
        assert!(error.to_string().contains("outside its record"), "{error}");
    }

    #[test]
    fn an_undecodable_name_is_skipped_and_scanning_continues() {
        let mut bytes = Vec::new();
        let first = push_record(&mut bytes, 0, &[0xD800]);
        let second = push_record(&mut bytes, 0, &name("after.txt"));
        let next = (second - first) as u32;
        bytes[first..first + 4].copy_from_slice(&next.to_ne_bytes());
        let mut entries = Vec::new();
        let mut budget = 10;
        let mut undecodable = 0usize;
        let batch =
            walk_batch(&bytes, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert_eq!(
            batch.parsed, 2,
            "the skipped record still advances the cursor"
        );
        assert!(!batch.exhausted);
        let names: Vec<&str> =
            entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["after.txt"]);
    }

    #[test]
    fn the_record_budget_is_shared_across_batches() {
        // Batch one: an undecodable record followed by a representable one.
        let mut first = Vec::new();
        let undecodable = push_record(&mut first, 0, &[0xD800]);
        let keep = push_record(&mut first, 0, &name("keep.txt"));
        let next = (keep - undecodable) as u32;
        first[undecodable..undecodable + 4]
            .copy_from_slice(&next.to_ne_bytes());
        // Batch two: a separate buffer, as the next kernel call would supply.
        let mut second = Vec::new();
        push_record(&mut second, 0, &name("second.txt"));

        let mut budget = 3;
        let mut undecodable = 0usize;
        let mut entries = Vec::new();
        let first_batch =
            walk_batch(&first, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert_eq!(first_batch.parsed, 2);
        assert!(!first_batch.exhausted);
        assert_eq!(
            budget, 1,
            "an undecodable record must consume a budget slot"
        );
        assert_eq!(
            undecodable, 1,
            "the undecodable record is still counted for skipped accounting"
        );
        let second_batch =
            walk_batch(&second, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert_eq!(second_batch.parsed, 1);
        assert!(
            second_batch.exhausted,
            "the second batch may only use the remaining slot"
        );
        assert_eq!(budget, 0);
        let names: Vec<&str> =
            entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["keep.txt", "second.txt"]);
    }

    #[test]
    fn a_scan_stop_is_observed_between_batches() {
        let base = std::env::temp_dir().join(format!(
            "siralos-handle-stop-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // Enough entries that the default 4 KiB buffer needs several batches.
        for index in 0..120 {
            std::fs::write(base.join(format!("f{index:03}.txt")), b"x")
                .unwrap();
        }
        let dir = cap_std::fs::Dir::open_ambient_dir(
            &base,
            cap_std::ambient_authority(),
        )
        .expect("directory handle");
        let complete = scan_with_stop(&dir, 1000, &|| None).unwrap();
        let ScanOutcome::Complete(result) = complete else {
            panic!("the control scan must not stop");
        };
        assert_eq!(
            result.entries.len(),
            120,
            "the fixture must need more than one batch"
        );
        // Poll one and two happen around the first batch; poll three happens
        // before the second batch, so the scan has already enumerated a real
        // batch when it stops.
        for expected in [ScanStop::Cancelled, ScanStop::Deadline] {
            let polls = Cell::new(0usize);
            let stop = || {
                polls.set(polls.get() + 1);
                if polls.get() > 2 { Some(expected) } else { None }
            };
            let outcome = scan_with_stop(&dir, 1000, &stop).unwrap();
            assert!(
                polls.get() >= 3,
                "the stop check must run between batches"
            );
            assert_eq!(
                outcome,
                ScanOutcome::Stopped(expected),
                "both stop reasons travel the same seam"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_capped_scan_polls_the_stop_before_completing() {
        let base = std::env::temp_dir().join(format!(
            "siralos-handle-final-poll-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("note.txt"), b"x").unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(
            &base,
            cap_std::ambient_authority(),
        )
        .expect("directory handle");
        // Control: a one-record cap completes with the single entry.
        let complete = scan_with_stop(&dir, 1, &|| None).unwrap();
        let ScanOutcome::Complete(result) = complete else {
            panic!("the control scan must complete");
        };
        assert_eq!(result.entries.len(), 1);
        // The query and the batch handling run (two polls), then the stop fires
        // at the final poll before completion is constructed.
        let polls = Cell::new(0usize);
        let stop = || {
            polls.set(polls.get() + 1);
            if polls.get() >= 3 { Some(ScanStop::Cancelled) } else { None }
        };
        let outcome = scan_with_stop(&dir, 1, &stop).unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert!(polls.get() >= 3, "the final poll must run");
        assert_eq!(outcome, ScanOutcome::Stopped(ScanStop::Cancelled));
    }

    #[test]
    fn an_undecodable_lookahead_record_contributes_no_skip() {
        // Case A: undecodable first, representable extra. The extra record is
        // the one that exhausts the budget, so the undecodable one is in budget.
        let mut first = Vec::new();
        let head = push_record(&mut first, 0, &[0xD800]);
        let tail = push_record(&mut first, 0, &name("extra.txt"));
        let next = (tail - head) as u32;
        first[head..head + 4].copy_from_slice(&next.to_ne_bytes());
        let mut budget = 2;
        let mut undecodable = 0usize;
        let mut entries = Vec::new();
        let batch =
            walk_batch(&first, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert!(batch.exhausted);
        assert!(!batch.exhausted_by_undecodable);
        let scan = ScanResult {
            entries,
            truncated: true,
            records: 2,
            undecodable,
            truncated_by_undecodable: batch.exhausted_by_undecodable,
        };
        assert_eq!(
            scan.in_budget_undecodable(),
            1,
            "the undecodable record was within the budget"
        );

        // Case B: representable first, undecodable extra. The extra record only
        // establishes overflow, so nothing is skipped.
        let mut second = Vec::new();
        let head = push_record(&mut second, 0, &name("keep.txt"));
        let tail = push_record(&mut second, 0, &[0xD800]);
        let next = (tail - head) as u32;
        second[head..head + 4].copy_from_slice(&next.to_ne_bytes());
        let mut budget = 2;
        let mut undecodable = 0usize;
        let mut entries = Vec::new();
        let batch =
            walk_batch(&second, &mut budget, &mut undecodable, &mut entries)
                .unwrap();
        assert!(batch.exhausted);
        assert!(batch.exhausted_by_undecodable);
        let scan = ScanResult {
            entries,
            truncated: true,
            records: 2,
            undecodable,
            truncated_by_undecodable: batch.exhausted_by_undecodable,
        };
        assert_eq!(
            scan.in_budget_undecodable(),
            0,
            "the lookahead record contributes no skip"
        );
    }
}
