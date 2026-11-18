#![cfg(windows)]
//! Handle-bound search traversal (Phase 2a; Windows scoped search session).
//!
//! The live search route resolves a pathname, walks it with
//! `std::fs::read_dir`, and reads each file by path. This route never
//! re-resolves an authorized name: it starts from a workspace directory handle
//! the fixture opened, opens one validated component per no-follow open
//! relative to the handle before it, enumerates each verified directory with
//! [`handle_dir`], and reads bytes from the verified file handle through
//! [`read_complete_bounded`].
//!
//! Every policy, exclusion, and protected-path decision uses the workspace
//! relative name derived from the opened handle, so the gates see the object
//! that was actually opened rather than the requested spelling.
//!
//! Matching, ordering, counters, and bounds come from the live search module:
//! [`scan_file_lines`] produces the matches, [`compare_matches`] orders them,
//! and the same [`WorkspaceLimits`] and [`TruncationReason`] values bound the
//! work. Only the traversal is new, and it stays private to this module.

use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::{Dir, OpenOptions};
use std::time::{Duration, Instant};

use siralos_core::provider::CancellationSignal;
use siralos_core::tool::permission::ReadPolicy;
use siralos_core::workspace::bounds::WorkspaceLimits;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES, decode_utf8,
    is_link_or_reparse, is_model_protected_workspace_path, looks_binary,
    read_complete_bounded,
};
use crate::workspace::handle_dir;
use crate::workspace::handle_read::{gate_reason, handle_relative_name};
use crate::workspace::list::excluded_component;
use crate::workspace::search::{
    FileScan, SearchInput, SearchMatch, SearchOutcome, TruncationReason,
    child_relative_path, compare_matches, scan_file_lines,
};

/// One pending directory in the handle-bound traversal.
struct Pending {
    directory: Dir,
    relative: String,
    depth: usize,
}

