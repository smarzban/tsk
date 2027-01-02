//! Names for the quick-add line: the list that opens while a title token (`!p`, `!t`, `!a`,
//! `!b`, `!c`, `!w`, `!e`, or a lone `!`) is typed.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

use uuid::Uuid;

use crate::capture::QuickAddTokens;
use crate::domain::{CheckoutMode, DomainState, EnvId, HumanStatus, TaskScope};
use crate::ui::edit::EditBuffer;
use crate::ui::{display_width, terminal_text};

use super::task_pickers::can_be_waited_for;
use super::*;

/// What a title token names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::ui::board) enum NameKind {
    Project,
    Thread,
    Assignee,
    Environment,
    Base,
    Checkout,
    After,
}

/// The tokens of the line in the order a lone `!` lists them: what each names and what it sets.
const TOKENS: [(Option<NameKind>, &str, &str); 8] = [
    (Some(NameKind::Project), "!p", "project"),
    (Some(NameKind::Thread), "!t", "thread"),
    (Some(NameKind::Assignee), "!a", "assignee"),
    (Some(NameKind::Base), "!b", "base branch"),
    (Some(NameKind::Checkout), "!c", "worktree or branch"),
    (Some(NameKind::After), "!w", "runs after a task"),
    (Some(NameKind::Environment), "!e", "machine"),
    // A day is typed, so it has no list.
    (None, "!d", "due day, 2026-11-30"),
];

impl NameKind {
    fn of_token(word: &str) -> Option<Self> {
        TOKENS.iter().find(|(_, token, _)| *token == word)?.0
    }
}

/// Stable identity for rows whose inserted `word` can change across `sync_from_domain`
/// (a pending `L-…` task receiving its `T` number, or a unique machine name switching to its ID
/// when a second machine joins with the same display name).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SuggestionKey {
    Task(Uuid),
    Env(EnvId),
}

/// One row of the list.
#[derive(Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The one word that goes into the line.
    word: String,
    /// Another word that means the same: a titled project's folder, a task's bare number,
    /// or an environment's id.
    also: Option<String>,
    /// Stable identity so sync preserves selection even when `word` changes.
    key: Option<SuggestionKey>,
    pub label: String,
    /// Dim text beside the label.
    pub detail: String,
    /// All that is searched, in lower case.
    lower: Vec<String>,
    /// The cells that the label and the detail take, two between them.
    pub width: usize,
}

impl Suggestion {
    fn new(word: impl Into<String>, label: impl Into<String>, detail: impl Into<String>) -> Self {
        let (word, label, detail) = (word.into(), label.into(), detail.into());
        let label = terminal_text(&label);
        let detail = terminal_text(&detail);
        let gap = if detail.is_empty() { 0 } else { 2 };
        Self {
            lower: vec![word.to_lowercase(), label.to_lowercase()],
            width: display_width(&label) + gap + display_width(&detail),
            also: None,
            key: None,
            word,
            label,
            detail,
        }
    }

    fn named(word: &str) -> Self {
        Self::new(word, word, "")
    }

    fn also(mut self, word: Option<String>) -> Self {
        self.lower.extend(word.as_deref().map(str::to_lowercase));
        self.also = word;
        self
    }

    fn for_task(mut self, id: Uuid) -> Self {
        self.key = Some(SuggestionKey::Task(id));
        self
    }

    fn for_env(mut self, id: EnvId) -> Self {
        self.key = Some(SuggestionKey::Env(id));
        self
    }

    fn is(&self, name: &str) -> bool {
        let words = [Some(&self.word), self.also.as_ref()];
        let mut words = words.into_iter().flatten();
        words.any(|word| word.eq_ignore_ascii_case(name))
    }

    /// `0` is the query, `1` starts with it, `2` holds it.
    fn rank(&self, query: &str) -> Option<u8> {
        if self.is(query) {
            Some(0)
        } else if self.lower.iter().any(|text| text.starts_with(query)) {
            Some(1)
        } else {
            self.lower
                .iter()
                .any(|text| text.contains(query))
                .then_some(2)
        }
    }
}

type Suggestions = Rc<Vec<Rc<Suggestion>>>;

