//! Real PR, launcher file, retry pacing, and Windows removal methods on [`SystemDispatchHost`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agents::MergeMethod;

use super::super::{
    cleanup::{RemovalBlock, RemovalState},
    pr, HostPlatform, PrLookup, PullRequest,
};
use super::git::{leftover_state, system_remove_git_worktree, REMOVAL_STARTED};
use super::{SystemDispatchHost, REMOVAL_RETRY_DELAY, REMOVAL_TIMEOUT};

/// Windows' MAX_PATH, in UTF-16 units, including the terminating null.
pub(in crate::dispatch) const MAX_PATH: usize = 260;

/// Whether any path under `root` is too long for Git to delete without `core.longpaths`.
pub(in crate::dispatch) fn has_long_path(root: &Path) -> Result<bool, String> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if path.to_string_lossy().encode_utf16().count() >= MAX_PATH {
                return Ok(true);
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            }
        }
    }
    Ok(false)
}

/// Windows refuses to rename a directory while any process holds a handle inside it without
/// delete sharing (an open file, a running program, a shell's working directory): the same
/// handles that would stop a removal halfway. Rename the checkout aside and straight back.
pub(in crate::dispatch) fn worktree_in_use(worktree: &Path) -> Result<bool, String> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    restore_checked_aside(worktree)?;
    let aside = checked_aside(worktree);
    match std::fs::rename(worktree, &aside) {
        Ok(()) => std::fs::rename(&aside, worktree)
            .map(|()| false)
            .map_err(|error| {
                format!(
                    "could not move {} back from {}: {error}",
                    worktree.display(),
                    aside.display()
                )
            }),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(ACCESS_DENIED | SHARING_VIOLATION)
            ) =>
        {
            Ok(true)
        }
        Err(error) => Err(format!("could not check {}: {error}", worktree.display())),
    }
}

/// Where [`worktree_in_use`] moves a checkout for the moment of its check.
pub(in crate::dispatch) fn checked_aside(worktree: &Path) -> PathBuf {
    let mut aside = worktree.as_os_str().to_owned();
    aside.push(".tsk-cleanup-check");
    PathBuf::from(aside)
}

/// Move back a checkout an interrupted [`worktree_in_use`] left aside, before anything reads
/// the worktree as missing and records it cleaned.
pub(in crate::dispatch) fn restore_checked_aside(worktree: &Path) -> Result<(), String> {
    let aside = checked_aside(worktree);
    if worktree.symlink_metadata().is_err() && aside.is_dir() {
        std::fs::rename(&aside, worktree).map_err(|error| {
            format!(
                "could not move {} back from {}: {error}",
                worktree.display(),
                aside.display()
            )
        })?;
    }
    Ok(())
}

/// Whether a launcher's or removal mark's `modified` time falls inside the pending `window`
/// (treating future timestamps from clock skew as pending so a fresh launch is never doubled).
pub(in crate::dispatch) fn is_pending_mtime(
    modified: std::time::SystemTime,
    now: std::time::SystemTime,
    window: Duration,
) -> bool {
    match now.duration_since(modified) {
        Ok(age) => age < window,
        Err(_) => true,
    }
}

impl SystemDispatchHost {
    pub(super) fn pull_request_impl(&mut self, project: &Path, branch: &str) -> PrLookup {
        let noted = self
            .merged
            .lock()
            .ok()
            .and_then(|mut merged| merged.remove(&(project.to_path_buf(), branch.to_string())));
        match noted {
            Some(pr) => Ok(Some(pr)),
            None => pr::system_pull_request(&self.gh, project, branch),
        }
    }

    pub(super) fn note_merged_impl(&mut self, project: &Path, branch: &str, pr: &PullRequest) {
        if let Ok(mut merged) = self.merged.lock() {
            merged.insert((project.to_path_buf(), branch.to_string()), pr.clone());
        }
    }

    pub(super) fn merge_noted_impl(&self, project: &Path, branch: &str) -> bool {
        self.merged
            .lock()
            .is_ok_and(|merged| merged.contains_key(&(project.to_path_buf(), branch.to_string())))
    }

    pub(super) fn delete_branch_on_merge_impl(&mut self, project: &Path) -> Option<bool> {
        let known = |cache: &std::collections::HashMap<PathBuf, bool>| cache.get(project).copied();
        if let Some(known) = self
            .delete_on_merge
            .lock()
            .ok()
            .and_then(|cache| known(&cache))
        {
            return Some(known);
        }
        let answer = pr::system_delete_branch_on_merge(&self.gh, project)?;
        if let Ok(mut cache) = self.delete_on_merge.lock() {
            cache.insert(project.to_path_buf(), answer);
        }
        Some(answer)
    }

    pub(super) fn merge_pull_request_impl(
        &mut self,
        project: &Path,
        branch: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), String> {
        pr::system_merge_pull_request(&self.gh, project, branch, method, head)
    }

