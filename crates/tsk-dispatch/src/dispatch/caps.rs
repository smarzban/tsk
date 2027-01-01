//! Narrow blanket capability views over [`DispatchHost`].
//!
//! Never glob-export this module at the `dispatch` root: callers reference views by module path
//! (`&mut impl caps::TerminalHost`) so same-named methods stay unambiguous beside `DispatchHost`.
//! Every forwarder is generated from its signature token by [`capability_view!`] so methods with
//! matching signatures (such as `delete_merged_branch` and `delete_branch_at_tip`) can never swap.

// Public dispatch functions keep `&mut impl DispatchHost` to avoid exposing private view traits;
// individual view forwarders remain available for internal helpers even when only called via `DispatchHost`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agents::{AgentPlacement, MergeMethod};
use crate::domain::Dispatch;

use super::{
    BranchDeletion, CleanupInspection, CreatedWorktree, DispatchHost, FoundAgent, HostKind,
    HostPlatform, MergeCheck, OpenSessionError, PaneAgent, PaneAnchor, PrLookup, PromptError,
    PullRequest, RemovalBlock, RemovalState, RenameError, Reuse, ReviewPane, RootPaneError,
    WorkspaceClosed,
};

macro_rules! capability_view_trait_items {
    () => {};
    (
        $(#[$attr:meta])*
        fn $name:ident(&self $(, $arg:ident : $ty:ty)* $(,)?) $(-> $ret:ty)?;
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        fn $name(&self $(, $arg: $ty)*) $(-> $ret)?;
        capability_view_trait_items!($($rest)*);
    };
    (
        $(#[$attr:meta])*
        fn $name:ident(&mut self $(, $arg:ident : $ty:ty)* $(,)?) $(-> $ret:ty)?;
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)?;
        capability_view_trait_items!($($rest)*);
    };
}

macro_rules! capability_view_impl_items {
    () => {};
    (
        $(#[$attr:meta])*
        fn $name:ident(&self $(, $arg:ident : $ty:ty)* $(,)?) $(-> $ret:ty)?;
        $($rest:tt)*
    ) => {
        fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
            DispatchHost::$name(self $(, $arg)*)
        }
        capability_view_impl_items!($($rest)*);
    };
    (
        $(#[$attr:meta])*
        fn $name:ident(&mut self $(, $arg:ident : $ty:ty)* $(,)?) $(-> $ret:ty)?;
        $($rest:tt)*
    ) => {
        fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
            DispatchHost::$name(self $(, $arg)*)
        }
        capability_view_impl_items!($($rest)*);
    };
}

macro_rules! capability_view {
    (
        $(#[$trait_attr:meta])*
        pub trait $trait_name:ident {
            $($items:tt)*
        }
    ) => {
        $(#[$trait_attr])*
        pub trait $trait_name {
            capability_view_trait_items!($($items)*);
        }

        impl<H: DispatchHost + ?Sized> $trait_name for H {
            capability_view_impl_items!($($items)*);
        }
    };
}

capability_view! {
    /// Git repository, branch, ref, and cleanup-inspection capability view over [`DispatchHost`].
    pub trait GitBackend {
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String>;
    fn has_remote(&mut self, _project: &Path) -> bool;
    fn resolve_base(&mut self, _project: &Path) -> Result<String, String>;
    fn resolve_base_choice(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String>;
    fn resolve_base_cached(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String>;
    fn branch_taken(&mut self, _project: &Path, _branch: &str) -> Result<bool, String>;
    fn remove_git_worktree(&mut self, _project: &Path, _worktree: &Path) -> Result<(), String>;
    fn delete_branch(&mut self, _project: &Path, _branch: &str) -> Result<(), String>;
    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        _base_ref: &str,
    ) -> Result<BranchDeletion, String>;
    fn branch_tip(&mut self, _project: &Path, _branch: &str) -> Result<Option<String>, String>;
    fn delete_branch_at_tip(
        &mut self,
        project: &Path,
        branch: &str,
        _tip: &str,
    ) -> Result<BranchDeletion, String>;
    fn remote_branch_exists(
        &mut self,
        _project: &Path,
        _remote: &str,
        _branch: &str,
    ) -> Result<bool, String>;
    fn worktree_dirty(&mut self, _worktree: &Path) -> Result<bool, String>;
    fn long_paths_enabled(&mut self, _project: &Path) -> Result<bool, String>;
    fn begin_merge_check(&mut self, _project: &Path, _dispatch: &Dispatch) -> Option<MergeCheck>;
    fn inspect_cleanup(
        &mut self,
        _project: &Path,
        _dispatch: &Dispatch,
        _host_kind: HostKind,
    ) -> Result<CleanupInspection, String>;
    fn inspect_cleanup_cached(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String>;
    }
}

capability_view! {
    /// Workspace, session, pane, and agent interaction capability view over [`DispatchHost`].
    pub trait TerminalHost {
    fn worktree_root(&self, _project: &Path) -> Result<Option<PathBuf>, String>;
    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String>;
    fn open_worktree(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _label: &str,
    ) -> Result<CreatedWorktree, String>;
    fn remove_host_worktree(&mut self, _workspace_id: &str) -> Result<(), String>;
    fn close_workspace(&mut self, _workspace_id: &str) -> Result<WorkspaceClosed, String>;
    fn shares_workspace(&mut self, _record: &Dispatch, _number: u64) -> Result<bool, String>;
    fn close_task_workspace(&mut self, record: &Dispatch, _number: u64) -> Result<WorkspaceClosed, String>;
    fn close_left_reviewers(&mut self, _record: &Dispatch, _number: u64) -> Result<Option<String>, String>;
    fn placement(&self, _wanted: AgentPlacement) -> AgentPlacement;
    fn create_checkout(
        &mut self,
        _project: &Path,
        _branch: &str,
        _base: Option<&str>,
    ) -> Result<CreatedWorktree, String>;
    fn open_agent_split(
        &mut self,
        _agent: &str,
        _worktree: &Path,
    ) -> Result<(String, String), String>;
    fn open_agent_session(
        &mut self,
        _placement: AgentPlacement,
        _near: Option<&str>,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, String, Option<String>), OpenSessionError>;
    fn launches_as_command(&self) -> bool;
    fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError>;
    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        _worktree: &Path,
    ) -> Result<Reuse, RootPaneError>;
    fn replace_agent_pane(
        &mut self,
        _pane_id: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, Option<String>), String>;
    fn add_agent_pane(
        &mut self,
        _anchor: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<String, String>;
    fn agent_pane(&mut self, workspace_id: &str, _agent: &str) -> Result<String, RootPaneError>;
    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError>;
    fn label_pane(&mut self, _pane_id: &str, _label: &str) -> Result<(), String>;
    fn labelled_review_pane(
        &mut self,
        _record: &Dispatch,
        _label: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError>;
    fn open_review_pane_beside(
        &mut self,
        _workspace_id: &str,
        _builder_agent: Option<&str>,
        _label: &str,
        _cwd: &Path,
        _command: Option<&[String]>,
    ) -> Result<String, RootPaneError>;
    fn close_review_pane(&mut self, _pane_id: &str) -> Result<(), String>;
    fn pane_anchor(&mut self, _pane_id: &str) -> Result<PaneAnchor, String>;
    fn rename_agent(&mut self, _pane_id: &str, _name: &str) -> Result<(), RenameError>;
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String>;
    fn pane_has_agent(&mut self, _pane_id: &str) -> Result<bool, String>;
    fn pane_agent(&mut self, pane_id: &str) -> Result<PaneAgent, String>;
    fn prompt_named(&mut self, pane_id: &str, _name: &str, text: &str) -> Result<(), PromptError>;
    fn prompt_agent(&mut self, _pane_id: &str, _text: &str) -> Result<(), PromptError>;
    fn prompt_if_named(
        &mut self,
        _pane: &str,
        _name: &str,
        _text: &str,
    ) -> Option<Result<(), PromptError>>;
    }
}

capability_view! {
    /// Pull request lookup, merge, and merge-tracking capability view over [`DispatchHost`].
    pub trait PrBackend {
    fn pull_request(&mut self, _project: &Path, _branch: &str) -> PrLookup;
    fn merge_pull_request(
        &mut self,
        _project: &Path,
        _branch: &str,
        _method: MergeMethod,
        _head: &str,
    ) -> Result<(), String>;
    fn delete_branch_on_merge(&mut self, _project: &Path) -> Option<bool>;
    fn note_merged(&mut self, _project: &Path, _branch: &str, _pr: &PullRequest);
    fn merge_noted(&self, _project: &Path, _branch: &str) -> bool;
    }
}

capability_view! {
    /// Platform shell, launcher file, retry pacing, and Windows removal capability view over [`DispatchHost`].
    pub trait PlatformRuntime {
    fn platform(&self) -> HostPlatform;
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String>;
    fn batch_only_program(
        &self,
        _program: &str,
        _env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf>;
    fn powershell_path(&self) -> Result<PathBuf, String>;
    fn write_launcher(&mut self, workspace_id: &str, _script: &str) -> Result<PathBuf, String>;
    fn launcher_pending(&self, _workspace_id: &str) -> bool;
    fn remove_launcher(&mut self, _workspace_id: &str);
    fn pause(&mut self, _duration: Duration);
    fn wait_before_retry(&mut self);
    fn mark_removal(&mut self, _workspace_id: &str, _started: bool);
    fn interrupted_removal(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _workspace_id: &str,
    ) -> Result<Option<RemovalState>, String>;
    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String>;
    fn removal_state(&mut self, _project: &Path, _worktree: &Path) -> Result<RemovalState, String>;
    fn removal_blocker(
        &mut self,
        _project: &Path,
        _worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String>;
    }
}