/// The open list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Where the word under the cursor starts, in characters.
    start: usize,
    /// Whether picking a row inserts board-supplied text (as opposed to static `!` token
    /// keywords). Used to ensure board data never survives Home revocation on `Not saved`.
    from_board: bool,
    pub rows: Vec<Rc<Suggestion>>,
    pub selected: usize,
    /// Vertical line scroll inside a selected suggestion taller than the popup's available rows.
    pub line_offset: Cell<usize>,
    /// Largest valid `line_offset` recorded by the last paint (`0` when the selected row fits).
    pub max_line_offset: Cell<usize>,
}

/// Where a base branch is looked up.
type Place = (TaskScope, Option<EnvId>);

/// Cached local-branch lookup outcome for one `Place`.
#[derive(Debug, Clone)]
pub(super) enum BranchCache {
    Loaded(Suggestions),
    /// A failed lookup is remembered while staying on the same `!b` token so typing more letters
    /// never stalls on repeated Git calls, and cleared when leaving/reopening `!b` or syncing.
    Failed,
}

/// Where `Esc` dismissed the list, so it stays closed until the word is erased or left.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClosedAt {
    start: usize,
    before: Option<String>,
    was_non_empty: bool,
}

/// What the line remembers about its completion list while it is open.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct NameState {
    pub(in crate::ui::board) open: Option<Completion>,
    closed: Option<ClosedAt>,
    /// Start offset of the active `!b` argument, used to reset `BranchCache::Failed` on reopen.
    base_token_start: Option<usize>,
    /// Names are read once until the board or active scope changes; local branches once per place.
    pub(super) known: RefCell<BTreeMap<NameKind, Suggestions>>,
    pub(super) branches: RefCell<Vec<(Place, BranchCache)>>,
}

/// Where an agent can work, with what each means.
fn checkout_rows() -> Vec<Suggestion> {
    let what = |mode| match mode {
        CheckoutMode::Worktree => "of its own",
        CheckoutMode::Branch => "in the project folder",
    };
    let rows = CheckoutMode::ALL.into_iter();
    rows.map(|mode| Suggestion::new(mode.name(), mode.name(), what(mode)))
        .collect()
}

/// The word that ends at the cursor: where it starts, itself, and the word before it.
fn word_at_cursor(draft: &EditBuffer) -> Option<(usize, String, Option<String>)> {
    let chars: Vec<char> = draft.value().chars().collect();
    let cursor = draft.cursor();
    if chars.get(cursor).is_some_and(|next| !next.is_whitespace()) {
        return None;
    }
    let start = chars[..cursor]
        .iter()
        .rposition(|character| character.is_whitespace())
        .map_or(0, |space| space + 1);
    let before: String = chars[..start].iter().collect();
    let before = before.split_whitespace().next_back().map(str::to_string);
    Some((start, chars[start..cursor].iter().collect(), before))
}

impl BoardModel {
    /// The list that is open over the quick-add line.
    pub fn quick_add_completion(&self) -> Option<&Completion> {
        self.quick_add.as_ref()?.names.open.as_ref()
    }

