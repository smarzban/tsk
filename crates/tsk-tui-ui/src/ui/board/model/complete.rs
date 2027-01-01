//! Names for the quick-add line: the list that opens while a title token is typed, and the
//! one-sign forms (`@claude`, `#auth`, `+atlas`, `=main`, `>T202`) of the `!` tokens.
//!
//! A sign makes a token only of a name the board knows, or of one that was picked here. Any
//! other word with a sign, such as `#123`, stays in the title.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::capture::QuickAddTokens;
use crate::domain::{DomainState, EnvId, HumanStatus, TaskScope};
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
    After,
}

/// The tokens of the line in the order a lone `!` lists them: what each names, its one-sign form
/// and what it sets.
const TOKENS: [(Option<NameKind>, &str, Option<char>, &str); 7] = [
    (Some(NameKind::Project), "!p", Some('+'), "project"),
    (Some(NameKind::Thread), "!t", Some('#'), "thread"),
    (Some(NameKind::Assignee), "!a", Some('@'), "assignee"),
    (Some(NameKind::Base), "!b", Some('='), "base branch"),
    (Some(NameKind::After), "!w", Some('>'), "runs after a task"),
    (Some(NameKind::Environment), "!e", None, "machine"),
    // A day is typed, so it has no list.
    (None, "!d", None, "due day, 2026-11-30"),
];

impl NameKind {
    fn of_token(word: &str) -> Option<Self> {
        TOKENS.iter().find(|(_, token, ..)| *token == word)?.0
    }

    fn token(self) -> &'static str {
        let row = TOKENS.iter().find(|(kind, ..)| *kind == Some(self));
        row.map_or("", |(_, token, ..)| token)
    }

    /// The kind of a word with a sign, and what follows the sign.
    fn of_signed(word: &str) -> Option<(Self, &str)> {
        let first = word.chars().next()?;
        let row = TOKENS.iter().find(|(_, _, sign, _)| *sign == Some(first))?;
        Some((row.0?, &word[first.len_utf8()..]))
    }
}

/// One row of the list.
#[derive(Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The one word that goes into the line.
    word: String,
    /// Another word that means the same: a titled project's folder, a task's bare number.
    also: Option<String>,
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
    /// The word has its sign, which stays when a name is picked.
    signed: bool,
    pub rows: Vec<Rc<Suggestion>>,
    pub selected: usize,
    /// The cursor was moved in the list: `Enter` then picks instead of saving.
    moved: bool,
}

/// What was decided about a signed word, whatever the board knows. It holds for that word
/// anywhere in the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Pasted, or closed with `Esc`: it stays in the title.
    Text,
    /// Picked from the list, a new name included.
    Picked,
}

/// Where a base branch is looked up.
type Place = (TaskScope, Option<EnvId>);

#[derive(Debug, Clone)]
enum Branches {
    Listed(Suggestions),
    /// Another machine was asked then, or git did not answer.
    Awaited(Instant),
}

/// How long an unanswered look at the branches stands before the next key asks again.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// What the line remembers about its words while it is open.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct NameState {
    pub(in crate::ui::board) open: Option<Completion>,
    /// The word whose list `Esc` closed.
    closed_at: Option<usize>,
    marks: BTreeMap<String, Mark>,
    /// The signed words that are tokens now, for the row above the line.
    pub(in crate::ui::board) tokens: Vec<String>,
    /// Names are read once until the board changes, branches once for each place.
    pub(super) known: RefCell<BTreeMap<NameKind, Suggestions>>,
    branches: RefCell<Vec<(Place, Branches)>>,
}

impl NameState {
    /// Keep the signed words of `text` in the title, unless `line` has them already: nobody
    /// typed them here.
    pub(in crate::ui::board) fn keep_as_text(&mut self, text: &str, line: &str) {
        let pasted = |word: &&str| {
            NameKind::of_signed(word).is_some() && !line.split_whitespace().any(|own| own == *word)
        };
        let words = text.split_whitespace().filter(pasted);
        self.marks
            .extend(words.map(|word| (word.to_string(), Mark::Text)));
    }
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

