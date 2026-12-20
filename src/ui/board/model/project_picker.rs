//! Board model submodule: `project_picker`.

use std::path::{Path, PathBuf};

use crate::domain::TaskScope;
use crate::scope::PathIdentityCache;
use crate::ui::queue::{self, ProjectSort};
use crate::ui::terminal_text;

use super::*;

/// Open session project selector. Options are derived from the snapshot at open time.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ProjectPickerState {
    pub(in crate::ui::board) options: Vec<ProjectScopeOption>,
    pub(in crate::ui::board) selected: usize,
    /// Which tab the picker shows. Session-only.
    pub(in crate::ui::board) tab: PickerTab,
    /// Archived tab entries (sorted scope paths), rebuilt from domain state.
    pub(in crate::ui::board) archived: Vec<PathBuf>,
    pub(in crate::ui::board) archived_selected: usize,
}

/// Which list the session project selector shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTab {
    Main,
    Archived,
}

/// One session-only destination offered by the project selector (`P`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectScopeOption {
    /// Home board on the Desk tab.
    Home,
    Project(PathBuf),
}

impl BoardModel {
    /// Options the session project selector offers, in presentation order.
    ///
    /// Home and desk are always available. Project entries are paths that really
    /// carry a non-soft-deleted project-scoped task in the current snapshot, plus the
    /// resolved invocation repository and current selection: no path is ever invented.
    pub fn project_options(&self) -> Vec<ProjectScopeOption> {
        let mut paths: Vec<PathBuf> = Vec::new();
        // Aliases of one directory (`/tmp/x` and `/private/tmp/x`) are one option. The
        // spelling the board is on wins, so the selector can highlight it; otherwise the
        // first spelling pushed wins.
        let identities = PathIdentityCache::default();
        let current = match &self.board_location {
            BoardLocation::Project(path) | BoardLocation::ArchivedProject(path) => {
                Some(path.as_path())
            }
            BoardLocation::Desk | BoardLocation::Projects => None,
        };
        let push = |path: PathBuf, paths: &mut Vec<PathBuf>| {
            let spelling = path.to_string_lossy();
            match paths
                .iter()
                .position(|known| identities.equivalent(&known.to_string_lossy(), &spelling))
            {
                Some(index) if current == Some(path.as_path()) => paths[index] = path,
                Some(_) => {}
                None => paths.push(path),
            }
        };
        if let Some(repo) = self.this_repo.clone() {
            if !self.is_archived_project_path(&repo) {
                push(repo, &mut paths);
            }
        }
        let mut from_tasks: Vec<PathBuf> = Vec::new();
        for task in self.snapshot.tasks() {
            if task.soft_deleted {
                continue;
            }
            if let TaskScope::Project { path } = &task.scope {
                if self.is_archived_project_path(Path::new(path)) {
                    continue;
                }
                push(PathBuf::from(path), &mut from_tasks);
            }
        }
        queue::sort_projects(
            &mut from_tasks,
            |path| path.to_string_lossy().into_owned(),
            self.snapshot.tasks(),
            self.project_sort,
            &self.project_names(),
        );
        for path in from_tasks {
            push(path, &mut paths);
        }

        let mut options = Vec::with_capacity(paths.len() + 1);
        options.push(ProjectScopeOption::Home);
        options.extend(paths.into_iter().map(ProjectScopeOption::Project));
        options
    }

    /// Index into [`Self::project_options`] the open selector highlights.
    pub fn project_picker_index(&self) -> Option<usize> {
        let picker = self.ui.project_picker()?;
        Some(match picker.tab {
            PickerTab::Main => picker.selected,
            PickerTab::Archived => picker.archived_selected,
        })
    }

    /// Which tab the open selector shows.
    pub fn picker_tab(&self) -> Option<PickerTab> {
        self.ui.project_picker().map(|picker| picker.tab)
    }

    /// Archived tab entries: the archived projects' scope paths in the project sort.
    pub fn archived_project_options(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .snapshot
            .archived_projects()
            .iter()
            .map(PathBuf::from)
            .collect();
        queue::sort_projects(
            &mut paths,
            |path| path.to_string_lossy().into_owned(),
            self.snapshot.tasks(),
            self.project_sort,
            &self.project_names(),
        );
        paths
    }

    /// The order of the project picker and the Projects view.
    pub fn project_sort(&self) -> ProjectSort {
        self.project_sort
    }

    /// Put both project lists in `sort` order, keeping the picker's highlight and the
    /// Projects view's cursor on the project they were on.
    pub(in crate::ui::board) fn set_project_sort(&mut self, sort: ProjectSort) {
        let row = self.selected_project_row().map(|row| row.path);
        let picked = self.ui.project_picker().map(|picker| {
            (
                picker.options.get(picker.selected).cloned(),
                picker.archived.get(picker.archived_selected).cloned(),
            )
        });
        self.project_sort = sort;
        if let Some(path) = row {
            if let Some(index) = self.project_rows().iter().position(|row| row.path == path) {
                self.projects_selected = index;
            }
        }
        if let Some((option, archived)) = picked {
            self.refresh_project_picker();
            if let Some(picker) = self.ui.project_picker_mut() {
                if let Some(index) = option
                    .and_then(|option| picker.options.iter().position(|known| *known == option))
                {
                    picker.selected = index;
                }
                if let Some(index) = archived
                    .and_then(|path| picker.archived.iter().position(|known| *known == path))
                {
                    picker.archived_selected = index;
                }
            }
        }
    }

    /// Rebuild the open selector's lists from the current snapshot and clamp both
    /// selections. No-op when the picker is closed.
    pub(in crate::ui::board) fn refresh_project_picker(&mut self) {
        let Some(mut picker) = self.ui.take_project_picker() else {
            return;
        };
        picker.options = self.project_options();
        picker.selected = picker.selected.min(picker.options.len().saturating_sub(1));
        picker.archived = self.archived_project_options();
        picker.archived_selected = picker
            .archived_selected
            .min(picker.archived.len().saturating_sub(1));
        self.ui.modal = Some(ActiveModal::ProjectPicker {
            state: picker,
            title_edit: None,
        });
    }

    pub(in crate::ui::board) fn move_project_picker(&mut self, forward: bool) {
        let Some(picker) = self.ui.project_picker_mut() else {
            return;
        };
        // Movement stays within the active tab.
        let (selected, len) = match picker.tab {
            PickerTab::Main => (&mut picker.selected, picker.options.len()),
            PickerTab::Archived => (&mut picker.archived_selected, picker.archived.len()),
        };
        if len == 0 {
            return;
        }
        *selected = if forward {
            (*selected + 1) % len
        } else {
            selected.checked_sub(1).unwrap_or(len - 1)
        };
    }
}
pub fn project_option_label(path: &Path, names: &crate::scope::ProjectNames<'_>) -> String {
    let lossy = path.to_string_lossy();
    if let Some(title) = names.title(&lossy) {
        return terminal_text(title);
    }
    terminal_text(
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&lossy),
    )
}

pub(in crate::ui::board) fn project_scope_option_label(
    option: &ProjectScopeOption,
    names: &crate::scope::ProjectNames<'_>,
) -> String {
    match option {
        ProjectScopeOption::Home => "desk".to_string(),
        ProjectScopeOption::Project(path) => project_option_label(path.as_path(), names),
    }
}