/// Search the workspace subtree by enumerating and reading authorized handles.
pub(crate) fn search_handle_bound(
    workspace: &Dir,
    input: &SearchInput,
    limits: &WorkspaceLimits,
    policy: &ReadPolicy,
    cancellation: CancellationSignal<'_>,
) -> SearchOutcome {
    let requested = match WorkspaceRelativePath::parse(&input.path) {
        Ok(path) => path,
        Err(rejection) => {
            return SearchOutcome::Denied { message: rejection.to_string() };
        }
    };
    let requested = requested.as_str().to_owned();
    // The live route's early gates, in its order, with its messages.
    if let Some(component) =
        excluded_component(&requested, &DEFAULT_EXCLUDED_DIRECTORIES)
    {
        return SearchOutcome::Denied {
            message: format!(
                "Path is inside the excluded directory {component}."
            ),
        };
    }
    if is_model_protected_workspace_path(&requested) {
        return SearchOutcome::Denied {
            message:
                "Path is protected from model-facing workspace inspection."
                    .to_owned(),
        };
    }
    if let Err(reason) = crate::workspace::authorize_read(&requested, policy) {
        return SearchOutcome::Denied { message: reason };
    }
    if cancellation.is_cancelled() {
        return SearchOutcome::Cancelled;
    }

    // Walk to the requested root one component at a time, verifying each
    // opened object through its own handle.
    let parsed = WorkspaceRelativePath::parse(&requested)
        .expect("the path was validated above");
    let components = parsed.components();
    let mut current: Option<Dir> = None;
    for component in &components {
        let opened = match current.as_ref() {
            None => workspace.open_dir_nofollow(component),
            Some(directory) => directory.open_dir_nofollow(component),
        };
        let directory = match opened {
            Ok(directory) => directory,
            Err(_) => {
                return SearchOutcome::Denied {
                    message: "Path crosses a link or reparse point."
                        .to_owned(),
                };
            }
        };
        match opened_metadata(&directory) {
            Some(metadata)
                if !is_link_or_reparse(&metadata) && metadata.is_dir() => {}
            Some(metadata) if is_link_or_reparse(&metadata) => {
                return SearchOutcome::Denied {
                    message: "Path crosses a link or reparse point."
                        .to_owned(),
                };
            }
            _ => {
                return SearchOutcome::Denied {
                    message: "Target is not a directory.".to_owned(),
                };
            }
        }
        current = Some(directory);
    }
    let root_dir = match current.as_ref() {
        Some(directory) => directory,
        None => workspace,
    };
    let root_relative = if components.is_empty() {
        ".".to_owned()
    } else {
        match verified_name(workspace, root_dir) {
            Some(name) => name,
            None => {
                return SearchOutcome::Denied {
                    message: "Path cannot be verified from the opened handle."
                        .to_owned(),
                };
            }
        }
    };
    if let Some(reason) = gate_reason(&root_relative, policy) {
        return SearchOutcome::Denied { message: reason };
    }

    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut scanned_files: u64 = 0;
    let mut skipped_files: u64 = 0;
    let mut directories_visited: u64 = 0;
    let mut entries_examined: u64 = 0;
    let mut files_considered: u64 = 0;
    let mut input_bytes: u64 = 0;
    let mut output_bytes: u64 = 0;
    let mut truncated = false;
    let mut truncation_reason: Option<TruncationReason> = None;
    let deadline =
        Instant::now() + Duration::from_millis(limits.max_search_duration_ms);
    macro_rules! stop_search {
        ($reason:expr) => {
            truncated = true;
            truncation_reason = Some($reason);
            return finish(
                input,
                root_relative,
                matches,
                scanned_files,
                skipped_files,
                truncated,
                truncation_reason,
            );
        };
    }
    let root_handle = match root_dir.try_clone() {
        Ok(handle) => handle,
        Err(_) => {
            skipped_files = skipped_files.saturating_add(1);
            stop_search!(TruncationReason::Unreadable);
        }
    };
    let mut pending: Vec<Pending> = vec![Pending {
        directory: root_handle,
        relative: root_relative.clone(),
        depth: 0,
    }];
    while let Some(directory) = pending.pop() {
        if cancellation.is_cancelled() {
            return SearchOutcome::Cancelled;
        }
        if Instant::now() >= deadline {
            stop_search!(TruncationReason::TimeBudget);
        }
        directories_visited += 1;
        if directories_visited > limits.max_search_directories as u64 {
            stop_search!(TruncationReason::DirectoryBudget);
        }
        if directory.depth > limits.max_search_depth {
            stop_search!(TruncationReason::DepthBudget);
        }
        // One entry budget across every directory and batch. The scan is asked
        // for one record beyond the remaining budget: that lookahead can only
        // establish that a real record exceeds the budget, so a directory that
        // ends exactly at the budget is still processed.
        let remaining = limits
            .max_search_entries
            .saturating_sub(entries_examined as usize);
        let lookahead = remaining.saturating_add(1);
        let stop = || {
            if cancellation.is_cancelled() {
                Some(handle_dir::ScanStop::Cancelled)
            } else if Instant::now() >= deadline {
                Some(handle_dir::ScanStop::Deadline)
            } else {
                None
            }
        };
        let scan = match handle_dir::scan_with_stop(
            &directory.directory,
            lookahead,
            &stop,
        ) {
            Ok(handle_dir::ScanOutcome::Complete(scan)) => scan,
            Ok(handle_dir::ScanOutcome::Stopped(
                handle_dir::ScanStop::Cancelled,
            )) => return SearchOutcome::Cancelled,
            Ok(handle_dir::ScanOutcome::Stopped(
                handle_dir::ScanStop::Deadline,
            )) => {
                stop_search!(TruncationReason::TimeBudget);
            }
            Err(_) => {
                if cancellation.is_cancelled() {
                    return SearchOutcome::Cancelled;
                }
                skipped_files = skipped_files.saturating_add(1);
                stop_search!(TruncationReason::Unreadable);
            }
        };
        entries_examined =
            entries_examined.saturating_add(scan.records as u64);
        // Charged records with undecodable names yield no entry and are
        // reported as skipped work. On overflow the lookahead record only
        // established the overflow, so it contributes no skip.
        let in_budget_skips = scan.in_budget_undecodable();
        if scan.records > remaining {
            skipped_files =
                skipped_files.saturating_add(in_budget_skips as u64);
            stop_search!(TruncationReason::EntryBudget);
        }
        skipped_files = skipped_files.saturating_add(in_budget_skips as u64);
        let mut entries = scan.entries;
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in entries {
            if cancellation.is_cancelled() {
                return SearchOutcome::Cancelled;
            }
            if Instant::now() >= deadline {
                stop_search!(TruncationReason::TimeBudget);
            }
            let expected =
                child_relative_path(&directory.relative, &entry.name);
            if excluded_component(&expected, &DEFAULT_EXCLUDED_DIRECTORIES)
                .is_some()
            {
                continue;
            }
            // Gate before opening: a denied or protected child is never
            // opened, never counted as scanned work, and never disclosed as a
            // skipped entry. Omission is the scoped contract.
            if gate_reason(&expected, policy).is_some() {
                continue;
            }
            // The record's type is a hint; the opened object is verified below.
            if entry.is_reparse_point() {
                skipped_files += 1;
                continue;
            }
            if entry.is_directory() {
                let opened =
                    directory.directory.open_dir_nofollow(&entry.name);
                let child = match opened {
                    Ok(child) => child,
                    Err(_) => {
                        if cancellation.is_cancelled() {
                            return SearchOutcome::Cancelled;
                        }
                        skipped_files = skipped_files.saturating_add(1);
                        continue;
                    }
                };
                match opened_metadata(&child) {
                    Some(metadata)
                        if !is_link_or_reparse(&metadata)
                            && metadata.is_dir() => {}
                    _ => {
                        skipped_files = skipped_files.saturating_add(1);
                        continue;
                    }
                }
                let Some(verified) = verified_name(workspace, &child) else {
                    skipped_files = skipped_files.saturating_add(1);
                    continue;
                };
                if !inside_root(&verified, &root_relative)
                    || gate_reason(&verified, policy).is_some()
                {
                    skipped_files = skipped_files.saturating_add(1);
                    continue;
                }
                pending.push(Pending {
                    directory: child,
                    relative: verified,
                    depth: directory.depth + 1,
                });
                continue;
            }
            // File hint: open it no-follow and verify the opened object.
            let mut options = OpenOptions::new();
            options.read(true);
            options.follow(FollowSymlinks::No);
            let opened = directory.directory.open_with(&entry.name, &options);
            let file = match opened {
                Ok(file) => file.into_std(),
                Err(_) => {
                    if cancellation.is_cancelled() {
                        return SearchOutcome::Cancelled;
                    }
                    skipped_files = skipped_files.saturating_add(1);
                    continue;
                }
            };
            let metadata = match file.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    skipped_files = skipped_files.saturating_add(1);
                    continue;
                }
            };
            if is_link_or_reparse(&metadata) || !metadata.is_file() {
                skipped_files += 1;
                continue;
            }
            let Some(verified) = verified_file_name(workspace, &file) else {
                skipped_files += 1;
                continue;
            };
            if !inside_root(&verified, &root_relative)
                || gate_reason(&verified, policy).is_some()
            {
                skipped_files += 1;
                continue;
            }
            files_considered += 1;
            if files_considered > limits.max_search_files_considered as u64 {
                stop_search!(TruncationReason::FileBudget);
            }
            if metadata.len() > limits.max_search_file_size_bytes as u64 {
                skipped_files += 1;
                continue;
            }
            if scanned_files >= limits.max_search_files as u64 {
                stop_search!(TruncationReason::ScanBudget);
            }
            if cancellation.is_cancelled() {
                return SearchOutcome::Cancelled;
            }
            // The deadline is checked before the bytes are read, not only
            // between batches.
            if Instant::now() >= deadline {
                stop_search!(TruncationReason::TimeBudget);
            }
            // Count the file only once the read is about to start, so a stop
            // taken above is not charged as a scanned file.
            scanned_files += 1;
            let mut file = file;
            let bytes = match read_complete_bounded(
                &mut file,
                limits.max_search_file_size_bytes,
            ) {
                Ok(BoundedReadOutcome::Complete(bytes)) => bytes,
                _ => {
                    if cancellation.is_cancelled() {
                        return SearchOutcome::Cancelled;
                    }
                    skipped_files = skipped_files.saturating_add(1);
                    stop_search!(TruncationReason::Unreadable);
                }
            };
            input_bytes += bytes.len() as u64;
            if input_bytes > limits.max_search_input_bytes as u64 {
                stop_search!(TruncationReason::InputBudget);
            }
            if looks_binary(&bytes) {
                skipped_files += 1;
                continue;
            }
            let text = match decode_utf8(&bytes) {
                Some(text) => text,
                None => {
                    skipped_files += 1;
                    continue;
                }
            };
            match scan_file_lines(
                &text,
                &verified,
                input,
                limits,
                &mut output_bytes,
                &mut matches,
                &|| cancellation.is_cancelled(),
                deadline,
            ) {
                FileScan::Done => {}
                FileScan::Cancelled => return SearchOutcome::Cancelled,
                FileScan::Truncated(reason) => {
                    stop_search!(reason);
                }
            }
        }
    }
    if cancellation.is_cancelled() {
        return SearchOutcome::Cancelled;
    }
    finish(
        input,
        root_relative,
        matches,
        scanned_files,
        skipped_files,
        truncated,
        truncation_reason,
    )
}

