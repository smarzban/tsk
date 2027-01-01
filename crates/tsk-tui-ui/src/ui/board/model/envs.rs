//! Board model submodule: `envs`. How the machines that joined the board are doing, and what
//! its surfaces say about them.

use uuid::Uuid;

use crate::domain::{EnvId, Present, TargetEnv, Task, TaskScope};
use crate::ui::envs::EnvPaint;
use crate::ui::queue::EnvFilter;

use super::*;

/// How the footer's field begins, which is how the painter finds it.
pub(crate) const RUNS_ON: &str = "runs on ";

/// The machine chosen for a launch that asked, which the app goes on with once it is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchAnswer {
    pub id: Uuid,
    /// The launch is a relaunch.
    pub again: bool,
    pub env: EnvId,
}

fn env_option(label: String, env: Option<EnvId>) -> ListPickerOption {
    ListPickerOption {
        label,
        count: None,
        value: ListPickerValue::Env(env),
    }
}

impl BoardModel {
    /// Say whether the owner opened this board. An agent may too, and gives no approval on it.
    pub fn opened_by_the_owner(&mut self, is_owner: bool) {
        self.of_the_owner = is_owner;
    }

    pub fn is_the_owners(&self) -> bool {
        self.of_the_owner
    }

    /// What this board says about machines right now.
    pub(in crate::ui::board) fn env_paint(&self) -> EnvPaint<'_> {
        let mut paint = EnvPaint {
            placement: Some(self.snapshot.placement()),
            links: self.env_links.now(),
            picked: None,
        };
        paint.picked = self.picked_project(&paint);
        paint
    }

    /// Where the project under the project picker's cursor is, and the longest such text of the
    /// tab. The rows themselves carry names only.
    fn picked_project(&self, paint: &EnvPaint<'_>) -> Option<(String, String)> {
        let picker = self.ui.project_picker().filter(|_| paint.any())?;
        let (paths, selected): (Vec<Option<&PathBuf>>, usize) = match picker.tab {
            PickerTab::Main => (
                picker
                    .options
                    .iter()
                    .map(|option| match option {
                        ProjectScopeOption::Home => None,
                        ProjectScopeOption::Project(path) => Some(path),
                    })
                    .collect(),
                picker.selected,
            ),
            PickerTab::Archived => (
                picker.archived.iter().map(Some).collect(),
                picker.archived_selected,
            ),
        };
        let text = |path: &PathBuf| paint.project_path(&path.to_string_lossy());
        let longest = paths
            .iter()
            .flatten()
            .map(|path| text(path))
            .max_by_key(|text| crate::ui::display_width(text))?;
        Some((text((*paths.get(selected)?)?), longest))
    }

    /// The machine this board is looked at for.
    pub fn viewed(&self) -> &EnvFilter {
        &self.viewed
    }

    /// Look at the board for `machine`, on every surface. No task is changed by it.
    pub(super) fn view_machine(&mut self, machine: EnvFilter) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.viewed = machine.clone();
        }
        self.viewed = machine;
    }

    /// What people call the machine this board is looked at for, unless that is all of them.
    pub(in crate::ui::board) fn viewed_label(&self) -> Option<String> {
        match &self.viewed {
            EnvFilter::All => None,
            EnvFilter::Local => Some(self.env_links.now().own().to_string()),
            EnvFilter::Env(env) => Some(self.snapshot.placement().name(env).to_string()),
        }
    }

    /// The project board's filter, for its chip and the idle status row.
    pub(in crate::ui::board) fn board_filter_label(&self) -> String {
        self.filter.label_on(self.viewed_label())
    }

    /// This board is the one of the machine that people call `name`, shown on another.
    pub fn set_home(&mut self, name: &str) {
        self.env_links.set_home(name);
    }

    /// The machines that are connected to the board's own; `None` while nobody can say.
    pub fn set_present(&mut self, present: Option<Present>) {
        if self.env_links.set_present(present) {
            self.request_repaint();
        }
    }

    /// Something was asked of `env`, which `reached` it or not. The board's own machine is never
    /// away.
    pub fn note_env(&mut self, env: Option<&EnvId>, reached: bool) {
        if env.is_some_and(|env| self.env_links.reached(env, reached)) {
            self.request_repaint();
        }
    }

    /// Whether `env` is known to be out of reach.
    pub fn env_offline(&self, env: &EnvId) -> bool {
        self.env_links.now().offline(env)
    }

    /// What the page's footer says about where its task runs: `runs on vps`, and `(default)` when
    /// the project says so and not the task. `None` where that is no question.
    pub(in crate::ui::board) fn env_field(
        &self,
        form: &BoardForm,
        task: Option<&Task>,
    ) -> Option<String> {
        if task.is_some_and(Task::is_notice) || (form.is_task() && task.is_none()) {
            return None;
        }
        let paint = self.env_paint();
        let run = task.and_then(|task| task.dispatch.as_ref());
        let run = run.filter(|run| !run.cleaned);
        let own = match (run, task) {
            (Some(run), _) => run.env.as_ref(),
            (None, Some(task)) => task.env.as_ref(),
            (None, None) => form.env.as_ref(),
        };
        let placement = self.snapshot.placement();
        if own.is_none() && placement.linked().is_empty() {
            return None;
        }
        let target = match run {
            Some(run) => run.env.clone().into(),
            None => placement.target(&form.scope, own),
        };
        let inherited = own.is_none() && matches!(target, TargetEnv::Remote(_));
        let default = if inherited { " (default)" } else { "" };
        let approved = task.and_then(|task| placement.launch_approved(task.id));
        let approved = match approved {
            Some(true) => " · approved",
            Some(false) => " · needs approval",
            None => "",
        };
        Some(format!(
            "{RUNS_ON}{}{default}{approved}",
            paint.target(&target)
        ))
    }

    /// Whether the open page's footer has that field, for `Tab` to stop at.
    pub(in crate::ui::board) fn env_field_shown(&self) -> bool {
        self.form.as_ref().is_some_and(|form| {
            let task = form.task_id().and_then(|id| self.snapshot.task(id));
            self.env_field(form, task).is_some()
        })
    }

    /// What `add to app · vps` names beside the project: the machine a new task in `scope` runs
    /// on, unless that is the board's own.
    pub(in crate::ui::board) fn env_hint(
        &self,
        scope: &TaskScope,
        env: Option<&EnvId>,
    ) -> Option<String> {
        let target = self.snapshot.placement().target(scope, env);
        (target != TargetEnv::Local).then(|| self.env_paint().target(&target))
    }

    /// The machine a card's launch is for. `None` where a launch can only be for this one.
    pub(in crate::ui::board) fn card_env(&self, target: &TargetEnv) -> Option<String> {
        let linked = !self.snapshot.placement().linked().is_empty();
        (linked || *target != TargetEnv::Local).then(|| self.env_paint().target(target))
    }

    /// Whether there is a machine to choose for a task: one joined the board, or a target
    /// is still sent to one.
    pub(in crate::ui::board) fn env_choice(&self, ids: &[Uuid]) -> bool {
        let sent = |id: &Uuid| {
            let task = self.snapshot.task(*id);
            task.is_some_and(|task| task.env.is_some())
        };
        !self.snapshot.placement().linked().is_empty() || ids.iter().any(sent)
    }

    /// Open the environment picker: what clears the choice first, then every joined machine.
    /// `current` is under the cursor.
    pub(in crate::ui::board) fn open_env_picker(
        &mut self,
        target: EnvPickerTarget,
        current: Option<&EnvId>,
        default: Option<&TargetEnv>,
    ) {
        let paint = self.env_paint();
        let default = match default {
            Some(target) => format!("default ({})", paint.target(target)),
            // The tasks do not share one.
            None => "default".to_string(),
        };
        let mut options = vec![env_option(default, None)];
        for env in self.snapshot.placement().linked() {
            options.push(env_option(paint.label(env), Some(env.clone())));
        }
        let selected = options
            .iter()
            .position(|option| option.value == ListPickerValue::Env(current.cloned()))
            .unwrap_or(0);
        self.show_env_picker(target, options, selected);
    }

    /// Ask which of `on` a launch of `id` is for. Only what joined the board is a choice;
    /// `false` when that is none of them.
    pub fn ask_where_to_launch(&mut self, id: Uuid, again: bool, on: &[EnvId]) -> bool {
        let paint = self.env_paint();
        let linked = self.snapshot.placement().linked().into_iter();
        let options: Vec<_> = linked
            .filter(|env| on.contains(env))
            .map(|env| env_option(paint.label(env), Some(env.clone())))
            .collect();
        if options.is_empty() {
            return false;
        }
        self.show_env_picker(EnvPickerTarget::Launch { id, again }, options, 0);
        true
    }

    /// The answer the last intent gave a launch that asked for its machine.
    pub fn take_launch_answer(&mut self) -> Option<LaunchAnswer> {
        self.launch_answer.take()
    }

    fn show_env_picker(
        &mut self,
        target: EnvPickerTarget,
        options: Vec<ListPickerOption>,
        selected: usize,
    ) {
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::Env,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: Some(target),
                checkout_target: None,
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
    }

    /// The machines a filter offers beside the board's own: those that joined it, and any
    /// other a task is still on. None on a board without links.
    pub(super) fn filter_envs(&self) -> Vec<&EnvId> {
        let placement = self.snapshot.placement();
        if placement.linked().is_empty() {
            Vec::new()
        } else {
            placement.envs()
        }
    }

    /// A view of a machine that is gone from the board would show no project, and the tab to
    /// leave it by is gone with the last one.
    pub(super) fn drop_stale_view(&mut self) {
        let known = self.filter_envs();
        let stale = match &self.viewed {
            EnvFilter::All => false,
            EnvFilter::Local => known.is_empty(),
            EnvFilter::Env(env) => !known.contains(&env),
        };
        if stale {
            self.view_machine(EnvFilter::All);
        }
    }
}
