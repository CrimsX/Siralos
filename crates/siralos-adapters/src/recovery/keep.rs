//! Keeping the exact verified artifact (item 5, slice S6).
//!
//! `siralos recovery keep --stage DIR` is the one action slice S5 left open:
//! install the artifact a complete passing attempt verified, into the module
//! path the workspace declaration names. The command refuses unless the staged
//! ledger ends in a complete pass, both generated report files exist, the
//! attempt plan is the passing attempt's plan, the built artifact still hashes
//! to the plan's recorded output digest and to the workspace declaration's
//! output digest, and the declared module digest agrees with its manifest.
//!
//! Every precondition is decided before a byte is written by the shared
//! read-only [`crate::recovery::probe::probe_keep`] probe, which the recovery
//! preview calls too so eligibility cannot drift from the install. The install
//! then stages the replacement component, module manifest, and workspace record
//! beside their targets, and commits them with the repository's atomic writer.
//! The lock is rewritten last through `crate::lockfile::rewrite_workspace_lock`,
//! which re-verifies the declared build against the now-installed bytes and
//! preserves the Host composition block. A failed commit, observer, or final
//! verification restores every replaced target from the exact bytes read
//! before the first replacement, so the previous component, manifest, record,
//! and lock stay byte-identical. Only a restoration failure reports
//! `RECOVERY_KEEP_ROLLBACK_FAILED`; the ordinary failure is a rolled-back
//! `RECOVERY_KEEP_INSTALL_FAILED`.
//!
//! This is an explicit operator command, like `siralos lock`, not a
//! model-facing tool: it grants no approval, checkpoint, or execution authority
//! and its only writes are the four targets above.
//!
//! Scope of the atomicity claim: it covers every failure this command handles,
//! including a failed replacement, a failed observer, and a final verification
//! failure. A process killed between two separate commits cannot be rolled back
//! by the next run (there is no cross-file journal); the coherence checks then
//! refuse with a typed code rather than guess which side to trust, so an
//! operator must reconcile the declaration, manifest, and lock.

use std::path::Path;

use siralos_core::identity::sha256_hex;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};

use crate::atomic::{StagedWrite, stage_atomic};
use crate::lockfile::{
    LockVerification, rewrite_workspace_lock, verify_workspace_lock,
};
use crate::module::manifest::MAX_COMPONENT_BYTES;
use crate::recovery::probe::{
    PreparedKeep, Replacement, probe_keep, read_bounded,
};
use crate::workspace::fs::MUTATION_TEMP_PREFIX;

/// One file the install may replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepTarget {
    /// The module component named by the module manifest.
    Component,
    /// The module manifest's declared component digest.
    Manifest,
    /// The workspace record's declared component digest.
    Record,
    /// The workspace lock's module and build identities.
    Lock,
}

impl KeepTarget {
    /// The stable token used for the staging file name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Manifest => "manifest",
            Self::Record => "record",
            Self::Lock => "lock",
        }
    }
}

/// Why one install observation failed.
///
/// The observer owns the decision; the install only needs the typed fact that
/// it failed, so the failure carries no message and no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepFault;

/// The seam one install is observed through.
///
/// The production implementation observes nothing. A test can fail the install
/// after every replacement is staged, or after one replacement is committed, to
/// prove that nothing partial survives.
pub trait KeepObserver {
    /// Called once after every replacement is staged and before the first
    /// commit. Returning an error fails the install with nothing replaced.
    ///
    /// # Errors
    ///
    /// The observer decides; the install maps any error to
    /// `RECOVERY_KEEP_INSTALL_FAILED` and restores every replaced target.
    fn after_staging(&mut self) -> Result<(), KeepFault> {
        Ok(())
    }

    /// Called after one target was replaced, in install order. Returning an
    /// error fails the install and restores every replaced target.
    ///
    /// # Errors
    ///
    /// The observer decides; the install maps any error to
    /// `RECOVERY_KEEP_INSTALL_FAILED` and restores every replaced target.
    fn after_commit(&mut self, _target: KeepTarget) -> Result<(), KeepFault> {
        Ok(())
    }
}

/// The production observer: nothing is observed and nothing fails.
#[derive(Debug, Clone, Copy, Default)]
pub struct SilentKeepObserver;

impl KeepObserver for SilentKeepObserver {}

/// What one successful keep invocation installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptArtifact {
    module_id: String,
    artifact_digest: String,
    already_current: bool,
    lock_current: bool,
}

impl KeptArtifact {
    /// The declared module id.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The verified artifact digest, lowercase hexadecimal.
    #[must_use]
    pub fn artifact_digest(&self) -> &str {
        &self.artifact_digest
    }

    /// Whether every target already held the verified bytes, so nothing was
    /// written.
    #[must_use]
    pub fn already_current(&self) -> bool {
        self.already_current
    }

    /// Whether the workspace lock verifies current after the command.
    #[must_use]
    pub fn lock_current(&self) -> bool {
        self.lock_current
    }
}

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

/// The install failure refusal: every replaced target was restored.
pub(crate) fn install_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepInstallFailed,
        "the install failed and every replaced target was restored",
    )
}

fn rollback_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepRollbackFailed,
        "the install failed and a replaced target could not be restored",
    )
}