/// Assemble the outcome with the shared ordering.
#[allow(clippy::too_many_arguments)]
fn finish(
    input: &SearchInput,
    path: String,
    mut matches: Vec<SearchMatch>,
    scanned_files: u64,
    skipped_files: u64,
    truncated: bool,
    truncation_reason: Option<TruncationReason>,
) -> SearchOutcome {
    matches.sort_by(compare_matches);
    SearchOutcome::Success {
        query: input.query.clone(),
        path,
        matches,
        scanned_files,
        skipped_files,
        truncated,
        truncation_reason,
    }
}

/// Metadata of an opened directory handle.
fn opened_metadata(directory: &Dir) -> Option<std::fs::Metadata> {
    directory.try_clone().ok()?.into_std_file().metadata().ok()
}

/// The verified workspace-relative name of an opened directory handle.
fn verified_name(workspace: &Dir, directory: &Dir) -> Option<String> {
    let file = directory.try_clone().ok()?.into_std_file();
    handle_relative_name(workspace, &file).map(|name| name.as_str().to_owned())
}

/// The verified workspace-relative name of an opened file handle.
fn verified_file_name(
    workspace: &Dir,
    file: &std::fs::File,
) -> Option<String> {
    handle_relative_name(workspace, file).map(|name| name.as_str().to_owned())
}