    /// Lift and validate the quick-add line's `!` tokens at save or expansion time.
    pub(in crate::ui::board) fn lift_quick_add(
        &self,
        domain: &DomainState,
    ) -> Result<QuickAddTokens, String> {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return Err("no draft is open".into());
        };
        crate::capture::lift_quick_add_tokens(
            quick_add.title.value(),
            domain,
            quick_add.snapshot.as_ref().as_ref(),
            &quick_add.default,
            &self.agent_names,
            &self.linked_branches,
        )
    }

    /// Follow a change of the line, or only of its cursor: where its task goes and the list.
    ///
    /// Destination (`!p`) and machine (`!e`) update live without calling `LinkedBranches::check`
    /// or spawning Git branch validation while typing. An incomplete or invalid `!p`/`!e` leaves
    /// the last good destination until save refuses or the user finishes typing.
    pub(in crate::ui::board) fn refresh_quick_add(&mut self, domain: &DomainState, edited: bool) {
        self.refresh_quick_add_inner(domain, edited, false);
    }

    /// Refresh open quick-add destination and completion after a background `sync_from_domain`,
    /// preserving the highlighted item when the user's cursor is still on the same list.
    pub(in crate::ui::board) fn refresh_quick_add_on_sync(&mut self, domain: &DomainState) {
        if self.quick_add.is_none() {
            return;
        }
        self.refresh_quick_add_inner(domain, true, true);
    }

    fn refresh_quick_add_inner(
        &mut self,
        domain: &DomainState,
        edited: bool,
        preserve_selection: bool,
    ) {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return;
        };
        let previous_open = preserve_selection
            .then(|| {
                let open = quick_add.names.open.as_ref()?;
                let row = open.rows.get(open.selected)?;
                Some((
                    open.start,
                    open.from_board,
                    row.key.clone(),
                    row.word.clone(),
                    open.selected,
                    open.line_offset.get(),
                ))
            })
            .flatten();

        let at_cursor = word_at_cursor(&quick_add.title);
        if let Some(closed) = quick_add.names.closed.as_mut() {
            let keep = match &at_cursor {
                Some((start, word, before))
                    if *start == closed.start && *before == closed.before =>
                {
                    if !word.is_empty() {
                        closed.was_non_empty = true;
                        true
                    } else {
                        !closed.was_non_empty
                    }
                }
                _ => false,
            };
            if !keep {
                quick_add.names.closed = None;
            }
        }
        let mut place_changed = false;
        if edited {
            let lifted = crate::capture::lift_quick_add_place(
                quick_add.title.value(),
                domain,
                quick_add.snapshot.as_ref().as_ref(),
                &quick_add.default,
            );
            if let Ok((scope, env)) = lifted {
                if quick_add.scope != scope {
                    let mut known = quick_add.names.known.borrow_mut();
                    known.remove(&NameKind::Thread);
                    known.remove(&NameKind::After);
                    place_changed = true;
                }
                if quick_add.env != env {
                    place_changed = true;
                }
                quick_add.scope = scope;
                quick_add.env = env;
            }
        }
        let current_base_start = at_cursor.as_ref().and_then(|(start, word, before)| {
            (before.as_deref() == Some("!b") && !word.starts_with(['!', '#'])).then_some(*start)
        });
        if quick_add.names.base_token_start != current_base_start || place_changed {
            quick_add
                .names
                .branches
                .borrow_mut()
                .retain(|(_, entry)| matches!(entry, BranchCache::Loaded(_)));
            quick_add.names.base_token_start = current_base_start;
        }
        let mut open = self.completion_at_cursor(domain);
        if let (
            Some(open),
            Some((prev_start, prev_board, prev_key, prev_word, prev_selected, prev_offset)),
        ) = (open.as_mut(), previous_open)
        {
            if open.start == prev_start && open.from_board == prev_board {
                let matched = prev_key
                    .as_ref()
                    .and_then(|key| {
                        open.rows
                            .iter()
                            .position(|row| row.key.as_ref() == Some(key))
                    })
                    .or_else(|| open.rows.iter().position(|row| row.word == prev_word));
                if let Some(at) = matched {
                    open.selected = at;
                    open.line_offset.set(prev_offset);
                } else {
                    open.selected = prev_selected.min(open.rows.len().saturating_sub(1));
                    open.line_offset.set(0);
                }
            }
        }
        if let Some(quick_add) = self.quick_add.as_mut() {
            quick_add.names.open = open;
        }
    }

    /// The list for the word at the cursor.
    fn completion_at_cursor(&self, domain: &DomainState) -> Option<Completion> {
        let quick_add = self.quick_add.as_ref()?;
        let names = &quick_add.names;
        let (start, word, before) = word_at_cursor(&quick_add.title)?;
        if names
            .closed
            .as_ref()
            .is_some_and(|closed| closed.start == start && closed.before == before)
        {
            return None;
        }
        let list = |from_board, rows: Vec<Rc<Suggestion>>| {
            (!rows.is_empty()).then_some(Completion {
                start,
                from_board,
                rows,
                selected: 0,
                line_offset: Cell::new(0),
                max_line_offset: Cell::new(0),
            })
        };
        if word == "!" {
            return list(false, self.token_rows());
        }
        let kind = before.as_deref().and_then(NameKind::of_token)?;
        // A `#word` or another `!` token is never an argument to the preceding token.
        if word.starts_with(['!', '#']) {
            return None;
        }
        let query = word.to_lowercase();
        let known = self.names_of(kind, domain)?;
        let mut ranked: Vec<(u8, &Rc<Suggestion>)> = known
            .iter()
            .filter_map(|row| Some((row.rank(&query)?, row)))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let rows: Vec<Rc<Suggestion>> = ranked.into_iter().map(|(_, row)| row.clone()).collect();
        // `!p atlas` needs nothing more: `Tab` opens the details again.
        // Git branch names are case-sensitive (`!b release` stays open when only `Release` exists),
        // and environment IDs require lowercase ASCII (`!e BUILD-2` stays open so `Tab` fixes it).
        let exact = match kind {
            NameKind::Base => rows.iter().any(|row| row.word == word),
            NameKind::Environment => {
                rows.iter().any(|row| row.is(&query)) && domain.find_environment(&word).is_ok()
            }
            _ => rows.first().is_some_and(|row| row.is(&query)),
        };
        if exact {
            return None;
        }
        list(kind != NameKind::Checkout, rows)
    }

    /// Every token of the line, for a lone `!`.
    fn token_rows(&self) -> Vec<Rc<Suggestion>> {
        let elsewhere = crate::scope::projects_elsewhere();
        TOKENS
            .iter()
            .filter(|(kind, ..)| *kind != Some(NameKind::Environment) || self.env_choice(&[]))
            .filter(|(kind, ..)| *kind != Some(NameKind::Base) || !elsewhere)
            .map(|(_, token, what)| Rc::new(Suggestion::new(*token, format!("{token} {what}"), "")))
            .collect()
    }

    /// The names of `kind`.
    fn names_of(&self, kind: NameKind, domain: &DomainState) -> Option<Suggestions> {
        let quick_add = self.quick_add.as_ref()?;
        if kind == NameKind::Base {
            return Some(self.branches_of(domain, &quick_add.names));
        }
        if let Some(rows) = quick_add.names.known.borrow().get(&kind) {
            return Some(rows.clone());
        }
        let scope = &quick_add.scope;
        let rows = match kind {
            NameKind::Project => self.project_rows_to_name(domain),
            NameKind::Thread => self.thread_rows(scope),
            NameKind::Assignee => self.assignee_rows(),
            NameKind::After => self.after_rows(scope),
            NameKind::Checkout => checkout_rows(),
            NameKind::Environment | NameKind::Base => self.environment_rows(domain),
        };
        let rows: Suggestions = Rc::new(rows.into_iter().map(Rc::new).collect());
        let mut known = quick_add.names.known.borrow_mut();
        known.insert(kind, rows.clone());
        Some(rows)
    }

    /// Joined environments, verified against `domain.find_environment` so every offered word
    /// resolves uniquely back to its environment (covering both duplicate display names and
    /// ID-vs-name collisions).
    fn environment_rows(&self, domain: &DomainState) -> Vec<Suggestion> {
        domain
            .environments()
            .keys()
            .filter_map(|env| {
                let name = domain.environment_name(env);
                let id = env.as_str();
                let name_resolves = valid_token_word(name)
                    && domain.find_environment(name).ok().as_ref() == Some(env);
                let id_resolves =
                    valid_token_word(id) && domain.find_environment(id).ok().as_ref() == Some(env);
                if name_resolves {
                    let also = (id != name && id_resolves).then(|| id.to_string());
                    Some(Suggestion::named(name).also(also).for_env(env.clone()))
                } else if id_resolves {
                    let detail = if id == name { "" } else { id };
                    Some(Suggestion::new(id, name, detail).for_env(env.clone()))
                } else {
                    None
                }
            })
            .collect()
    }

    /// The branches already on disk where the line's task will run, or already cached from
    /// another machine's last list. Never triggers a network fetch while typing.
    fn branches_of(&self, domain: &DomainState, names: &NameState) -> Suggestions {
        if crate::scope::projects_elsewhere() {
            return Rc::default();
        }
        let place = self.named_place(domain);
        match Repository::of(domain, &place.0, place.1.as_ref()) {
            Ok(Repository::Here(project)) => {
                let mut read = names.branches.borrow_mut();
                if let Some((_, cached)) = read.iter().find(|(known, _)| *known == place) {
                    return match cached {
                        BranchCache::Loaded(rows) => rows.clone(),
                        BranchCache::Failed => Rc::default(),
                    };
                }
                match crate::git_base::list_cached_branches(&project) {
                    Ok(branches) => {
                        let rows = branch_suggestions(&branches);
                        read.push((place, BranchCache::Loaded(rows.clone())));
                        rows
                    }
                    Err(_) => {
                        read.push((place, BranchCache::Failed));
                        Rc::default()
                    }
                }
            }
            Ok(Repository::There(there)) => {
                // Read cached branches only; never dial/fetch a runner on keystroke.
                self.linked_branches
                    .known(&there)
                    .map(|known| branch_suggestions(&known.names))
                    .unwrap_or_default()
            }
            Err(_) => Rc::default(),
        }
    }

    /// Where the line sends its task, also while another of its tokens is not right yet.
    fn named_place(&self, domain: &DomainState) -> Place {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return (TaskScope::Global, None);
        };
        let snapshot = quick_add.snapshot.as_ref().as_ref();
        let words: Vec<&str> = quick_add.title.value().split_whitespace().collect();
        let argument = |at: usize| {
            words
                .get(at + 1)
                .copied()
                .filter(|word| !word.starts_with(['!', '#']))
        };
        let mut place = (quick_add.default.clone(), None);
        for (at, word) in words.iter().enumerate() {
            if *word == "!p" {
                match argument(at) {
                    Some(name) => {
                        if let Ok(path) = crate::scope::resolve_project_path(name, domain, snapshot)
                        {
                            place.0 = TaskScope::Project { path };
                        }
                    }
                    None => place.0 = TaskScope::Global,
                }
            } else if *word == "!e" {
                place.1 = argument(at).and_then(|name| domain.find_environment(name).ok());
            }
        }
        place
    }

    /// Each project by the shortest word that means it alone.
    ///
    /// Neutral keys (`tsk-proj://<uuid>`) have no real folder basename and are never inserted as
    /// raw UUIDs: they appear only when they carry a unique one-word title. Remote keys
    /// (`tsk-env://...`) use their title or unique folder name and never fall back to the raw key.
    fn project_rows_to_name(&self, domain: &DomainState) -> Vec<Suggestion> {
        let options: Vec<String> = self
            .project_options()
            .into_iter()
            .filter_map(|option| match option {
                ProjectScopeOption::Project(path) => Some(path.to_string_lossy().into_owned()),
                ProjectScopeOption::Home => None,
            })
            .collect();
        // The projects a folder name can mean, hidden ones too. Read once for all rows.
        let mut paths: BTreeSet<&str> = options.iter().map(String::as_str).collect();
        paths.extend(domain.projects().keys().map(String::as_str));
        paths.extend(domain.tasks().iter().filter_map(|task| match &task.scope {
            TaskScope::Project { path } => Some(path.as_str()),
            TaskScope::Global => None,
        }));
        let mut folders: BTreeMap<String, usize> = BTreeMap::new();
        for path in paths {
            if crate::scope::is_neutral_project_key(path) {
                continue;
            }
            let folder = crate::scope::project_basename(path).to_ascii_lowercase();
            *folders.entry(folder).or_default() += 1;
        }
        let names = self.project_names();
        options
            .iter()
            .filter_map(|path| {
                let label = project_option_label(Path::new(path), &names);
                let titled = |word: &str| domain.projects_with_title(word);
                let folder = (!crate::scope::is_neutral_project_key(path))
                    .then(|| crate::scope::project_basename(path))
                    .filter(|folder| {
                        valid_token_word(folder)
                            && folders.get(&folder.to_ascii_lowercase()) == Some(&1)
                            && titled(folder).iter().all(|other| other == path)
                    });
                let title = Some(label.as_str())
                    .filter(|label| valid_token_word(label) && titled(label) == [path]);
                let local_path = crate::scope::is_local_project_path(path)
                    .then_some(path.as_str())
                    .filter(|path| valid_token_word(path));
                let word = title.or(folder).or(local_path)?;
                let detail = if word == label { "" } else { word };
                let also = folder.filter(|folder| *folder != word).map(str::to_string);
                Some(Suggestion::new(word, label.as_str(), detail).also(also))
            })
            .collect()
    }

    /// The threads in use, those of the draft's active scope first.
    fn thread_rows(&self, scope: &TaskScope) -> Vec<Suggestion> {
        let archived = self.archived_projects();
        let mut found: BTreeSet<(bool, &str)> = BTreeSet::new();
        for task in self.snapshot.tasks() {
            let live = !task.soft_deleted && task.status != HumanStatus::Done;
            if let Some(thread) = task.thread.as_deref().filter(|_| live) {
                if !archived.hides(task) {
                    found.insert((task.scope != *scope, thread));
                }
            }
        }
        let mut seen = BTreeSet::new();
        found
            .into_iter()
            .filter(|(_, thread)| seen.insert(*thread))
            .map(|(_, thread)| Suggestion::named(thread))
            .collect()
    }

    fn assignee_rows(&self) -> Vec<Suggestion> {
        self.assignee_choices()
            .into_iter()
            .filter(|assignee| {
                // `capture.rs` always resolves `!a <name>` to an agent profile when one exists
                // with that name, so omit a shadowed person row to avoid misleading duplicates.
                !(assignee.is_person()
                    && assignee.name != crate::domain::OWNER
                    && self
                        .agent_names
                        .iter()
                        .any(|agent| agent.eq_ignore_ascii_case(&assignee.name)))
            })
            .map(|assignee| {
                if assignee.name == crate::domain::OWNER {
                    // As the board shows you.
                    let shown = crate::domain::display_name(&assignee.name);
                    return Suggestion::named(&shown).also(Some(assignee.name));
                }
                let detail = if assignee.is_person() {
                    "person"
                } else {
                    "agent"
                };
                Suggestion::new(assignee.name.clone(), assignee.name, detail)
            })
            .collect()
    }

    /// The tasks a new one can wait for: those of the draft's active scope first, then the newest.
    fn after_rows(&self, scope: &TaskScope) -> Vec<Suggestion> {
        let mut tasks: Vec<_> = self
            .snapshot
            .tasks()
            .iter()
            .filter(|task| can_be_waited_for(task))
            .collect();
        tasks.sort_by_key(|task| (task.scope != *scope, std::cmp::Reverse(task.name())));
        tasks
            .into_iter()
            .filter_map(|task| {
                let word = task.board_identifier()?;
                let label = format!("{word} {}", task.title);
                let number = task.number.map(|number| number.to_string());
                Some(
                    Suggestion::new(word, label, "")
                        .also(number)
                        .for_task(task.id),
                )
            })
            .collect()
    }

    /// Move the list's cursor, scrolling within a tall wrapped row first before advancing.
    pub(in crate::ui::board) fn move_completion(&mut self, down: bool) {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return;
        };
        if let Some(open) = quick_add.names.open.as_mut() {
            let max_offset = open.max_line_offset.get();
            let offset = open.line_offset.get().min(max_offset);
            open.line_offset.set(offset);
            if down {
                if offset < max_offset {
                    open.line_offset.set(offset + 1);
                } else if open.selected + 1 < open.rows.len() {
                    open.selected += 1;
                    open.line_offset.set(0);
                    open.max_line_offset.set(0);
                }
            } else if offset > 0 {
                open.line_offset.set(offset - 1);
            } else if open.selected > 0 {
                open.selected -= 1;
                open.line_offset.set(0);
                open.max_line_offset.set(0);
            }
        }
    }

    /// `Esc` with the list open: close it. `false` without one.
    pub(in crate::ui::board) fn close_completion(&mut self) -> bool {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return false;
        };
        let Some(open) = quick_add.names.open.take() else {
            return false;
        };
        let at_cursor = word_at_cursor(&quick_add.title);
        let (before, was_non_empty) = at_cursor
            .map(|(_, word, before)| (before, !word.is_empty()))
            .unwrap_or((None, false));
        quick_add.names.closed = Some(ClosedAt {
            start: open.start,
            before,
            was_non_empty,
        });
        true
    }

    /// Put row `index`, or the one under the cursor, into the line. `false` without a list.
    pub(in crate::ui::board) fn pick_completion(&mut self, index: Option<usize>) -> bool {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return false;
        };
        let Some(open) = quick_add.names.open.take() else {
            return false;
        };
        let Some(row) = open.rows.get(index.unwrap_or(open.selected)) else {
            return true;
        };
        let title = &mut quick_add.title;
        title.remove_range(open.start, title.cursor());
        title.insert_text(&row.word);
        // In the middle of a line the space that follows is there already.
        if title.cursor() == title.char_count() {
            title.insert_char(' ');
        } else {
            title.move_right();
        }
        if open.from_board {
            quick_add.has_board_text = true;
        }
        quick_add.names.closed = None;
        true
    }

    /// How far left of the cursor the list's word starts, in cells.
    pub(in crate::ui::board) fn completion_word_width(&self) -> usize {
        self.quick_add
            .as_ref()
            .and_then(|quick_add| word_at_cursor(&quick_add.title))
            .map_or(0, |(_, word, _)| display_width(&terminal_text(&word)))
    }
}

fn branch_suggestions(branches: &[String]) -> Suggestions {
    let taken = branches.iter().filter(|name| valid_token_word(name));
    Rc::new(taken.map(|name| Rc::new(Suggestion::named(name))).collect())
}

fn valid_token_word(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(char::is_whitespace)
        && !name.starts_with('#')
        && !matches!(name, "!p" | "!t" | "!a" | "!e" | "!b" | "!d" | "!w")
}