/// Keep the exact artifact one complete passing attempt verified.
///
/// # Errors
///
/// Returns RECOVERY_KEEP_INCOMPLETE when the staged ledger does not end in a
/// complete pass, RECOVERY_KEEP_REPORT_MISSING when either generated report is
/// absent, RECOVERY_ATTEMPT_PLAN_INVALID when the attempt plan is missing, the
/// binding refusals when the stage changed after the attempt, BUILD_OUTPUT_DRIFT
/// when the staged artifact or the declared output digest drifted,
/// RECOVERY_STAGE_INSIDE_REPOSITORY when the stage sits in the repository,
/// RECOVERY_STAGE_DECLARATION_INVALID when the workspace declaration is not one
/// usable module, RECOVERY_KEEP_MODULE_PATH_INVALID for a missing, linked, or
/// escaping module path, COMPONENT_DIGEST_MISMATCH when the declared digest
/// disagrees with the manifest, RECOVERY_KEEP_LOCK_INVALID when the workspace
/// lock cannot describe the installed module, and the install refusals when a
/// replacement or its restoration fails.
pub fn keep(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
) -> Result<KeptArtifact, RecoveryRefusal> {
    keep_with_observer(stage, workspace, repository, &mut SilentKeepObserver)
}

/// Keep the exact verified artifact and observe the install boundaries.
///
/// This is `keep` with the one test seam the atomicity proof needs; the
/// production entry passes `SilentKeepObserver`. The pre-write checks come
/// from [`probe_keep`], the same read-only probe the recovery preview uses;
/// the install still re-verifies the installed component and lock at commit.
///
/// # Errors
///
/// Returns every `keep` refusal.
pub fn keep_with_observer<O: KeepObserver>(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
    observer: &mut O,
) -> Result<KeptArtifact, RecoveryRefusal> {
    probe_keep(stage, workspace, repository)?.install(observer)
}

impl Replacement {
    /// Restore this replacement's old bytes, requiring the new bytes still on
    /// disk (a compare-and-swap so a concurrent change is not overwritten).
    fn restore(&self) -> bool {
        let expected = sha256_hex(&self.new_bytes);
        match stage_atomic(
            &self.directory,
            &self.file_name,
            &format!("{MUTATION_TEMP_PREFIX}keep-{}", self.target.as_str()),
            &self.old_bytes,
            None,
        ) {
            Ok(staged) => staged.commit_if_digest(&expected).is_ok(),
            Err(_) => false,
        }
    }
}

impl PreparedKeep {
    /// Install the planned replacements, or restore everything on failure.
    fn install<O: KeepObserver>(
        mut self,
        observer: &mut O,
    ) -> Result<KeptArtifact, RecoveryRefusal> {
        let already_current = self.already_current();
        if !already_current {
            self.install_inner(observer)?;
        }
        Ok(KeptArtifact {
            module_id: self.module_id,
            artifact_digest: self.artifact_digest,
            already_current,
            lock_current: true,
        })
    }

    fn install_inner<O: KeepObserver>(
        &mut self,
        observer: &mut O,
    ) -> Result<(), RecoveryRefusal> {
        let mut staged: Vec<(Replacement, StagedWrite)> =
            Vec::with_capacity(self.replacements.len());
        for replacement in self.replacements.drain(..) {
            let write = stage_atomic(
                &replacement.directory,
                &replacement.file_name,
                &format!(
                    "{MUTATION_TEMP_PREFIX}keep-{}",
                    replacement.target.as_str()
                ),
                &replacement.new_bytes,
                None,
            );
            match write {
                Ok(write) => staged.push((replacement, write)),
                Err(_) => return Err(install_failed()),
            }
        }
        if observer.after_staging().is_err() {
            return Err(install_failed());
        }
        let mut committed: Vec<Replacement> = Vec::new();
        for (replacement, write) in staged {
            let expected = sha256_hex(&replacement.old_bytes);
            if write.commit_if_digest(&expected).is_err() {
                return Err(self.rollback(&committed, false));
            }
            let target = replacement.target;
            committed.push(replacement);
            if observer.after_commit(target).is_err() {
                return Err(self.rollback(&committed, false));
            }
        }
        if !read_bounded(&self.component_path, MAX_COMPONENT_BYTES)
            .is_some_and(|bytes| sha256_hex(&bytes) == self.artifact_digest)
        {
            return Err(self.rollback(&committed, false));
        }
        let mut lock_written = false;
        if !self.lock_current {
            let rewritten = rewrite_workspace_lock(
                &self.workspace,
                &self.observed_lock,
                &self.observed_lock_digest,
                &self.current_lock,
            );
            if rewritten.is_err() {
                return Err(self.rollback(&committed, false));
            }
            lock_written = true;
            if observer.after_commit(KeepTarget::Lock).is_err() {
                return Err(self.rollback(&committed, lock_written));
            }
        }
        if !matches!(
            verify_workspace_lock(&self.workspace, &self.current_lock),
            Ok(LockVerification::Current)
        ) {
            return Err(self.rollback(&committed, lock_written));
        }
        Ok(())
    }

    /// Restore every replaced target, newest first, then report the right code.
    fn rollback(
        &self,
        committed: &[Replacement],
        lock_written: bool,
    ) -> RecoveryRefusal {
        let mut restored = true;
        if lock_written {
            restored &= self.restore_lock();
        }
        for replacement in committed.iter().rev() {
            restored &= replacement.restore();
        }
        if restored { install_failed() } else { rollback_failed() }
    }

    /// Restore the exact lock bytes observed before the install.
    fn restore_lock(&self) -> bool {
        let Some(current) =
            crate::lockfile::render_workspace_lock(&self.current_lock).ok()
        else {
            return false;
        };
        let expected = sha256_hex(current.as_bytes());
        match stage_atomic(
            &self.workspace,
            "siralos.lock",
            &format!("{MUTATION_TEMP_PREFIX}keep-lock"),
            &self.observed_lock_bytes,
            None,
        ) {
            Ok(staged) => staged.commit_if_digest(&expected).is_ok(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests;
