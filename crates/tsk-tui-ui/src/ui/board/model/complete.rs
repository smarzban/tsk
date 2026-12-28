//! Names for the quick-add line: the list that opens while a title token is typed, and the
//! one-sign forms (`@claude`, `#auth`, `+atlas`, `=main`, `>T202`) of the `!` tokens.
//!
//! A sign makes a token only of a name the board knows, or of one that was picked here. Any
//! other word with a sign, such as `#123`, stays in the title.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

use crate::capture::QuickAddTokens;
use crate::domain::{Assignee, DomainState, EnvId, HumanStatus, TaskScope};
use crate::ui::edit::EditBuffer;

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

impl NameKind {
    fn of_token(word: &str) -> Option<Self> {
        Some(match word {
            "!p" => Self::Project,
            "!t" => Self::Thread,
            "!a" => Self::Assignee,
            "!e" => Self::Environment,
            "!b" => Self::Base,
            "!w" => Self::After,
            _ => return None,
        })
    }

    fn token(self) -> &'static str {
        match self {
            Self::Project => "!p",
            Self::Thread => "!t",
            Self::Assignee => "!a",
            Self::Environment => "!e",
            Self::Base => "!b",
            Self::After => "!w",
        }
    }

    fn of_sign(sign: char) -> Option<Self> {
        Some(match sign {
            '+' => Self::Project,
            '#' => Self::Thread,
            '@' => Self::Assignee,
            '=' => Self::Base,
            '>' => Self::After,
            _ => return None,
        })
    }

    /// The word's kind and what follows its sign.
    fn of_signed(word: &str) -> Option<(Self, &str)> {
        let sign = word.chars().next()?;
        Some((Self::of_sign(sign)?, &word[sign.len_utf8()..]))
    }
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The one word that goes into the line.
    pub(in crate::ui::board) word: String,
    pub label: String,
    /// Dim text beside the label.
    pub detail: String,
}

impl Suggestion {
    fn new(word: impl Into<String>, detail: impl Into<String>) -> Self {
        let word = word.into();
        Self {
            label: word.clone(),
            word,
            detail: detail.into(),
        }
    }

    /// `0` starts with the query, `1` holds it.
    fn rank(&self, query: &str) -> Option<u8> {
        let (word, label) = (self.word.to_lowercase(), self.label.to_lowercase());
        if word.starts_with(query) || label.starts_with(query) {
            Some(0)
        } else {
            (word.contains(query) || label.contains(query)).then_some(1)
        }
    }
}

/// The open list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// `None` lists the tokens themselves.
    kind: Option<NameKind>,
    /// Where the word under the cursor starts, in characters.
    start: usize,
    /// The word has its sign, which stays when a name is picked.
    signed: bool,
    pub rows: Vec<Suggestion>,
    pub selected: usize,
    /// The cursor was moved in the list: `Enter` then picks instead of saving.
    moved: bool,
}

/// What the line remembers about its words while it is open.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct NameState {
    pub(in crate::ui::board) open: Option<Completion>,
    /// The word whose list `Esc` closed.
    closed_at: Option<usize>,
    /// Signed words that stay in the title: pasted, or closed with `Esc`.
    literal: BTreeSet<String>,
    /// Signed words picked from the list, a new name included.
    picked: BTreeSet<String>,
    /// The signed words that are tokens now, for the row above the line.
    pub(in crate::ui::board) tokens: Vec<String>,
    /// Names are read once for a draft, branches once for each repository.
    known: RefCell<BTreeMap<NameKind, Rc<Vec<Suggestion>>>>,
    branches: RefCell<Vec<BranchNames>>,
}

type BranchNames = ((TaskScope, Option<EnvId>), Rc<Vec<Suggestion>>);

