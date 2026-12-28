//! Board model submodule: `branch_cache`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::dispatch::exec::BaseAt;
use crate::dispatch::EligibleDispatch;
use crate::scope::{is_local_project_path, projects_elsewhere};
use crate::worker_hub::{WorkerEvent, WorkerWaker};

use super::*;

/// Shared, session-local remote-default cache. Metadata refreshes off the render
/// thread, after a dispatch changes origin/HEAD or a short TTL catches external changes.
#[derive(Debug, Clone, Default)]
pub(super) struct DefaultBranchCache {
    pub(super) entries: Arc<Mutex<BTreeMap<PathBuf, CachedDefaultBranch>>>,
    /// Set by a lookup thread when it publishes a name: the painted label may have changed,
    /// so the board repaints once even when the lookup lands while it is idle.
    landed: Arc<AtomicBool>,
    /// Wakes the board's loop when a lookup lands.
    pub(super) waker: WorkerWaker,
}

#[derive(Debug, Clone)]
pub(super) struct CachedDefaultBranch {
    name: Option<String>,
    checked_at: Instant,
    loading: bool,
    pub(super) request: Uuid,
}

impl DefaultBranchCache {
    /// Whether a lookup is still running: its answer changes the painted footer when it lands.
    pub(super) fn loading(&self) -> bool {
        self.entries
            .try_lock()
            .map_or(true, |cache| cache.values().any(|entry| entry.loading))
    }

    /// Whether a lookup published a name since the last call, clearing the flag.
    pub(super) fn take_landed(&self) -> bool {
        self.landed.swap(false, AtomicOrdering::AcqRel)
    }

    pub(super) fn invalidate(&self, project: &Path) {
        if let Ok(mut cache) = self.entries.try_lock() {
            cache.remove(project);
        }
    }

    pub(super) fn get_or_request(&self, project: &Path) -> String {
        const TTL: Duration = Duration::from_secs(2);
        let path = project.to_path_buf();
        let mut request = None;
        let cached = self.entries.try_lock().ok().and_then(|mut cache| {
            let entry = cache.entry(path.clone()).or_insert_with(|| {
                let id = Uuid::new_v4();
                request = Some(id);
                CachedDefaultBranch {
                    name: None,
                    checked_at: Instant::now(),
                    loading: true,
                    request: id,
                }
            });
            if !entry.loading && entry.checked_at.elapsed() >= TTL {
                let id = Uuid::new_v4();
                entry.request = id;
                entry.loading = true;
                request = Some(id);
            }
            entry.name.clone()
        });
        if let Some(request) = request {
            let shared = Arc::clone(&self.entries);
            let landed = Arc::clone(&self.landed);
            let waker = self.waker.clone();
            std::thread::spawn(move || {
                let name = crate::git_base::default_branch_name(&path)
                    .unwrap_or_else(|| "default".to_string());
                if let Ok(mut cache) = shared.lock() {
                    if let Some(entry) = cache
                        .get_mut(&path)
                        .filter(|entry| entry.request == request)
                    {
                        entry.name = Some(name);
                        entry.checked_at = Instant::now();
                        entry.loading = false;
                        landed.store(true, AtomicOrdering::Release);
                    }
                }
                waker.wake(WorkerEvent::BranchLookup);
            });
        }
        cached.unwrap_or_else(|| "default".to_string())
    }
}

/// The repository a base is picked from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::ui::board) enum Repository {
    /// On this machine's disk.
    Here(PathBuf),
    /// On a joined machine, which lists its branches.
    There(BaseAt),
}

impl Repository {
    /// The one a task in `scope`, sent to `env` itself, runs in.
    pub(in crate::ui::board) fn of(
        domain: &DomainState,
        scope: &TaskScope,
        env: Option<&crate::domain::EnvId>,
    ) -> Result<Self, String> {
        if let Some(at) = BaseAt::of(domain, scope, env)? {
            return Ok(Self::There(at));
        }
        let here = crate::git_base::repository_here(domain, scope)?;
        Ok(Self::Here(here.to_path_buf()))
    }
}

/// The base picker's disabled row while its background fetch runs.
pub const REFRESHING_BRANCHES: &str = "refreshing…";

/// Workers publish here, only the event-loop poll updates the active picker.
#[derive(Debug)]
pub(super) struct BasePickerWorker {
    pub(super) job: Uuid,
    pub(super) request: Uuid,
}