    pub(super) fn remote_branch_exists_impl(
        &mut self,
        project: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<bool, String> {
        pr::system_remote_branch_exists(project, remote, branch)
    }

    pub(super) fn pause_impl(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    pub(super) fn platform_impl(&self) -> HostPlatform {
        HostPlatform::native()
    }

    pub(super) fn launcher_path_impl(&self, workspace_id: &str) -> Result<PathBuf, String> {
        self.launcher_file(workspace_id)
    }

    pub(super) fn batch_only_program_impl(
        &self,
        program: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        // Windows names variables without regard to case.
        let variable = |name: &str| {
            env.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| std::ffi::OsString::from(value))
                .or_else(|| std::env::var_os(name))
        };
        crate::agents::batch_only_program(
            program,
            variable("PATH").as_deref(),
            variable("PATHEXT").as_deref(),
        )
    }

    pub(super) fn powershell_path_impl(&self) -> Result<PathBuf, String> {
        #[cfg(windows)]
        return crate::net::windows_powershell_path();
        #[cfg(not(windows))]
        Err("Windows PowerShell exists only on Windows".into())
    }

    pub(super) fn write_launcher_impl(
        &mut self,
        workspace_id: &str,
        script: &str,
    ) -> Result<PathBuf, String> {
        let path = self.launcher_file(workspace_id)?;
        let directory = path.parent().expect("launcher has a directory");
        // A Unix launcher carries profile `env` values: owner-only, as config.toml should be.
        #[cfg(unix)]
        let written = crate::fsperm::ensure_private_dir(directory)
            .and_then(|()| match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            })
            .and_then(|()| crate::fsperm::create_private_file(&path))
            .and_then(|mut file| {
                let result = std::io::Write::write_all(&mut file, script.as_bytes());
                if result.is_err() {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                }
                result
            });
        #[cfg(not(unix))]
        let written = std::fs::create_dir_all(directory).and_then(|()| {
            let result = std::fs::write(&path, script);
            if result.is_err() {
                let _ = std::fs::remove_file(&path);
            }
            result
        });
        written.map_err(|error| format!("could not write {}: {error}", path.display()))?;
        Ok(path)
    }

    pub(super) fn launcher_pending_impl(&self, workspace_id: &str) -> bool {
        let Ok(path) = self.launcher_file(workspace_id) else {
            return false;
        };
        let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
            return false;
        };
        is_pending_mtime(
            modified,
            std::time::SystemTime::now(),
            super::super::review::LAUNCHER_PENDING_WINDOW,
        )
    }

    pub(super) fn remove_launcher_impl(&mut self, workspace_id: &str) {
        if let Ok(path) = self.launcher_file(workspace_id) {
            let directory = path.parent().map(Path::to_path_buf);
            let _ = std::fs::remove_file(&path);
            if !workspace_id.starts_with("review-") {
                if let Some(directory) = directory {
                    let prefix = format!(
                        "{}--",
                        super::super::launcher::launcher_stem(&format!("review-{workspace_id}"))
                    );
                    if let Ok(entries) = std::fs::read_dir(directory) {
                        for entry in entries.flatten() {
                            let name = entry.file_name();
                            let Some(name) = name.to_str() else {
                                continue;
                            };
                            if name.starts_with(&prefix)
                                && (name.ends_with(".sh") || name.ends_with(".ps1"))
                            {
                                let _ = std::fs::remove_file(entry.path());
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn wait_before_retry_impl(&mut self) {
        std::thread::sleep(REMOVAL_RETRY_DELAY);
    }

    pub(super) fn mark_removal_impl(&mut self, workspace_id: &str, started: bool) {
        let Ok(mark) = self.removal_mark(workspace_id) else {
            return;
        };
        if started {
            if let Some(directory) = mark.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            let _ = std::fs::write(&mark, REMOVAL_STARTED);
        } else {
            let _ = std::fs::remove_file(mark);
        }
    }

    pub(super) fn interrupted_removal_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<Option<RemovalState>, String> {
        let mark = self.removal_mark(workspace_id)?;
        match std::fs::read(&mark) {
            Ok(content) if content == REMOVAL_STARTED => {}
            // Only a mark git's start wrote is evidence; any other is stale.
            Ok(_) => {
                let _ = std::fs::remove_file(&mark);
                return Ok(None);
            }
            Err(_) => return Ok(None),
        }
        let state = leftover_state(project, worktree)?;
        let settled = match state {
            // Git removes no worktree with uncommitted work, and the mark must not vouch for it.
            RemovalState::Dirty => true,
            // Until its deadline a removal may be about to delete the first tracked file, so the
            // mark stays for the next look. The tsk that waits for the removal clears it itself.
            RemovalState::Intact => !std::fs::metadata(&mark)
                .and_then(|mark| mark.modified())
                .is_ok_and(|started| {
                    is_pending_mtime(started, std::time::SystemTime::now(), REMOVAL_TIMEOUT)
                }),
            RemovalState::Gone | RemovalState::Partial { .. } => false,
        };
        if settled {
            let _ = std::fs::remove_file(&mark);
        }
        Ok(Some(state))
    }

    pub(super) fn removal_state_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<RemovalState, String> {
        leftover_state(project, worktree)
    }

    pub(super) fn remove_marked_worktree_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        // The mark is written once git runs, so it proves a removal started, not just that
        // one was about to.
        let mut host = self.clone();
        let workspace_id = workspace_id.to_string();
        system_remove_git_worktree(
            project,
            worktree,
            Some(&mut move || host.mark_removal_impl(&workspace_id, true)),
        )
    }

    pub(super) fn removal_blocker_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String> {
        if !cfg!(windows) {
            return Ok(None);
        }
        if !self.long_paths_enabled_impl(project).unwrap_or(false) && has_long_path(worktree)? {
            return Ok(Some(RemovalBlock::PathTooLong));
        }
        worktree_in_use(worktree).map(|in_use| in_use.then_some(RemovalBlock::FilesInUse))
    }
}