impl NameState {
    /// Keep every signed word of `text` in the title: nobody typed it here.
    pub(in crate::ui::board) fn keep_as_text(&mut self, text: &str) {
        let signed = |word: &&str| NameKind::of_signed(word).is_some();
        self.literal
            .extend(text.split_whitespace().filter(signed).map(str::to_string));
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

    /// The line's tokens, its signs read as the tokens they stand for.
    pub(in crate::ui::board) fn lift_quick_add(
        &self,
        domain: &DomainState,
    ) -> Result<QuickAddTokens, String> {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return Err("no draft is open".into());
        };
        let (line, _) = self.without_signs(domain);
        crate::capture::lift_quick_add_tokens(
            &line,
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
        let Some(quick_add) = self.quick_add.as_ref() else {
            return Default::default();
        };
        let mut words: Vec<String> = Vec::new();
        let mut tokens = Vec::new();
        let mut before = None;
        for word in quick_add.title.value().split_whitespace() {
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
        let names = &self.quick_add.as_ref()?.names;
        let (kind, name) = NameKind::of_signed(word)?;
        if name.is_empty() || names.literal.contains(word) {
            return None;
        }
        if names.picked.contains(word) {
            return Some((kind, name.into()));
        }
        if kind == NameKind::Assignee && name.eq_ignore_ascii_case("me") {
            return Some((kind, crate::domain::OWNER.into()));
        }
        let known = self.names_of(kind, domain);
        // Git tells branches apart by case. No other name does.
        let same = |known: &&Suggestion| match kind {
            NameKind::Base => known.word == name,
            _ => known.word.eq_ignore_ascii_case(name),
        };
        let known = known.iter().find(same)?;
        Some((kind, known.word.clone()))
    }

    /// Open, narrow or close the list for the word at the cursor.
    pub(in crate::ui::board) fn refresh_completion(&mut self, domain: &DomainState) {
        let open = self.completion_at_cursor(domain);
        if let Some(quick_add) = self.quick_add.as_mut() {
            quick_add.names.open = open;
        }
    }

    fn completion_at_cursor(&self, domain: &DomainState) -> Option<Completion> {
        let quick_add = self.quick_add.as_ref()?;
        let names = &quick_add.names;
        let (start, word, before) = word_at_cursor(&quick_add.title)?;
        if names.closed_at == Some(start) {
            return None;
        }
        let list = |kind, signed, rows: Vec<Suggestion>| {
            (!rows.is_empty()).then_some(Completion {
                kind,
                start,
                signed,
                rows,
                selected: 0,
                moved: false,
            })
        };
        if word == "!" {
            return list(None, false, self.token_rows());
        }
        let argument_of = before.as_deref().and_then(NameKind::of_token);
        let signed = NameKind::of_signed(&word);
        let (kind, query, signed) = match (argument_of, signed) {
            (Some(kind), Some((sign, name))) if kind == sign => (kind, name, true),
            (_, Some((kind, name))) => (kind, name, true),
            (Some(kind), None) if !word.starts_with('!') => (kind, word.as_str(), false),
            _ => return None,
        };
        if signed && names.literal.contains(&word) {
            return None;
        }
        let query = query.to_lowercase();
        let known = self.names_of(kind, domain);
        let mut ranked: Vec<(u8, &Suggestion)> = known
            .iter()
            .filter_map(|row| Some((row.rank(&query)?, row)))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let mut rows: Vec<Suggestion> = ranked.into_iter().map(|(_, row)| row.clone()).collect();
        let exact = |row: &Suggestion| row.word.eq_ignore_ascii_case(&query);
        // `!p atlas` is complete: `Tab` opens the details again.
        if !signed && rows.len() == 1 && exact(&rows[0]) {
            return None;
        }
        // A new name has to be picked, or `#later` would leave the title.
        let new = match kind {
            NameKind::Thread => Some("new thread"),
            NameKind::Assignee => Some("person"),
            _ => None,
        };
        let named = signed && query.starts_with(|first: char| first.is_ascii_alphabetic());
        if let (true, true, Some(detail)) = (rows.is_empty(), named, new) {
            if let Ok(name) = crate::domain::normalize_thread(&query) {
                rows.push(Suggestion::new(name, detail));
            }
        }
        list(Some(kind), signed, rows)
    }

    /// Every token of the line, for a lone `!`.
    fn token_rows(&self) -> Vec<Suggestion> {
        [
            ("!p", "project", "+"),
            ("!t", "thread", "#"),
            ("!a", "assignee", "@"),
            ("!b", "base branch", "="),
            ("!w", "runs after a task", ">"),
            ("!e", "machine", ""),
            ("!d", "due day, 2026-11-30", ""),
        ]
        .into_iter()
        .filter(|(token, ..)| *token != "!e" || self.env_choice(&[]))
        .map(|(token, what, sign)| Suggestion {
            word: token.into(),
            label: format!("{token} {what}"),
            detail: match sign {
                "" => String::new(),
                sign => format!("or {sign}"),
            },
        })
        .collect()
    }

    fn names_of(&self, kind: NameKind, domain: &DomainState) -> Rc<Vec<Suggestion>> {
        let Some(quick_add) = self.quick_add.as_ref() else {
            return Rc::default();
        };
        let names = &quick_add.names;
        if kind == NameKind::Base {
            let at = (quick_add.scope.clone(), self.named_env(domain));
            let known = names.branches.borrow();
            if let Some((_, rows)) = known.iter().find(|(known, _)| *known == at) {
                return rows.clone();
            }
            drop(known);
            let (rows, settled) = self.branch_rows(domain, &at.0, at.1.as_ref());
            let rows = Rc::new(rows);
            if settled {
                names.branches.borrow_mut().push((at, rows.clone()));
            }
            return rows;
        }
        if let Some(rows) = names.known.borrow().get(&kind) {
            return rows.clone();
        }
        let rows = Rc::new(match kind {
            NameKind::Project => self.project_rows_to_name(domain),
            NameKind::Thread => self.thread_rows(&quick_add.default),
            NameKind::Assignee => self.assignee_rows(),
            NameKind::Environment => domain
                .environments()
                .keys()
                .map(|env| domain.environment_name(env))
                .filter(|name| one_word(name))
                .map(|name| Suggestion::new(name, ""))
                .collect(),
            NameKind::After => self.after_rows(&quick_add.default),
            NameKind::Base => Vec::new(),
        });
        names.known.borrow_mut().insert(kind, rows.clone());
        rows
    }

    /// The machine the line names, also while another of its tokens is not right yet.
    fn named_env(&self, domain: &DomainState) -> Option<EnvId> {
        let line = self.quick_add_title_value();
        let words: Vec<&str> = line.split_whitespace().collect();
        let named = words.windows(2).rfind(|pair| pair[0] == "!e")?;
        domain.find_environment(named[1]).ok()
    }

    /// Each project by the shortest word that means it alone.
    fn project_rows_to_name(&self, domain: &DomainState) -> Vec<Suggestion> {
        let quick_add = self.quick_add.as_ref();
        let snapshot = quick_add.and_then(|quick_add| quick_add.snapshot.as_ref().as_ref());
        let names = self.project_names();
        self.project_options()
            .into_iter()
            .filter_map(|option| match option {
                ProjectScopeOption::Project(path) => Some(path),
                ProjectScopeOption::Home => None,
            })
            .filter_map(|path| {
                let key = path.to_string_lossy().into_owned();
                let label = project_option_label(&path, &names);
                let base = Path::new(&key)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                let means_it = |word: &String| {
                    one_word(word)
                        && crate::scope::resolve_project_path(word, domain, snapshot)
                            .is_ok_and(|found| found == key)
                };
                let word = [Some(label.clone()), base, Some(key.clone())]
                    .into_iter()
                    .flatten()
                    .find(means_it)?;
                Some(Suggestion {
                    detail: if word == label {
                        String::new()
                    } else {
                        word.clone()
                    },
                    word,
                    label,
                })
            })
            .collect()
    }

    /// The threads in use, those of the draft's own scope first.
    fn thread_rows(&self, scope: &TaskScope) -> Vec<Suggestion> {
        let mut found: BTreeSet<(bool, &str)> = BTreeSet::new();
        for task in self.snapshot.tasks() {
            let live = !task.soft_deleted && !task.archived && task.status != HumanStatus::Done;
            if let Some(thread) = task.thread.as_deref().filter(|_| live) {
                found.insert((task.scope != *scope, thread));
            }
        }
        let mut seen = BTreeSet::new();
        found
            .into_iter()
            .filter(|(_, thread)| seen.insert(*thread))
            .map(|(_, thread)| Suggestion::new(thread, ""))
            .collect()
    }

    fn assignee_rows(&self) -> Vec<Suggestion> {
        self.assignee_choices()
            .into_iter()
            .map(|assignee: Assignee| {
                let detail = if !assignee.is_person() {
                    "agent"
                } else if assignee.name == crate::domain::OWNER {
                    ""
                } else {
                    "person"
                };
                Suggestion::new(assignee.name, detail)
            })
            .collect()
    }

    /// The tasks a new one can wait for, those of the draft's own scope first.
    fn after_rows(&self, scope: &TaskScope) -> Vec<Suggestion> {
        let mut tasks: Vec<_> = self
            .snapshot
            .tasks()
            .iter()
            .filter(|task| {
                !task.soft_deleted
                    && !task.archived
                    && !task.is_notice()
                    && task.status != HumanStatus::Done
            })
            .filter_map(|task| Some((task.scope != *scope, task.number?, task)))
            .collect();
        tasks.sort_by_key(|(elsewhere, number, _)| (*elsewhere, std::cmp::Reverse(*number)));
        tasks
            .into_iter()
            .map(|(_, number, task)| Suggestion {
                word: format!("T{number}"),
                label: format!("T{number} {}", task.title),
                detail: String::new(),
            })
            .collect()
    }

    /// The branches already on disk, or as another machine last listed them, and whether that
    /// is all there is to read: a machine may still answer.
    fn branch_rows(
        &self,
        domain: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
    ) -> (Vec<Suggestion>, bool) {
        if crate::scope::projects_elsewhere() {
            return (Vec::new(), true);
        }
        let branches = match crate::ui::board::apply::repository_of(domain, scope, env) {
            Ok(Repository::Here(project)) => {
                crate::git_base::list_cached_branches(&project).unwrap_or_default()
            }
            Ok(Repository::There(at)) => match self.linked_branches.known(&at) {
                Some(known) => known.names,
                // The list is there for one of the next keys.
                None => {
                    self.linked_branches.ask(&at);
                    return (Vec::new(), false);
                }
            },
            Err(_) => Vec::new(),
        };
        let rows = branches
            .into_iter()
            .map(|branch| Suggestion::new(branch, ""))
            .collect();
        (rows, true)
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

    /// `Esc` with the list open: close it, and keep a signed word as text. `false` without one.
    pub(in crate::ui::board) fn close_completion(&mut self) -> bool {
        let Some(quick_add) = self.quick_add.as_mut() else {
            return false;
        };
        let Some(open) = quick_add.names.open.take() else {
            return false;
        };
        quick_add.names.closed_at = Some(open.start);
        if open.signed {
            if let Some((_, word, _)) = word_at_cursor(&quick_add.title) {
                quick_add.names.picked.remove(&word);
                quick_add.names.keep_as_text(&word);
            }
        }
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
        let chars: Vec<char> = quick_add.title.value().chars().collect();
        let cursor = quick_add.title.cursor();
        let mut word = String::new();
        if open.signed {
            word.extend(chars.get(open.start));
        }
        word.push_str(&row.word);
        if open.signed {
            quick_add.names.literal.remove(&word);
            quick_add.names.picked.insert(word.clone());
        }
        quick_add.names.closed_at = None;
        let before: String = chars[..open.start].iter().collect();
        let after: String = chars[cursor..].iter().collect();
        let end = open.start + word.chars().count() + 1;
        // The space that follows is there already in the middle of a line.
        let space = if after.is_empty() { " " } else { "" };
        quick_add.title = EditBuffer::new(&format!("{before}{word}{space}{after}"), end);
        true
    }

    /// Forget where `Esc` closed a list once the cursor is at another word.
    pub(in crate::ui::board) fn note_quick_add_word(&mut self) {
        if let Some(quick_add) = self.quick_add.as_mut() {
            let start = word_at_cursor(&quick_add.title).map(|(start, ..)| start);
            if quick_add.names.closed_at != start {
                quick_add.names.closed_at = None;
            }
        }
    }

    /// How far left of the cursor the list's word starts, in cells.
    pub(in crate::ui::board) fn completion_word_width(&self) -> usize {
        self.quick_add
            .as_ref()
            .and_then(|quick_add| word_at_cursor(&quick_add.title))
            .map_or(0, |(_, word, _)| {
                crate::ui::display_width(&crate::ui::terminal_text(&word))
            })
    }
}

fn one_word(name: &str) -> bool {
    !name.is_empty() && !name.contains(char::is_whitespace)
}