    /// The tokens of the line, its signs read as the tokens they stand for.
    pub(in crate::ui::board) fn lift_quick_add(
        &self,
        domain: &DomainState,
    ) -> Result<QuickAddTokens, String> {
        self.lift_line(domain, &self.without_signs(domain).0)
    }

    /// The tokens of `line`, which has no signs any more.
    pub(in crate::ui::board) fn lift_line(
        &self,
        domain: &DomainState,
        line: &str,
    ) -> Result<QuickAddTokens, String> {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return Err("no draft is open".into());
        };
        crate::capture::lift_quick_add_tokens(
            line,
            domain,
            quick_add.snapshot.as_ref().as_ref(),
            &quick_add.default,
            &self.agent_names,
            &self.linked_branches,
        )
    }

    /// The line with `@claude` as `!a claude`, and the words that were written so.
    pub(in crate::ui::board) fn without_signs(
        &self,
        domain: &DomainState,
    ) -> (String, Vec<String>) {
        let mut words: Vec<String> = Vec::new();
        let mut tokens = Vec::new();
        let mut before = None;
        for word in self.quick_add_title_value().split_whitespace() {
            match self.signed_name(domain, word) {
                Some((kind, name)) => {
                    // `!a @claude` has its token already.
                    if before != Some(kind) {
                        words.push(kind.token().into());
                    }
                    words.push(name);
                    tokens.push(word.to_string());
                }
                None => words.push(word.into()),
            }
            before = NameKind::of_token(word);
        }
        (words.join(" "), tokens)
    }

    /// What a signed word names, if it is a token.
    fn signed_name(&self, domain: &DomainState, word: &str) -> Option<(NameKind, String)> {
        let (kind, name) = NameKind::of_signed(word).filter(|(_, name)| !name.is_empty())?;
        match self.quick_add.as_ref()?.names.marks.get(word) {
            Some(Mark::Text) => return None,
            // The branch has to be one of the project the line names by now.
            Some(Mark::Picked) if kind != NameKind::Base => return Some((kind, name.into())),
            _ => {}
        }
        if kind == NameKind::Assignee && crate::domain::is_owner_alias(name) {
            return Some((kind, crate::domain::OWNER.into()));
        }
        let Some(known) = self.names_of(kind, domain) else {
            // Nobody can say yet. As `!b` it is looked up at the save, which says so.
            return Some((kind, name.into()));
        };
        let same = |known: &&Rc<Suggestion>| match kind {
            // Git tells branches apart by case.
            NameKind::Base => known.word == name,
            // `>5` is a comparison.
            NameKind::After => known.word.eq_ignore_ascii_case(name),
            _ => known.is(name),
        };
        let known = known.iter().find(same)?;
        Some((kind, known.word.clone()))
    }

    /// Follow a change of the line, or only of its cursor: what its words mean, where its task
    /// goes, and the list. The row above names where `Enter` saves, so a `!p` applies as it is
    /// typed and goes with it. One that is not right yet leaves the last good place.
    pub(in crate::ui::board) fn refresh_quick_add(&mut self, domain: &DomainState, edited: bool) {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return;
        };
        let at_cursor = word_at_cursor(&quick_add.title);
        let names = &mut quick_add.names;
        let words: BTreeSet<&str> = quick_add.title.value().split_whitespace().collect();
        names.marks.retain(|word, _| words.contains(word.as_str()));
        match at_cursor {
            // A word whose list was closed stays text while it grows.
            Some((start, word, _)) if names.closed_at == Some(start) => {
                if NameKind::of_signed(&word).is_some() {
                    names.marks.insert(word, Mark::Text);
                }
            }
            _ => names.closed_at = None,
        }
        if edited {
            let default = quick_add.default.clone();
            let (line, tokens) = self.without_signs(domain);
            let lifted = self.lift_line(domain, &line);
            if let Some(quick_add) = self.quick_add.as_mut() {
                quick_add.names.tokens = tokens;
                if let Ok(lifted) = lifted {
                    quick_add.scope = lifted.scope.unwrap_or(default);
                    quick_add.env = lifted.env;
                }
            }
        }
        let open = self.completion_at_cursor(domain);
        if let Some(quick_add) = self.quick_add.as_mut() {
            quick_add.names.open = open;
        }
    }

    /// Take up the branches another machine listed since the line asked for them.
    pub fn poll_quick_add_branches(&mut self, domain: &DomainState) {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return;
        };
        let awaited = |(_, branches): &(Place, Branches)| matches!(branches, Branches::Awaited(_));
        if !quick_add.names.branches.borrow().iter().any(awaited) {
            return;
        }
        let place = self.named_place(domain);
        let landed = matches!(
            Repository::of(domain, &place.0, place.1.as_ref()),
            Ok(Repository::There(there)) if self.linked_branches.known(&there).is_some()
        );
        let is_awaited = quick_add
            .names
            .branches
            .borrow()
            .iter()
            .any(|entry| entry.0 == place && awaited(entry));
        if landed && is_awaited {
            self.refresh_quick_add(domain, true);
            self.request_repaint();
        }
    }

    /// The list for the word at the cursor.
    fn completion_at_cursor(&self, domain: &DomainState) -> Option<Completion> {
        let quick_add = self.quick_add.as_ref()?;
        let names = &quick_add.names;
        let (start, word, before) = word_at_cursor(&quick_add.title)?;
        if names.closed_at == Some(start) {
            return None;
        }
        let list = |signed, rows: Vec<Rc<Suggestion>>| {
            (!rows.is_empty()).then_some(Completion {
                start,
                signed,
                rows,
                selected: 0,
                moved: false,
            })
        };
        if word == "!" {
            return list(false, self.token_rows());
        }
        if names.marks.get(&word) == Some(&Mark::Text) {
            return None;
        }
        let sign = NameKind::of_signed(&word);
        let signed = sign.is_some();
        let (kind, query) = match (sign, before.as_deref().and_then(NameKind::of_token)) {
            (Some(named), _) => named,
            (None, Some(kind)) if !word.starts_with('!') => (kind, word.as_str()),
            _ => return None,
        };
        let query = query.to_lowercase();
        let known = self.names_of(kind, domain)?;
        let mut ranked: Vec<(u8, &Rc<Suggestion>)> = known
            .iter()
            .filter_map(|row| Some((row.rank(&query)?, row)))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let mut rows: Vec<Rc<Suggestion>> =
            ranked.into_iter().map(|(_, row)| row.clone()).collect();
        let complete = rows.first().is_some_and(|row| row.is(&query));
        // `!p atlas` needs nothing more: `Tab` opens the details again.
        if !signed && complete {
            return None;
        }
        // A new name has to be picked, or `#later` would leave the title.
        let new = match kind {
            NameKind::Thread => Some("new thread"),
            NameKind::Assignee if !crate::domain::is_owner_alias(&query) => Some("person"),
            _ => None,
        };
        let named = signed && query.starts_with(|first: char| first.is_ascii_alphabetic());
        if let (false, true, Some(detail)) = (complete, named, new) {
            if let Ok(name) = crate::domain::normalize_thread(&query) {
                rows.push(Rc::new(Suggestion::new(name.clone(), name, detail)));
            }
        }
        list(signed, rows)
    }

    /// Every token of the line, for a lone `!`.
    fn token_rows(&self) -> Vec<Rc<Suggestion>> {
        TOKENS
            .iter()
            .filter(|(kind, ..)| *kind != Some(NameKind::Environment) || self.env_choice(&[]))
            .map(|(_, token, sign, what)| {
                let short = sign.map(|sign| format!("or {sign}")).unwrap_or_default();
                Rc::new(Suggestion::new(*token, format!("{token} {what}"), short))
            })
            .collect()
    }

    /// The names of `kind`. `None` when nobody can say yet, which only branches have.
    fn names_of(&self, kind: NameKind, domain: &DomainState) -> Option<Suggestions> {
        let quick_add = self.quick_add.as_ref()?;
        if kind == NameKind::Base {
            return self.branches_of(domain, &quick_add.names);
        }
        if let Some(rows) = quick_add.names.known.borrow().get(&kind) {
            return Some(rows.clone());
        }
        let scope = &quick_add.default;
        let rows = match kind {
            NameKind::Project => self.project_rows_to_name(domain),
            NameKind::Thread => self.thread_rows(scope),
            NameKind::Assignee => self.assignee_rows(),
            NameKind::After => self.after_rows(scope),
            NameKind::Environment | NameKind::Base => domain
                .environments()
                .keys()
                .map(|env| domain.environment_name(env))
                .filter(|name| one_word(name))
                .map(Suggestion::named)
                .collect(),
        };
        let rows: Suggestions = Rc::new(rows.into_iter().map(Rc::new).collect());
        let mut known = quick_add.names.known.borrow_mut();
        known.insert(kind, rows.clone());
        Some(rows)
    }

    /// The branches already on disk where the line's task will run, or as that machine last
    /// listed them.
    fn branches_of(&self, domain: &DomainState, names: &NameState) -> Option<Suggestions> {
        if crate::scope::projects_elsewhere() {
            return Some(Rc::default());
        }
        let place = self.named_place(domain);
        let mut read = names.branches.borrow_mut();
        let at = read.iter().position(|(known, _)| *known == place);
        let asked = match at.map(|at| &read[at].1) {
            Some(Branches::Listed(rows)) => return Some(rows.clone()),
            Some(Branches::Awaited(since)) => since.elapsed() < ASK_AGAIN,
            None => false,
        };
        let branches = match Repository::of(domain, &place.0, place.1.as_ref()) {
            Ok(Repository::Here(_)) if asked => None,
            Ok(Repository::Here(project)) => {
                let listed = crate::git_base::list_cached_branches(&project).ok();
                // A plain folder has none. A repository that did not answer may have.
                listed.or_else(|| (!project.join(".git").exists()).then(Vec::new))
            }
            Ok(Repository::There(there)) => {
                let known = self.linked_branches.known(&there);
                if known.is_none() && !asked {
                    self.linked_branches.ask(&there);
                }
                known.map(|known| known.names)
            }
            Err(_) => Some(Vec::new()),
        };
        let rows: Option<Suggestions> = branches.map(|branches| {
            // `!b` takes no word with a `#` in front.
            let taken = branches.iter().filter(|name| !name.starts_with('#'));
            Rc::new(taken.map(|name| Rc::new(Suggestion::named(name))).collect())
        });
        let found = match &rows {
            Some(rows) => Branches::Listed(rows.clone()),
            None if asked => return None,
            None => Branches::Awaited(Instant::now()),
        };
        match at {
            Some(at) => read[at].1 = found,
            None => read.push((place, found)),
        }
        rows
    }

    /// Where the line sends its task, also while another of its tokens is not right yet.
    fn named_place(&self, domain: &DomainState) -> Place {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return (TaskScope::Global, None);
        };
        let snapshot = quick_add.snapshot.as_ref().as_ref();
        let words: Vec<&str> = quick_add.title.value().split_whitespace().collect();
        let argument = |at: usize| {
            let next = words.get(at + 1).copied();
            next.filter(|word| !word.starts_with(['!', '#']))
        };
        let mut place = (quick_add.default.clone(), None);
        for (at, word) in words.iter().enumerate() {
            let project = match self.signed_project(domain, word) {
                Some(name) => Some(name),
                None if *word == "!p" => match argument(at) {
                    // `!p +atlas` is read at its sign.
                    Some(name) if name.starts_with('+') => continue,
                    Some(name) => Some(name.to_string()),
                    None => {
                        place.0 = TaskScope::Global;
                        continue;
                    }
                },
                None => None,
            };
            if let Some(name) = project {
                if let Ok(path) = crate::scope::resolve_project_path(&name, domain, snapshot) {
                    place.0 = TaskScope::Project { path };
                }
            }
            if *word == "!e" {
                place.1 = argument(at).and_then(|name| domain.find_environment(name).ok());
            }
        }
        place
    }

    fn signed_project(&self, domain: &DomainState, word: &str) -> Option<String> {
        let (kind, name) = word
            .starts_with('+')
            .then(|| self.signed_name(domain, word))??;
        (kind == NameKind::Project).then_some(name)
    }

    /// Each project by the shortest word that means it alone.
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
            let folder = crate::scope::project_basename(path).to_ascii_lowercase();
            *folders.entry(folder).or_default() += 1;
        }
        let names = self.project_names();
        options
            .iter()
            .filter_map(|path| {
                let label = project_option_label(Path::new(path), &names);
                let folder = crate::scope::project_basename(path);
                let titled = |word: &str| domain.projects_with_title(word);
                let folder = Some(folder).filter(|folder| {
                    one_word(folder)
                        && folders.get(&folder.to_ascii_lowercase()) == Some(&1)
                        && titled(folder).iter().all(|other| other == path)
                });
                let title =
                    Some(label.as_str()).filter(|label| one_word(label) && titled(label) == [path]);
                let word = title
                    .or(folder)
                    .or_else(|| Some(path.as_str()).filter(|path| one_word(path)))?;
                let detail = if word == label { "" } else { word };
                let also = folder.filter(|folder| *folder != word).map(str::to_string);
                Some(Suggestion::new(word, label.as_str(), detail).also(also))
            })
            .collect()
    }

    /// The threads in use, those of the draft's own scope first.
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

    /// The tasks a new one can wait for: those of the draft's own scope first, then the newest.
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
                Some(Suggestion::new(word, label, "").also(number))
            })
            .collect()
    }

    /// Move the list's cursor, stopping at the ends.
    pub(in crate::ui::board) fn move_completion(&mut self, down: bool) {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return;
        };
        if let Some(open) = quick_add.names.open.as_mut() {
            open.selected = match down {
                true => (open.selected + 1).min(open.rows.len() - 1),
                false => open.selected.saturating_sub(1),
            };
            open.moved = true;
        }
    }

    /// Whether `Enter` belongs to the list: its cursor was moved.
    pub(in crate::ui::board) fn completion_takes_enter(&self) -> bool {
        self.quick_add_completion().is_some_and(|open| open.moved)
    }

    /// `Esc` with the list open: close it. A word with a sign then stays text. `false` without one.
    pub(in crate::ui::board) fn close_completion(&mut self) -> bool {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return false;
        };
        let Some(open) = quick_add.names.open.take() else {
            return false;
        };
        quick_add.names.closed_at = Some(open.start);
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
        let mut word = String::new();
        if open.signed {
            word.extend(title.value().chars().nth(open.start));
        }
        word.push_str(&row.word);
        title.remove_range(open.start, title.cursor());
        title.insert_text(&word);
        // In the middle of a line the space that follows is there already.
        if title.cursor() == title.char_count() {
            title.insert_char(' ');
        } else {
            title.move_right();
        }
        if open.signed {
            quick_add.names.marks.insert(word, Mark::Picked);
        }
        quick_add.names.closed_at = None;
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

fn one_word(name: &str) -> bool {
    !name.is_empty() && !name.contains(char::is_whitespace)
}