#[derive(Debug)]
pub(super) struct BasePickerResult {
    pub(super) request: Uuid,
    pub(super) project: Repository,
    pub(super) branches: Result<(Vec<String>, Option<String>), String>,
    pub(super) default: String,
}

impl BoardModel {
    /// Cached remote-default label for the task footer. Cache misses schedule metadata lookup and
    /// return `default` for this frame.
    ///
    /// `project` is a path or any other project key. One without a checkout on this machine has
    /// none here to look up, and a board shown on another machine than its own has no project here
    /// at all.
    pub fn default_branch_name(&self, project: &Path) -> String {
        if projects_elsewhere() {
            return "default".to_string();
        }
        let key = project.to_str().filter(|key| !is_local_project_path(key));
        let Some(key) = key else {
            return self.default_branches.get_or_request(project);
        };
        let places = self.snapshot.placement().places(key);
        places
            .and_then(|places| places.local.as_deref())
            .map_or_else(
                || "default".to_string(),
                |here| self.default_branches.get_or_request(Path::new(here)),
            )
    }

    /// The default branch a launch takes its base from, on the machine it runs on.
    pub fn default_branch_of(&self, launch: &EligibleDispatch) -> String {
        let project = launch.project();
        let Some(env) = launch.env() else {
            return self.default_branch_name(project);
        };
        let at = BaseAt {
            env: env.clone(),
            project: project.to_path_buf(),
        };
        self.linked_branches
            .known(&at)
            .and_then(|branches| branches.default)
            .unwrap_or_else(|| "default".to_string())
    }

    /// Whether a base picker's branch lookup is still running, cancelled or not. Public only
    /// so tests can wait for its Git child before removing the repository (Windows refuses to
    /// delete a process's working directory).
    #[doc(hidden)]
    pub fn base_picker_lookup_running(&self) -> bool {
        self.base_picker_workers
            .lock()
            .is_ok_and(|workers| !workers.is_empty())
    }

    /// Apply completed branch lookup on the event loop, including idle redraw ticks.
    /// Cancelled and superseded generations cannot overwrite a newly opened picker.
    pub fn poll_base_picker_results(&mut self) -> bool {
        let changed = self.poll_base_picker_results_inner();
        if changed {
            self.request_repaint();
        }
        changed
    }

    fn poll_base_picker_results_inner(&mut self) -> bool {
        let results = match self.base_picker_results.try_lock() {
            Ok(mut mailbox) => std::mem::take(&mut *mailbox),
            Err(_) => return false,
        };
        let mut changed = false;
        for result in results {
            let Some(target) = self
                .ui
                .picker_state()
                .and_then(|picker| picker.base_target.as_ref())
                .filter(|target| {
                    target.request == result.request && target.project == result.project
                })
            else {
                continue;
            };
            let preferred = if target.selection_pending {
                Some(ListPickerValue::Base(target.current.clone()))
            } else {
                self.selected_list_picker_option()
                    .map(|(_, option)| option.value)
            };
            let picker = self.ui.picker_state_mut().expect("active base picker");
            picker.options = vec![Self::default_base_option(result.default)];
            match result.branches {
                Ok((branches, warning)) => {
                    picker
                        .options
                        .extend(branches.into_iter().map(|branch| ListPickerOption {
                            label: branch.clone(),
                            count: None,
                            value: ListPickerValue::Base(Some(branch)),
                        }));
                    if let Some(warning) = warning {
                        picker.options.push(ListPickerOption {
                            label: warning,
                            count: None,
                            value: ListPickerValue::Unavailable,
                        });
                    }
                }
                Err(message) => picker.options.push(ListPickerOption {
                    label: message,
                    count: None,
                    value: ListPickerValue::Unavailable,
                }),
            }
            picker
                .base_target
                .as_mut()
                .expect("base target")
                .selection_pending = false;
            let visible = self.visible_list_picker_options();
            let selected = visible
                .iter()
                .position(|(_, option)| Some(&option.value) == preferred.as_ref())
                .or_else(|| {
                    visible
                        .iter()
                        .position(|(_, option)| option.value != ListPickerValue::Unavailable)
                })
                .unwrap_or(0);
            self.ui.picker_state_mut().expect("active picker").selected = selected;
            changed = true;
        }
        changed
    }

    /// Take the repaint request of this board and its project preview, clearing both.
    /// Whether a default-branch lookup is still running, for tests.
    #[doc(hidden)]
    pub fn default_branch_lookup_running(&self) -> bool {
        self.default_branches.loading()
    }
}