/// Whether a verified name stays inside the verified search subtree.
fn inside_root(relative: &str, root: &str) -> bool {
    root == "."
        || relative == root
        || relative.starts_with(&format!("{root}/"))
}

#[cfg(test)]
mod tests {
    use super::search_handle_bound;
    use crate::test_support::unique;
    use crate::workspace::search::{
        SearchInput, SearchOutcome, TruncationReason,
    };
    use siralos_core::provider::{CancellationSignal, CancellationToken};
    use siralos_core::tool::permission::ReadPolicy;
    use siralos_core::workspace::bounds::{WORKSPACE_LIMITS, WorkspaceLimits};
    use std::path::PathBuf;

    fn workspace() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "siralos-handle-search-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a").join("b")).unwrap();
        std::fs::create_dir_all(base.join("c")).unwrap();
        std::fs::write(base.join("a").join("first.txt"), b"needle one\n")
            .unwrap();
        std::fs::write(
            base.join("a").join("b").join("second.txt"),
            b"needle two\n",
        )
        .unwrap();
        std::fs::write(base.join("c").join("third.txt"), b"nothing here\n")
            .unwrap();
        base
    }

    fn input(query: &str, max_results: usize) -> SearchInput {
        SearchInput {
            query: query.to_owned(),
            path: ".".to_owned(),
            max_results,
        }
    }

    fn run(
        base: &std::path::Path,
        input: &SearchInput,
        limits: &WorkspaceLimits,
        token: &CancellationToken,
    ) -> SearchOutcome {
        let dir = cap_std::fs::Dir::open_ambient_dir(
            base,
            cap_std::ambient_authority(),
        )
        .expect("workspace handle");
        let signal: CancellationSignal<'_> = token.signal();
        search_handle_bound(
            &dir,
            input,
            limits,
            &ReadPolicy::allow_all(),
            signal,
        )
    }

    #[test]
    fn the_handle_bound_search_stops_at_the_entry_budget() {
        let base = workspace();
        let token = CancellationToken::new();
        let limits =
            WorkspaceLimits { max_search_entries: 3, ..WORKSPACE_LIMITS };
        let outcome = run(&base, &input("needle", 10), &limits, &token);
        let _ = std::fs::remove_dir_all(&base);
        let SearchOutcome::Success { truncated, truncation_reason, .. } =
            outcome
        else {
            panic!("expected a successful truncated search: {outcome:?}");
        };
        assert!(truncated, "a small entry budget must truncate");
        assert_eq!(
            truncation_reason,
            Some(TruncationReason::EntryBudget),
            "the shared entry budget must be reported"
        );
    }

    #[test]
    fn the_handle_bound_search_honors_max_results() {
        let base = workspace();
        let token = CancellationToken::new();
        let outcome =
            run(&base, &input("needle", 1), &WORKSPACE_LIMITS, &token);
        let _ = std::fs::remove_dir_all(&base);
        let SearchOutcome::Success {
            matches,
            truncated,
            truncation_reason,
            ..
        } = outcome
        else {
            panic!("expected a successful search: {outcome:?}");
        };
        assert_eq!(matches.len(), 1);
        assert!(truncated);
        assert_eq!(truncation_reason, Some(TruncationReason::MatchLimit));
    }

    #[test]
    fn the_handle_bound_search_reports_cancellation() {
        let base = workspace();
        let token = CancellationToken::new();
        token.cancel();
        let outcome =
            run(&base, &input("needle", 10), &WORKSPACE_LIMITS, &token);
        let _ = std::fs::remove_dir_all(&base);
        assert!(matches!(outcome, SearchOutcome::Cancelled), "{outcome:?}");
    }

    /// One directory holding exactly one matching file.
    fn flat_workspace() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "siralos-handle-flat-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("note.txt"), b"needle here\n").unwrap();
        base
    }

    #[test]
    fn the_handle_bound_search_keeps_an_exact_fit_entry_budget() {
        let base = flat_workspace();
        let token = CancellationToken::new();
        // One record, one-record budget: the lookahead may not turn this into
        // an overflow.
        let limits =
            WorkspaceLimits { max_search_entries: 1, ..WORKSPACE_LIMITS };
        let request = input("needle", 10);
        let scoped = run(&base, &request, &limits, &token);
        let live = crate::workspace::search::search(
            &base,
            &request,
            &limits,
            false,
            &ReadPolicy::allow_all(),
        );
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(
            scoped, live,
            "an exact-fit budget must match the live route exactly"
        );
        let SearchOutcome::Success {
            matches, scanned_files, truncated, ..
        } = scoped
        else {
            panic!("expected a successful search: {scoped:?}");
        };
        assert_eq!(matches.len(), 1);
        assert_eq!(scanned_files, 1);
        assert!(!truncated, "an exact fit is not truncation");
    }

    #[test]
    fn the_handle_bound_search_reports_the_time_budget() {
        let base = workspace();
        let token = CancellationToken::new();
        let limits =
            WorkspaceLimits { max_search_duration_ms: 0, ..WORKSPACE_LIMITS };
        let outcome = run(&base, &input("needle", 10), &limits, &token);
        let _ = std::fs::remove_dir_all(&base);
        let SearchOutcome::Success { truncation_reason, .. } = outcome else {
            panic!("expected a successful search: {outcome:?}");
        };
        assert_eq!(truncation_reason, Some(TruncationReason::TimeBudget));
    }
}
