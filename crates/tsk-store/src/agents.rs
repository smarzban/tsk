//! Read-only agent profile configuration and launch command rendering.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use toml_edit::TableLike;

use crate::domain::{
    normalize_thread, resolve_assignee, resolve_on, thread_refusal_message, Assignee, BlockKind,
    BlockOn,
};
use crate::queue::{GroupBy, SortBy};

const CONFIG_FILE: &str = "config.toml";
pub const CONFIG_TEMP_PREFIX: &str = ".config.toml.tmp.";
static CONFIG_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The commented `config.toml` a full board open seeds. Every profile is commented out, and
/// the quoted default prompt must stay equal to [`DEFAULT_PROMPT`] (pinned by a test).
pub const STARTER_CONFIG: &str = r##"# tsk configuration
#
# tsk writes this file once and never updates it. Every setting, including
# ones added in later versions, is listed at
# https://gettsk.sh/docs/storage/#configuration
#
# Every setting below is commented out: remove the leading # to use one.
# An unknown key or a bad value makes that table an error: tsk does not use
# it and says why, on the board's status row or where the setting is used.
# tsk ignores top-level keys and tables it does not know.

# =============================================================================
# Agent profiles
# =============================================================================

# Agent profiles let you assign a task to an agent (`@` or `!a name`).
# In Herdr or Rex, starting an assigned project task (ctrl+s) dispatches it:
# tsk creates a git worktree for the task, opens a Herdr workspace or Rex
# session there, and runs the profile's command. Outside Herdr and Rex, or on
# a desk task, a start only sets the status.
#
# Any agent that runs in a terminal works, including ones not listed here.
# A profile needs only:
#
#   [agent.<name>]                     the profile's name
#   command = ["program", "arg", ...]  the program and its arguments
#
# A name is lowercase letters, digits, - and ., up to 32 characters, and
# starts with a letter or digit. Quote a name with dots: [agent."a.b"].
#
# tsk adds the prompt as the LAST argument, so the agent must accept its first
# message as a trailing argument (`claude "…"`, `pi "…"`, `codex "…"`).
#
# Optional:
#   prompt = "…"         replaces `[project] prompt`, `[dispatch] prompt`,
#                        and the default prompt below
#   prompt_append = "…"  adds to the end of the prompt; setting it together
#                        with `prompt` is a config error
#   [agent.<name>.env]   extra environment variables, as strings
#   KEY = "value"
#
# Placeholders, usable in `command`, `prompt`, and `prompt_append`:
#   {number}    task number, e.g. 12
#   {title}     task title
#   {notes}     task notes
#   {steps}     task steps, one per line as [ ] or [x]
#   {artifacts} task artifacts, one per line as - label: target
#   {worktree}  path of the task's worktree
#   {branch}    the task's branch
#   {base}      the branch the work starts from, e.g. main
#   {on}        who the agent hands reviews and blocks to: the project's
#               `review_on`, or `you`

# =============================================================================
# The default prompt, used when no table sets `prompt`:
#
#   You were dispatched to T{number} ({title}) in worktree {worktree} on
#   branch {branch}, based on {base}. tsk sets its status on launch: do not
#   start it yourself.
#
#   1. Read the task: `tsk list {number} --json --compact --include
#      last-closed`. The notes are your brief. On a relaunch, start with
#      `last_closed`, the record that closed last: its `replies`, or its
#      `feedback` and failed `checks` when it was `sent_back`.
#   2. Follow the repo's agent instructions: read AGENTS.md or CLAUDE.md,
#      unless it is already in your context.
#   3. Work only on {branch}. Tick steps as you finish them: `tsk steps
#      {number} check <short_id>... --json`. Run the project's checks before
#      saying you are done.
#   4. Push and open a pull request into {base}, unless the lines after this
#      list say otherwise. Never merge it.
#   5. Hand back: `tsk status {number} review --on {on} --done "…" --check
#      "…" --json`, one short `--done`, one `--check` per thing to verify,
#      `--next` for what comes after, `--artifact <url|/abs/path>` per link.
#      When you need a decision, block it with your question: `tsk status
#      {number} blocked --on {on} --why "…" --json`, adding `--needs` and
#      one `--option` per choice. If your notes name someone else to hand it
#      to, use that name instead of {on}. Then stop and wait.
#   6. `[tsk T{number} unblocked] …` answers your block, and `[tsk T{number}
#      reply] …` is a reply. `[tsk T{number} sent back] …` is review
#      feedback, with any failed checks: address it, then set review again.
#   7. Never set the task to done; the person who reviews it does.
#
#   These commands are all you need; `tsk guide worker` has the rest. Exit 1
#   is a refusal: fix the cause it names. Exit 2 saved nothing: fix the
#   command. Exit 3 is unsure: read the task before you retry.
# =============================================================================

# Without a pull request (`pull_request` in `[dispatch]` below), line 4 asks for
# commits on {branch} only, and no push.

# `tsk dispatch T12 --show-prompt` shows exactly what an agent gets.

# =============================================================================
# Examples using the default prompt
# =============================================================================

# Flags follow the program, e.g. a model: ["codex", "--model", "<model>"].

# [agent.opus]
# command = ["claude", "--model", "claude-opus-5-5"]

# [agent.codex]
# command = ["codex"]

# `env` sets variables for that agent only, here to mark its commits as the
# agent's. Do not put API keys here: this file is plain text.
# [agent.builder]
# command = ["pi", "--model", "xai/grok-4.7", "--thinking", "high"]
# [agent.builder.env]
# GIT_AUTHOR_NAME = "builder (via tsk)"
# GIT_COMMITTER_NAME = "builder (via tsk)"

# =============================================================================
# Examples with their own prompt
# =============================================================================

# A quick fixer for small tasks, with the task text inlined.
# [agent.grok]
# command = ["grok"]
# prompt = """
# Fix T{number}: {title}
#
# {notes}
#
# {steps}
#
# Keep the change small, commit on {branch}, open a pull request into {base},
# then set the task to review with `tsk status {number} review --on {on}`.
# """

# =============================================================================
# Adding to the default prompt
# =============================================================================

# `prompt_append` keeps the default prompt and adds your own lines after it.
# [agent.claude-reviewed]
# command = ["claude"]
# prompt_append = "Before review, run the review checklist in CONTRIBUTING.md."

# =============================================================================
# On Windows (preview)
# =============================================================================

# tsk starts the agent through Windows PowerShell, so `command` may name an
# .exe or the .ps1 shim npm installs (pi, codex). Write Windows paths as
# literal strings ('...') so their backslashes stay as typed.
# [agent.claude-win]
# command = ['C:\Users\you\.local\bin\claude.exe']

# =============================================================================
# Project settings
# =============================================================================

# Settings for one project, keyed by its repository path (`~` is your home
# folder). They live only in this file, never in the repository. Desk tasks
# never use them.
#   review_on      who agents hand reviews and blocks to, the {on} value:
#                  `you` (the default), an agent profile's name, or any
#                  other name. A task handed to anyone but you stays out of
#                  NEEDS YOU until someone hands it on, e.g.
#                  `tsk edit T12 --on you`.
#   prompt         replaces the default and `[dispatch] prompt` for this
#                  project; setting it with `prompt_append` is an error
#   prompt_append  added after the prompt, after `[dispatch] prompt_append`
#                  and before the profile's own `prompt_append`
#   pull_request   "auto" or "off", overriding `[dispatch]` `pull_request`
#   worktrees      worktree root for this project, overriding `[dispatch]`
#                  `worktrees`; absolute or starting with `~`
# [project."~/code/my-app"]
# review_on = "coordinator"
# prompt_append = "Run `make check` before review."

# =============================================================================
# Global config
# =============================================================================

# `m` on the cleanup card (or `tsk status T12 done --merge`) merges the task's
# open pull request with the GitHub CLI (`gh`), then marks the task done and
# cleans up.
#   method  "merge" (the default), "squash", or "rebase"
# [merge]
# method = "merge"

# The diff tool that `i` on a task (or `tsk diff T12`) opens in the task's
# worktree. tsk runs it without a shell and shows no diffs itself.
#   command  the program and its arguments. Takes the placeholders above
#            except {on}, and two more:
#              {base_commit}  the commit the task's branch started from
#              {agent_pane}   the pane of the agent that did the work. With no
#                             agent running, tsk leaves that argument out,
#                             and an option right before it
# [diff]
# command = ["git", "diff", "{base_commit}"]

# Worktree location and global prompt defaults for every project dispatch.
#   worktrees      an absolute path or one starting with `~`, outside every
#                  project; the default is the `worktrees` folder beside this
#                  file. `[project."<path>"]` `worktrees` overrides it
#   prompt         replaces the default prompt for every dispatch; setting
#                  it with `prompt_append` is an error
#   prompt_append  added after the prompt for every dispatch, before project
#                  and profile `prompt_append`
#   pull_request   "auto" (the default): the default prompt asks for a pull
#                  request when the repository has a Git remote, and asks for
#                  commits only when it has none or Git cannot answer; "off":
#                  always commits only. A `prompt` of your own is sent as written
# [dispatch]
# worktrees = "~/code/worktrees"

# The group and sort a fresh board starts from (`g` and `s` change them for
# the session only). `group` and `sort` set the desk; `project_group` and
# `project_sort` set every project board. `messages` shows or hides the agent
# message lines under board rows (`z` toggles them for the session). `me` is
# the name the board shows for you, such as `@sam` on a task assigned to you.
#   group          "none" (the default), "project", "thread", or "assignee"
#   sort           "recent" (the default), "project", "thread", "title",
#                  "assignee", or "due"
#   project_group  "none" (the default), "thread", or "assignee"
#   project_sort   "recent" (the default), "thread", "title", "assignee", or "due"
#   messages       "shown" (the default) or "hidden"
#   me             `you` by default; a name of lowercase letters, digits, -
#                  and ., up to 32 characters, starting with a letter or
#                  digit, and not an agent profile's name
# The values below are the defaults, except `me`: uncommenting the block
# changes only the name the board shows for you.
# [board]
# group = "none"
# sort = "recent"
# project_group = "none"
# project_sort = "recent"
# messages = "shown"
# me = "sam"

# =============================================================================
# Other machines
# =============================================================================

# On a machine that joined another one's board: the folders with the
# repositories that board may dispatch agents in. None until you list one.
#   allowed_roots  absolute paths, or paths starting with `~`
# [serve]
# allowed_roots = ["~/code"]

# Whether that board may start agents here at all, while `tsk runner start`
# runs. Each needs an approval that you signed.
#   enabled  true or false (the default)
#   confirm  true (the default): ask here before each one; false: do not ask,
#            for a machine nobody sits at
# [runner]
# enabled = true
# confirm = true

# =============================================================================
# Backups
# =============================================================================

# Backups copy tsk.json and this file (without `env` values) to a git
# repository, using your own `git` and its credentials. `tsk backup setup`
# makes a private GitHub repository with `gh`; `tsk backup add <git-url>` adds
# any other. Both write an entry like the one below. `tsk backup list` shows
# how each went, and `tsk restore` puts a version back. Backups hold your task
# notes: keep the repository private.
#   kind   optional; "git" is the only kind
#   url    the repository to push to (required)
#   every  "save" (the default): after every save; "daily": on the first
#          save or full board open 24 hours after the last backup
# [[backup]]
# kind = "git"
# url = "git@github.com:you/tsk-backup.git"
# every = "save"
"##;

/// Seed the commented profile examples on a full board open.
///
/// The temporary file is complete and synced before one atomic hard-link creates the target.
/// A target that already exists wins without being changed, including an empty file.
pub fn seed_on_open(state_dir: &Path) -> io::Result<bool> {
    let target = state_dir.join(CONFIG_FILE);
    // The common case is an existing file: answer without writing anything. The hard
    // link below still decides the race when two opens find it missing at once.
    if target.exists() {
        return Ok(false);
    }
    crate::fsperm::ensure_private_dir(state_dir)?;
    let tmp = unique_tmp_path(state_dir);
    let write_result = (|| -> io::Result<bool> {
        let mut temp_file = create_private_temp(&tmp)?;
        temp_file.write_all(STARTER_CONFIG.as_bytes())?;
        crate::fsperm::sync_file(&temp_file)?;
        drop(temp_file);
        match fs::hard_link(&tmp, &target) {
            Ok(()) => {
                fs::remove_file(&tmp)?;
                crate::fsperm::sync_file(&fs::File::open(state_dir)?)?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                fs::remove_file(&tmp)?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

fn create_private_temp(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn unique_tmp_path(dir: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = CONFIG_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        "{CONFIG_TEMP_PREFIX}{}.{nanos}.{sequence}",
        std::process::id()
    ))
}

/// Whether `name` is one that [`unique_tmp_path`] gives: the prefix and three numbers. Whatever else
/// begins like that is someone's own.
pub(crate) fn is_temp_name(name: &str) -> bool {
    let numbers = name.strip_prefix(CONFIG_TEMP_PREFIX);
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    numbers
        .is_some_and(|numbers| numbers.split('.').count() == 3 && numbers.split('.').all(is_number))
}

/// `<state_dir>/config.toml`'s text, `None` when the file does not exist.
pub(crate) fn read_config(state_dir: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(state_dir.join(CONFIG_FILE)) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Replace `<state_dir>/config.toml` with `content`.
pub(crate) fn write_config(state_dir: &Path, content: &str) -> io::Result<()> {
    write_state_file(state_dir, CONFIG_FILE, content)
}

/// Replace `<state_dir>/<name>` with `content`: a private, synced temp file renamed over the
/// target, so a reader sees the old file or the new one, never a torn one.
pub fn write_state_file(state_dir: &Path, name: &str, content: &str) -> io::Result<()> {
    replace_state_file(state_dir, name, content.as_bytes(), create_private_temp)
}

/// [`write_state_file`] for a file that holds a secret. No other user can open it, on Windows
/// either, and at no moment.
pub(crate) fn write_secret_file(state_dir: &Path, name: &str, content: &str) -> io::Result<()> {
    write_secret_bytes(state_dir, name, content.as_bytes())
}

pub(crate) fn write_secret_bytes(state_dir: &Path, name: &str, content: &[u8]) -> io::Result<()> {
    let create = crate::fsperm::create_owner_only_file;
    replace_state_file(state_dir, name, content, create)
}

fn replace_state_file(
    state_dir: &Path,
    name: &str,
    content: &[u8],
    create: fn(&Path) -> io::Result<fs::File>,
) -> io::Result<()> {
    crate::fsperm::ensure_private_dir(state_dir)?;
    let tmp = unique_tmp_path(state_dir);
    let result = (|| -> io::Result<()> {
        let mut temp_file = create(&tmp)?;
        temp_file.write_all(content)?;
        crate::fsperm::sync_file(&temp_file)?;
        drop(temp_file);
        crate::fsperm::replace_file(&tmp, &state_dir.join(name))?;
        #[cfg(not(windows))]
        crate::fsperm::sync_file(&fs::File::open(state_dir)?)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

macro_rules! default_prompt {
    ($step4:literal) => {
        concat!(
            "You were dispatched to T{number} ({title}) in worktree {worktree} on branch {branch}, based on {base}. tsk sets its status on launch: do not start it yourself.\n\n",
            "1. Read the task: `tsk list {number} --json --compact --include last-closed`. The notes are your brief. On a relaunch, start with `last_closed`, the record that closed last: its `replies`, or its `feedback` and failed `checks` when it was `sent_back`.\n",
            "2. Follow the repo's agent instructions: read AGENTS.md or CLAUDE.md, unless it is already in your context.\n",
            "3. Work only on {branch}. Tick steps as you finish them: `tsk steps {number} check <short_id>... --json`. Run the project's checks before saying you are done.\n",
            "4. ",
            $step4,
            ", unless the lines after this list say otherwise. Never merge it.\n",
            "5. Hand back: `tsk status {number} review --on {on} --done \"…\" --check \"…\" --json`, one short `--done`, one `--check` per thing to verify, `--next` for what comes after, `--artifact <url|/abs/path>` per link. When you need a decision, block it with your question: `tsk status {number} blocked --on {on} --why \"…\" --json`, adding `--needs` and one `--option` per choice. If your notes name someone else to hand it to, use that name instead of {on}. Then stop and wait.\n",
            "6. `[tsk T{number} unblocked] …` answers your block, and `[tsk T{number} reply] …` is a reply. `[tsk T{number} sent back] …` is review feedback, with any failed checks: address it, then set review again.\n",
            "7. Never set the task to done; the person who reviews it does.\n\n",
            "These commands are all you need; `tsk guide worker` has the rest. Exit 1 is a refusal: fix the cause it names. Exit 2 saved nothing: fix the command. Exit 3 is unsure: read the task before you retry."
        )
    };
}

/// Prompt used by a profile that does not define its own template. It assumes a git
/// worktree, which dispatch guarantees (non-git projects refuse before rendering).
pub const DEFAULT_PROMPT: &str = default_prompt!("Push and open a pull request into {base}");

/// Built-in default prompt when the agent should commit locally without pushing or opening a PR.
const DEFAULT_PROMPT_COMMIT_ONLY: &str =
    default_prompt!("Commit your work on {branch}. Do not push it or open a pull request");

/// Whether the repository has a Git remote that a pull request could target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryRemote {
    Present,
    Absent,
}

/// Whether the default prompt asks for a pull request: `pull_request` in `[dispatch]` and
/// `[project."<path>"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PullRequestMode {
    /// Only in a repository with a Git remote.
    #[default]
    Auto,
    Off,
}

impl PullRequestMode {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "auto" => Ok(Self::Auto),
            "off" => Ok(Self::Off),
            other => Err(format!("pull_request {other:?} is not auto or off")),
        }
    }
}

/// `config.toml`, read and parsed once for every setting taken from it.
///
/// Each extractor checks only its own table, so a bad table never breaks another setting. A
/// missing file is every setting's default; an unreadable or malformed one is reported by the
/// extractors that report errors, the way each setting's own `load` always has.
#[derive(Debug, Clone)]
pub struct ConfigDocument {
    path: PathBuf,
    state: std::rc::Rc<ConfigState>,
}

#[derive(Debug)]
enum ConfigState {
    Missing,
    Unreadable(io::ErrorKind, String),
    Malformed(toml_edit::TomlError),
    Parsed(toml_edit::Document<String>),
}

/// The document's identity on disk, so a cached read is reused only while the file is unchanged.
pub type ConfigStamp = Option<(u64, Option<SystemTime>, u64)>;

thread_local! {
    /// Reads cached by [`with_config_cache`] while its work runs; `None` outside it.
    static CONFIG_CACHE: std::cell::RefCell<Option<Vec<(PathBuf, ConfigStamp, ConfigDocument)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CONFIG_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread read `config.toml` from disk.
#[cfg(any(test, feature = "test-support"))]
pub fn config_reads() -> usize {
    CONFIG_READS.with(std::cell::Cell::get)
}

/// Run `work` with `config.toml` read at most once per state directory: every setting asked for
/// inside it shares one read and parse while the file stays unchanged. The CLI wraps each
/// verb in it; the board reads afresh at each action, so an edit made meanwhile applies.
pub fn with_config_cache<T>(work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Vec<(PathBuf, ConfigStamp, ConfigDocument)>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CONFIG_CACHE.with(|cache| *cache.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(CONFIG_CACHE.with(|cache| cache.borrow_mut().replace(Vec::new())));
    work()
}

fn config_stamp(path: &Path) -> ConfigStamp {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    Some((metadata.len(), metadata.modified().ok(), inode))
}

impl ConfigDocument {
    /// Moves when the file of [`Self::read`] is written again. One `stat`.
    pub fn stamp(state_dir: impl AsRef<Path>) -> ConfigStamp {
        config_stamp(&state_dir.as_ref().join(CONFIG_FILE))
    }

    /// Read `<state_dir>/config.toml`, or reuse this verb's read of it (see
    /// [`with_config_cache`]).
    pub fn read(state_dir: impl AsRef<Path>) -> Self {
        let path = state_dir.as_ref().join(CONFIG_FILE);
        let caching = CONFIG_CACHE.with(|cache| cache.borrow().is_some());
        if !caching {
            return Self::read_from_disk(path);
        }
        let stamp = config_stamp(&path);
        let cached = CONFIG_CACHE.with(|cache| {
            cache.borrow().as_ref().and_then(|entries| {
                entries
                    .iter()
                    .find(|(cached, cached_stamp, _)| *cached == path && *cached_stamp == stamp)
                    .map(|(_, _, document)| document.clone())
            })
        });
        if let Some(document) = cached {
            return document;
        }
        let document = Self::read_from_disk(path.clone());
        CONFIG_CACHE.with(|cache| {
            if let Some(entries) = cache.borrow_mut().as_mut() {
                entries.retain(|(cached, _, _)| *cached != path);
                entries.push((path, stamp, document.clone()));
            }
        });
        document
    }

    fn read_from_disk(path: PathBuf) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        CONFIG_READS.with(|reads| reads.set(reads.get() + 1));
        let state = match fs::read_to_string(&path) {
            Ok(content) => Self::parse_state(content),
            Err(source) if source.kind() == io::ErrorKind::NotFound => ConfigState::Missing,
            Err(source) => ConfigState::Unreadable(source.kind(), source.to_string()),
        };
        Self {
            path,
            state: std::rc::Rc::new(state),
        }
    }

    /// A document from text, as if read from `config.toml`.
    pub fn parse(content: &str) -> Self {
        Self {
            path: PathBuf::from(CONFIG_FILE),
            state: std::rc::Rc::new(Self::parse_state(content.to_string())),
        }
    }

    fn parse_state(content: String) -> ConfigState {
        match toml_edit::Document::parse(content) {
            Ok(document) => ConfigState::Parsed(document),
            Err(error) => ConfigState::Malformed(error),
        }
    }

    /// The parsed document: `None` for a missing file, an error for an unreadable or malformed one.
    fn table(&self) -> Result<Option<&toml_edit::Table>, AgentLoadError> {
        match &*self.state {
            ConfigState::Missing => Ok(None),
            ConfigState::Unreadable(kind, message) => Err(AgentLoadError::Io {
                path: self.path.clone(),
                source: io::Error::new(*kind, message.clone()),
            }),
            ConfigState::Malformed(error) => Err(AgentLoadError::MalformedToml {
                source: Box::new(error.clone()),
            }),
            ConfigState::Parsed(document) => Ok(Some(document.as_table())),
        }
    }

    /// `[agent.<name>]` profiles and `[project."<path>"]` settings.
    pub fn agent_profiles(&self) -> Result<AgentProfiles, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(AgentProfiles::default()), AgentProfiles::from_table)
    }

    /// `[board] me`, checked against `profiles`. A malformed file is no name: the profile
    /// loader reports it.
    pub fn owner_name(&self, profiles: &AgentProfiles) -> OwnerName {
        match self.table() {
            Ok(Some(table)) => OwnerName::from_table(table, profiles),
            Ok(None) | Err(AgentLoadError::MalformedToml { .. }) => OwnerName::default(),
            Err(error) => OwnerName {
                name: None,
                error: Some(error.to_string()),
            },
        }
    }

    /// `[merge] method`.
    pub fn merge_method(&self) -> Result<MergeMethod, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(MergeMethod::default()), MergeMethod::from_table)
    }

    /// `[diff]` settings.
    pub fn diff_settings(&self) -> Result<DiffSettings, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(DiffSettings::default()), DiffSettings::from_table)
    }

    /// `[board]` layout defaults.
    pub fn board_defaults(&self) -> Result<BoardDefaults, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(BoardDefaults::default()), BoardDefaults::from_table)
    }

    /// `[dispatch]` settings.
    pub fn dispatch_settings(&self) -> Result<DispatchSettings, AgentLoadError> {
        self.table()?.map_or_else(
            || Ok(DispatchSettings::default()),
            DispatchSettings::from_table,
        )
    }

    /// `[serve]` settings.
    pub fn serve_settings(&self) -> Result<ServeSettings, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(ServeSettings::default()), ServeSettings::from_table)
    }

    /// `[runner]` settings.
    pub fn runner_settings(&self) -> Result<RunnerSettings, AgentLoadError> {
        self.table()?
            .map_or_else(|| Ok(RunnerSettings::default()), RunnerSettings::from_table)
    }
}

/// All agent profiles loaded from one state directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProfiles {
    profiles: BTreeMap<String, AgentProfile>,
    /// `[project."<path>"]` settings in file order; the first key naming a project wins.
    projects: Vec<(String, ProjectSettings)>,
}

impl AgentProfiles {
    /// Load profiles from `<state_dir>/config.toml`. A missing file is an empty profile set.
    pub fn load(state_dir: impl AsRef<Path>) -> Result<Self, AgentLoadError> {
        ConfigDocument::read(state_dir).agent_profiles()
    }

    #[cfg(test)]
    fn parse(content: &str) -> Result<Self, AgentLoadError> {
        ConfigDocument::parse(content).agent_profiles()
    }

    /// Profiles of another machine, of which only the names are known.
    pub fn named(names: &[String]) -> Self {
        let unknown = || AgentProfile {
            command: Vec::new(),
            prompt: None,
            prompt_append: None,
            env: BTreeMap::new(),
        };
        Self {
            profiles: names.iter().map(|name| (name.clone(), unknown())).collect(),
            projects: Vec::new(),
        }
    }

    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let projects = match document.get("project") {
            None => Vec::new(),
            Some(item) => parse_projects(item)?,
        };
        // Other top-level keys are settings for other features, possibly from a newer
        // binary: ignore them so an older tsk still reads its profiles.
        let Some(agents) = document.get("agent") else {
            return Ok(Self {
                profiles: BTreeMap::new(),
                projects,
            });
        };
        let agents = agents
            .as_table_like()
            .ok_or_else(|| AgentLoadError::InvalidDocument {
                message: "expected [agent.<name>] tables".into(),
            })?;

        let mut profiles = BTreeMap::new();
        for (name, item) in agents.iter() {
            validate_name(name)?;
            let table = item
                .as_table_like()
                .ok_or_else(|| invalid_profile(name, "profile must be a [agent.<name>] table"))?;
            profiles.insert(name.to_string(), parse_profile(name, table)?);
        }
        Ok(Self { profiles, projects })
    }

    /// Whether `content` parses as profiles (tests of other modules).
    #[cfg(test)]
    pub(crate) fn parse_for_tests(content: &str) -> bool {
        Self::parse(content).is_ok()
    }

    pub fn get(&self, name: &str) -> Option<&AgentProfile> {
        self.profiles.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.profiles.keys().map(String::as_str)
    }

    /// The `[project."<path>"]` settings for a task's repository. Keys expand `~` and compare
    /// like project paths do (canonically when both exist); the first match in the file wins.
    pub fn project(&self, path: &Path) -> Option<&ProjectSettings> {
        let path = path.to_string_lossy();
        self.projects
            .iter()
            .find(|(key, _)| crate::scope::paths_equivalent(&crate::scope::expand_home(key), &path))
            .map(|(_, settings)| settings)
    }

    /// Read a typed assignee by the name rule against these profiles: you, a profile (an
    /// agent), or any other valid name (a person).
    pub fn resolve_assignee(&self, input: &str) -> Result<Assignee, String> {
        resolve_assignee(input, |name| self.profiles.contains_key(name))
            .map_err(|error| thread_refusal_message(error).replacen("thread", "assignee", 1))
    }

    /// Read a typed waiting-on value by the name rule against these profiles. Task addresses
    /// count only on a block.
    pub fn resolve_on(&self, input: &str, kind: BlockKind) -> BlockOn {
        resolve_on(input, kind, |name| self.profiles.contains_key(name))
    }
}

/// `[board] me` in `config.toml`: the name your handle shows instead of `you`. It never names
/// an agent profile, and it changes no stored data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerName {
    pub name: Option<String>,
    /// Why the setting was not used: a bad name, or one an agent profile already has.
    pub error: Option<String>,
}

impl OwnerName {
    /// Read `[board] me` from `<state_dir>/config.toml`, checked against `profiles`. A missing
    /// file, table, or key is no name; a refused name keeps `you` and says why.
    pub fn load(state_dir: impl AsRef<Path>, profiles: &AgentProfiles) -> Self {
        ConfigDocument::read(state_dir).owner_name(profiles)
    }

    #[cfg(test)]
    fn parse(content: &str, profiles: &AgentProfiles) -> Self {
        ConfigDocument::parse(content).owner_name(profiles)
    }

    fn from_table(document: &toml_edit::Table, profiles: &AgentProfiles) -> Self {
        let refuse = |message: String| Self {
            name: None,
            error: Some(
                AgentLoadError::InvalidDocument {
                    message: format!("[board] {message}"),
                }
                .to_string(),
            ),
        };
        let Some(item) = document
            .get("board")
            .and_then(|board| board.as_table_like())
            .and_then(|board| board.get("me"))
        else {
            return Self::default();
        };
        let Some(value) = item.as_str() else {
            return refuse("me must be a string".into());
        };
        let name = match normalize_thread(value.trim()) {
            Ok(name) => name,
            Err(error) => {
                return refuse(format!(
                    "me {value:?}: {}",
                    thread_refusal_message(error).replacen("thread", "name", 1)
                ));
            }
        };
        if profiles.get(&name).is_some() {
            return refuse(format!("me {name:?} is an agent profile"));
        }
        Self {
            name: Some(name),
            error: None,
        }
    }
}

/// One named launch profile from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProfile {
    pub command: Vec<String>,
    pub prompt: Option<String>,
    /// Text added after the prompt, after `[dispatch]` and project `prompt_append`; never set
    /// together with `prompt`.
    pub prompt_append: Option<String>,
    pub env: BTreeMap<String, String>,
}

/// `[project."<path>"]` in `config.toml`: per-repository dispatch settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSettings {
    /// Who the launched agent hands review to, the `{on}` placeholder. `None` is you.
    pub review_on: Option<String>,
    /// Prompt template replacing `[dispatch] prompt` and the built-in default; never set
    /// together with `prompt_append`.
    pub prompt: Option<String>,
    /// Text added after the prompt, after `[dispatch] prompt_append` and before the
    /// profile's own `prompt_append`.
    pub prompt_append: Option<String>,
    /// Overrides `[dispatch] pull_request`.
    pub pull_request: Option<PullRequestMode>,
}

impl ProjectSettings {
    /// The `{on}` value: the configured name, or `you`.
    pub fn on(&self) -> &str {
        self.review_on.as_deref().unwrap_or(crate::domain::OWNER)
    }
}

impl AgentProfile {
    /// Whether rendering this profile with `project` and `dispatch` needs to know whether the
    /// repository has a Git remote. Only the built-in default prompt in [`PullRequestMode::Auto`]
    /// depends on that probe.
    pub fn needs_remote_probe(
        &self,
        project: Option<&ProjectSettings>,
        dispatch: Option<&DispatchSettings>,
    ) -> bool {
        let custom_prompt = self.prompt.is_some()
            || project.is_some_and(|project| project.prompt.is_some())
            || dispatch.is_some_and(|dispatch| dispatch.prompt.is_some());
        if custom_prompt {
            return false;
        }
        let mode = project
            .and_then(|project| project.pull_request)
            .or_else(|| dispatch.and_then(|dispatch| dispatch.pull_request))
            .unwrap_or_default();
        mode == PullRequestMode::Auto
    }

    /// Substitute this profile for one task, applying the project and `[dispatch]` layers.
    /// `remote` says whether the repository has a Git remote a pull request could go to.
    pub fn render(
        &self,
        context: &RenderContext<'_>,
        project: Option<&ProjectSettings>,
        dispatch: Option<&DispatchSettings>,
        remote: RepositoryRemote,
    ) -> RenderedLaunch {
        let on = project.map_or(crate::domain::OWNER, ProjectSettings::on);
        let mode = project
            .and_then(|project| project.pull_request)
            .or_else(|| dispatch.and_then(|dispatch| dispatch.pull_request))
            .unwrap_or_default();
        let default = match (mode, remote) {
            (PullRequestMode::Auto, RepositoryRemote::Present) => DEFAULT_PROMPT,
            (PullRequestMode::Off, _) | (PullRequestMode::Auto, RepositoryRemote::Absent) => {
                DEFAULT_PROMPT_COMMIT_ONLY
            }
        };
        let base = self
            .prompt
            .as_deref()
            .or_else(|| project.and_then(|project| project.prompt.as_deref()))
            .or_else(|| dispatch.and_then(|dispatch| dispatch.prompt.as_deref()))
            .unwrap_or(default);
        let template = [
            Some(base),
            dispatch.and_then(|dispatch| dispatch.prompt_append.as_deref()),
            project.and_then(|project| project.prompt_append.as_deref()),
            self.prompt_append.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim_end)
        .filter(|layer| !layer.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        self.render_with_prompt(&template, context, on)
    }

    /// Substitute this profile's `command` and `env` with an explicit prompt template and `{on}`
    /// value, ignoring `[agent]`, `[project]`, and `[dispatch]` prompt and `prompt_append`.
    pub fn render_with_prompt(
        &self,
        template: &str,
        context: &RenderContext<'_>,
        on: &str,
    ) -> RenderedLaunch {
        let prompt = render_template(template, context, on);
        let mut argv = self
            .command
            .iter()
            .map(|argument| render_template(argument, context, on))
            .collect::<Vec<_>>();
        argv.push(prompt);
        RenderedLaunch {
            argv,
            env: self.env.clone(),
        }
    }
}

/// Task and worktree values available to command and prompt templates.
#[derive(Debug, Clone, Copy)]
pub struct RenderContext<'a> {
    pub number: u64,
    pub title: &'a str,
    pub notes: &'a str,
    pub steps: &'a str,
    pub artifacts: &'a str,
    pub worktree: &'a str,
    pub branch: &'a str,
    pub base: &'a str,
}

impl<'a> RenderContext<'a> {
    fn replacements(&self, number: &'a str) -> [(&'static str, &'a str); 8] {
        [
            ("{number}", number),
            ("{title}", self.title),
            ("{notes}", self.notes),
            ("{steps}", self.steps),
            ("{artifacts}", self.artifacts),
            ("{worktree}", self.worktree),
            ("{branch}", self.branch),
            ("{base}", self.base),
        ]
    }
}

/// Fully substituted values ready for a launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedLaunch {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl RenderedLaunch {
    /// The launch as a POSIX `sh` script at `launcher`, for `/bin/sh "<launcher>"` in the pane.
    /// The pane's shell parses only that fixed line, never task text or `env` values, whatever
    /// shell it is. The script runs twice: first it asks the user's login shell (`$SHELL -l`)
    /// for the fixed command `/bin/sh "<launcher>" login`, so the agent gets the login
    /// environment; that second run deletes the script, exports the `env` values as shell
    /// assignments (never a program's arguments), and starts the argv. Every value is
    /// single-quoted for `/bin/sh` alone, where `'\''` is exact by POSIX. `launcher` must be
    /// literal inside double quotes in any shell ([`crate::dispatch::sh_launch_line`] checks).
    pub fn shell_script(&self, launcher: &str) -> String {
        format!("{}exec{}\n", self.shell_head(launcher), self.shell_argv())
    }

    /// [`Self::shell_script`] for a tool a person looks at, in a pane that closes with the script.
    /// One that failed, or only printed something, would be gone before anyone read it, so the
    /// pane then waits for `Enter`.
    pub fn shell_viewer_script(&self, launcher: &str) -> String {
        // A pager that was quit early ends its writer with SIGPIPE, which is 141.
        format!(
            "{}trap : INT\n\
             tsk_began=$(date +%s)\n\
             {}\n\
             tsk_status=$?\n\
             [ \"$tsk_status\" -eq 141 ] && tsk_status=0\n\
             if [ \"$tsk_status\" -ne 0 ] || [ $(($(date +%s) - tsk_began)) -lt 2 ]; then\n    \
             printf '\\n[tsk] the diff tool ended with status %s. Press Enter to close. ' \"$tsk_status\"\n    \
             read -r tsk_answer\n\
             fi\n\
             exit \"$tsk_status\"\n",
            self.shell_head(launcher),
            self.shell_argv().trim_start()
        )
    }

    fn shell_argv(&self) -> String {
        let quoted = self.argv.iter().map(|argument| shell_quote(argument));
        quoted.map(|argument| format!(" {argument}")).collect()
    }

    fn shell_head(&self, launcher: &str) -> String {
        let login = format!("/bin/sh \"{launcher}\" login");
        let mut script = format!(
            "# tsk dispatch launcher: runs once in your login shell, then deletes itself.\n\
             if [ \"${{1-}}\" != login ]; then\n    \
             exec \"${{SHELL:-/bin/sh}}\" -l -c {}\n\
             fi\n\
             rm -f -- \"$0\"\n",
            shell_quote(&login)
        );
        // Keys are POSIX names (`unix_env_refusal`); quoted anyway, a bad one stops `sh`.
        for (key, value) in &self.env {
            script.push_str(&format!(
                "export {}={}\n",
                shell_quote(key),
                shell_quote(value)
            ));
        }
        script
    }

    /// The same launch as a Windows PowerShell 5.1 script, for `powershell -File`. Every value
    /// is embedded base64-encoded UTF-8, so the script is plain ASCII and no task text is ever
    /// parsed as PowerShell. The script deletes itself before it starts the agent.
    ///
    /// Windows PowerShell passes arguments to programs (and to the `.ps1` shims npm installs,
    /// which forward them to `node.exe`) without escaping embedded double quotes. Each argument
    /// is pre-escaped for the program's command-line parser so it arrives verbatim. A script
    /// that reads `$args` itself sees that escaping: whether a script forwards to a program
    /// cannot be known from outside it, so the supported script is a forwarding shim.
    ///
    /// A `.cmd` or `.bat` file would hand the arguments to cmd.exe, which no escaping makes
    /// safe for task text, so the program resolves only to an executable or a PowerShell
    /// script; a name that finds nothing else refuses in the pane and starts nothing.
    pub fn powershell_script(&self) -> String {
        let mut script = self.powershell_head(None);
        script.push_str("& $TskCommand @TskArguments\nexit $LASTEXITCODE\n");
        script
    }

    /// [`Self::powershell_script`] for a tool a person looks at, run in `cwd`: the pane's own
    /// shell never is there, where it would keep the directory from being removed. `waits` is for
    /// a pane that closes with the script, as in [`Self::shell_viewer_script`].
    pub fn powershell_viewer_script(&self, cwd: &Path, waits: bool) -> String {
        let mut script = self.powershell_head(Some(cwd));
        script.push_str(
            "$TskWatch = [Diagnostics.Stopwatch]::StartNew()\n\
             & $TskCommand @TskArguments\n\
             $TskStatus = [int]$LASTEXITCODE\n",
        );
        if waits {
            script.push_str(
                "if ($TskStatus -ne 0 -or $TskWatch.ElapsedMilliseconds -lt 2000) {\n    \
                 $null = Read-Host \"`n[tsk] the diff tool ended with status $TskStatus. Press Enter to close\"\n\
                 }\n",
            );
        }
        script.push_str("exit $TskStatus\n");
        script
    }

    /// Everything before the program runs: `$TskCommand` and `$TskArguments` are set.
    fn powershell_head(&self, cwd: Option<&Path>) -> String {
        let text = |value: &str| format!("(TskText '{}')", base64_text(value));
        let mut script = String::from(POWERSHELL_PRELUDE);
        if let Some(cwd) = cwd {
            let cwd = text(&cwd.to_string_lossy());
            script.push_str(&format!("Set-Location -LiteralPath {cwd}\n"));
        }
        for (key, value) in &self.env {
            script.push_str(&format!(
                "[Environment]::SetEnvironmentVariable({}, {}, 'Process')\n",
                text(key),
                text(value)
            ));
        }
        let (program, arguments) = self.argv.split_first().expect("argv has a program");
        script.push_str(&format!("$TskCommand = TskProgram {}\n", text(program)));
        script.push_str("$TskArguments = @(\n");
        for argument in arguments {
            script.push_str(&format!("    (TskArgument {})\n", text(argument)));
        }
        script.push_str(")\n");
        script
    }
}

/// Why a Unix launch refuses this profile's `env`: a key `sh` cannot export, which is any
/// key that is not a POSIX name (`[A-Za-z_][A-Za-z0-9_]*`). `None` when every key is one.
pub fn unix_env_refusal(env: &BTreeMap<String, String>) -> Option<String> {
    let posix_name = |key: &str| {
        key.chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && key
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
    };
    env.keys().find(|key| !posix_name(key)).map(|key| {
        format!(
            "env key {key:?} is not a variable name: use letters, digits, and _, not starting \
             with a digit"
        )
    })
}

/// The fixed head of every PowerShell launcher. `TskArgument` escapes one argument the way
/// the Microsoft C runtime parses a command line: backslashes before a quote double and the
/// quote is escaped; trailing backslashes double when PowerShell will wrap the argument in
/// quotes (it does so for any argument containing whitespace); an empty argument becomes `""`,
/// which PowerShell would otherwise drop.
const POWERSHELL_PRELUDE: &str = r#"# tsk dispatch launcher: runs once, then deletes itself.
$ErrorActionPreference = 'Stop'
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
function TskText([string]$Value) {
    [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Value))
}
function TskArgument([string]$Value) {
    if ($Value.Length -eq 0) { return '""' }
    $Value = [regex]::Replace($Value, '(\\*)"', '$1$1\"')
    if ($Value -match '\s') { $Value = [regex]::Replace($Value, '(\\+)$', '$1$1') }
    $Value
}
function TskProgram([string]$Name) {
    $Found = @(Get-Command -Name $Name -All -CommandType Application, ExternalScript -ErrorAction SilentlyContinue)
    $Safe = @($Found | Where-Object { $_.Path -notmatch '\.(cmd|bat)$' })
    if ($Safe.Count -gt 0) { return $Safe[0] }
    if ($Found.Count -gt 0) {
        [Console]::Error.WriteLine("tsk: not starting ${Name}: it resolves only to the batch file $($Found[0].Path), and cmd.exe would run task text as commands. Point the profile at the agent's .exe or .ps1.")
    } else {
        [Console]::Error.WriteLine("tsk: not starting ${Name}: no program or PowerShell script has that name.")
    }
    exit 1
}
"#;

/// The batch file `program` resolves to when `TskProgram` would find only batch files for it,
/// so dispatch can refuse before it creates anything. It searches like `Get-Command`: the
/// `;`-separated `path`, the name as given and under each `pathext` extension and `.ps1`, or
/// an absolute path itself. `None` when it finds an executable or a PowerShell script, when
/// it finds nothing, or when the name is relative to a directory only the pane knows: the
/// launcher still refuses those.
pub fn batch_only_program(
    program: &str,
    path: Option<&std::ffi::OsStr>,
    pathext: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let pathext = pathext
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let mut names = vec![program.to_string()];
    names.extend(
        pathext
            .split(';')
            .chain([".ps1"])
            .filter(|extension| !extension.is_empty())
            .map(|extension| format!("{program}{extension}")),
    );
    let directories: Vec<PathBuf> = if program.contains(['\\', '/']) {
        if !Path::new(program).is_absolute() {
            return None;
        }
        vec![PathBuf::new()]
    } else {
        path.map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default()
            .split(';')
            .map(|directory| directory.trim().trim_matches('"'))
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from)
            .collect()
    };
    let found: Vec<PathBuf> = directories
        .iter()
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .filter(|candidate| candidate.is_file())
        .collect();
    let batch = |candidate: &PathBuf| {
        candidate
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
            })
    };
    match found.first() {
        Some(first) if found.iter().all(batch) => Some(first.clone()),
        _ => None,
    }
}

/// The executable `program` names on Unix: searched on `path`, or taken from `cwd` when it holds
/// a `/`. `None` when there is none.
pub fn find_unix_program(
    program: &str,
    path: Option<&std::ffi::OsStr>,
    cwd: &Path,
) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(cwd.join(program)).filter(|file| is_executable(file));
    }
    std::env::split_paths(path?)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(program))
        .find(|file| is_executable(file))
}

fn is_executable(file: &Path) -> bool {
    let Ok(metadata) = fs::metadata(file) else {
        return false;
    };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    metadata.is_file() && runs
}

/// Why dispatch refuses a program that resolves only to `batch`: the launcher's own words.
pub fn batch_only_refusal(program: &str, batch: &Path) -> String {
    format!(
        "not starting {program}: it resolves only to the batch file {}, {BATCH_ONLY_ADVICE}",
        batch.display()
    )
}

/// The end of the refusal, shared with [`POWERSHELL_PRELUDE`] (pinned by a test).
const BATCH_ONLY_ADVICE: &str =
    "and cmd.exe would run task text as commands. Point the profile at the agent's .exe or .ps1.";

fn base64_text(value: &str) -> String {
    crate::text::base64_encode(value.as_bytes())
}

/// How `m` on the cleanup card and `--merge` merge a task's pull request: `[merge] method`
/// in `config.toml`. Without the setting, a merge commit, as GitHub's own default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeMethod {
    #[default]
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    /// The setting's value, and the `gh pr merge` flag without its dashes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }

    /// Read `[merge] method` from `<state_dir>/config.toml`. A missing file or table is the
    /// default; only the `[merge]` table is validated, so a broken profile never blocks it.
    pub fn load(state_dir: impl AsRef<Path>) -> Result<Self, AgentLoadError> {
        ConfigDocument::read(state_dir).merge_method()
    }

    #[cfg(test)]
    fn parse(content: &str) -> Result<Self, AgentLoadError> {
        ConfigDocument::parse(content).merge_method()
    }

    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let invalid = |message: String| AgentLoadError::InvalidDocument {
            message: format!("[merge] {message}"),
        };
        let Some(merge) = document.get("merge") else {
            return Ok(Self::default());
        };
        let table = merge
            .as_table_like()
            .ok_or_else(|| invalid("must be a table".into()))?;
        if let Some(key) = table
            .iter()
            .map(|(key, _)| key)
            .find(|key| *key != "method")
        {
            return Err(invalid(format!("unknown key {key:?}")));
        }
        match table.get("method").map(|item| item.as_str()) {
            None => Ok(Self::default()),
            Some(Some("merge")) => Ok(Self::Merge),
            Some(Some("squash")) => Ok(Self::Squash),
            Some(Some("rebase")) => Ok(Self::Rebase),
            Some(Some(other)) => Err(invalid(format!(
                "method {other:?} is not merge, squash, or rebase"
            ))),
            Some(None) => Err(invalid("method must be a string".into())),
        }
    }
}

/// `{agent_pane}` in `[diff] command`: the one placeholder that may have no value.
const AGENT_PANE: &str = "{agent_pane}";
const BASE_COMMIT: &str = "{base_commit}";

/// The diff tool a task's worktree opens in: `[diff]` in `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffSettings {
    /// The program and its arguments, with placeholders. Empty when none is configured.
    pub command: Vec<String>,
}

impl DiffSettings {
    /// Read `[diff]` from `<state_dir>/config.toml`. Only that table is validated.
    pub fn load(state_dir: impl AsRef<Path>) -> Result<Self, AgentLoadError> {
        ConfigDocument::read(state_dir).diff_settings()
    }

    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let Some(item) = document.get("diff") else {
            return Ok(Self::default());
        };
        let table = checked_table("[diff]", item, &["command"])?;
        let refuse = || {
            refused_table(
                "[diff]",
                "command must be a non-empty list of strings that starts with the program",
            )
        };
        let command = table
            .get("command")
            .and_then(|item| item.as_array())
            .ok_or_else(refuse)?
            .iter()
            .map(|value| value.as_str().map(str::to_string).ok_or_else(refuse))
            .collect::<Result<Vec<_>, _>>()?;
        match command.first() {
            Some(program) if !program.trim().is_empty() && !program.contains('{') => {
                Ok(Self { command })
            }
            _ => Err(refuse()),
        }
    }

    pub fn uses_base_commit(&self) -> bool {
        self.command.iter().any(|part| part.contains(BASE_COMMIT))
    }

    pub fn uses_base(&self) -> bool {
        self.command.iter().any(|part| part.contains("{base}"))
    }

    pub fn uses_agent_pane(&self) -> bool {
        self.command.iter().any(|part| part.contains(AGENT_PANE))
    }

    /// The argv for one task. Without an `agent_pane`, an argument that names it is left out,
    /// and so is the option right before it when the placeholder is an argument of its own.
    pub fn render(
        &self,
        context: &RenderContext<'_>,
        base_commit: &str,
        agent_pane: Option<&str>,
    ) -> Vec<String> {
        let number = context.number.to_string();
        let mut replacements = context.replacements(&number).to_vec();
        replacements.push((BASE_COMMIT, base_commit));
        replacements.push((AGENT_PANE, agent_pane.unwrap_or_default()));
        let mut argv = Vec::with_capacity(self.command.len());
        let mut last_is_option = false;
        for part in &self.command {
            if agent_pane.is_none() && part.contains(AGENT_PANE) {
                if part == AGENT_PANE && last_is_option {
                    argv.pop();
                }
                last_is_option = false;
                continue;
            }
            last_is_option = part.starts_with('-')
                && !part.contains('=')
                && !matches!(part.as_str(), "-" | "--");
            argv.push(substitute(part, &replacements));
        }
        argv
    }
}

/// The board's starting group, sort, and message lines: `[board]` in `config.toml`. A fresh
/// board opens with these; changes made in the session are never written back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardDefaults {
    /// The desk (`group`, `sort`).
    pub group: GroupBy,
    pub sort: SortBy,
    /// Every project board (`project_group`, `project_sort`).
    pub project_group: GroupBy,
    pub project_sort: SortBy,
    /// `messages = "hidden"`: board rows start without their `└─` message lines.
    pub messages_hidden: bool,
}

impl BoardDefaults {
    /// Read `[board]` from `<state_dir>/config.toml`. A missing file, table, or key is the
    /// default (ungrouped, recent); only the `[board]` table is validated, so a broken
    /// profile never blocks it.
    pub fn load(state_dir: impl AsRef<Path>) -> Result<Self, AgentLoadError> {
        ConfigDocument::read(state_dir).board_defaults()
    }

    #[cfg(test)]
    fn parse(content: &str) -> Result<Self, AgentLoadError> {
        ConfigDocument::parse(content).board_defaults()
    }

    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let invalid = |message: String| AgentLoadError::InvalidDocument {
            message: format!("[board] {message}"),
        };
        let mut defaults = Self::default();
        let Some(board) = document.get("board") else {
            return Ok(defaults);
        };
        let table = board
            .as_table_like()
            .ok_or_else(|| invalid("must be a table".into()))?;
        // A project board never groups or sorts by project: every row shares it.
        let desk_groups = GroupBy::ALL.to_vec();
        let project_groups: Vec<GroupBy> = GroupBy::ALL
            .into_iter()
            .filter(|group| *group != GroupBy::Project)
            .collect();
        let desk_sorts = SortBy::ALL.to_vec();
        let project_sorts: Vec<SortBy> = SortBy::ALL
            .into_iter()
            .filter(|sort| *sort != SortBy::Project)
            .collect();
        for (key, item) in table.iter() {
            // `me` is read on its own ([`OwnerName`]), so a bad name never resets the layout.
            if key == "me" {
                continue;
            }
            if !matches!(
                key,
                "group" | "sort" | "project_group" | "project_sort" | "messages"
            ) {
                return Err(invalid(format!("unknown key {key:?}")));
            }
            let words = |choices: &[&str]| -> String {
                match choices {
                    [] => String::new(),
                    [only] => (*only).to_string(),
                    [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
                }
            };
            let value = item
                .as_str()
                .ok_or_else(|| invalid(format!("{key} must be a string")))?;
            let pick_group = |choices: &[GroupBy]| {
                choices
                    .iter()
                    .copied()
                    .find(|group| group.word() == value)
                    .ok_or_else(|| {
                        let names: Vec<&str> = choices.iter().map(|group| group.word()).collect();
                        invalid(format!("{key} {value:?} is not {}", words(&names)))
                    })
            };
            let pick_sort = |choices: &[SortBy]| {
                choices
                    .iter()
                    .copied()
                    .find(|sort| sort.word() == value)
                    .ok_or_else(|| {
                        let names: Vec<&str> = choices.iter().map(|sort| sort.word()).collect();
                        invalid(format!("{key} {value:?} is not {}", words(&names)))
                    })
            };
            match key {
                "messages" => {
                    defaults.messages_hidden = match value {
                        "shown" => false,
                        "hidden" => true,
                        _ => {
                            return Err(invalid(format!(
                                "messages {value:?} is not shown or hidden"
                            )))
                        }
                    }
                }
                "group" => defaults.group = pick_group(&desk_groups)?,
                "sort" => defaults.sort = pick_sort(&desk_sorts)?,
                "project_group" => defaults.project_group = pick_group(&project_groups)?,
                _ => defaults.project_sort = pick_sort(&project_sorts)?,
            }
        }
        Ok(defaults)
    }
}

/// Which `config.toml` setting (or the default) chose a task's worktree root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeSource {
    #[default]
    Default,
    Dispatch,
    Project,
}

const PROMPT_AND_APPEND_CONFLICT: &str =
    "set prompt or prompt_append, not both: prompt replaces the default, prompt_append adds to it";

/// `[dispatch]` settings and per-project `worktrees` overrides from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchSettings {
    /// The global worktree root, `~` expanded and absolute. `None`: `<state dir>/worktrees`.
    pub worktrees: Option<PathBuf>,
    /// Prompt template replacing the built-in default; never set together with `prompt_append`.
    pub prompt: Option<String>,
    /// Text added after the prompt, before project and profile `prompt_append`.
    pub prompt_append: Option<String>,
    /// Whether the default prompt asks for a pull request, unless the project says otherwise.
    pub pull_request: Option<PullRequestMode>,
    /// Every `[project."<path>"]` entry in file order, keeping `None` when it omits
    /// `worktrees`, so the first matching table wins without falling through to a shadowed one.
    project_worktrees: Vec<(String, Option<PathBuf>)>,
}

impl DispatchSettings {
    /// Read `[dispatch]` and per-project `worktrees` from `<state_dir>/config.toml`. A missing
    /// file, table, or key is the default; a broken profile never blocks it.
    pub fn load(state_dir: impl AsRef<Path>) -> Result<Self, AgentLoadError> {
        ConfigDocument::read(state_dir).dispatch_settings()
    }

    #[cfg(test)]
    fn parse(content: &str) -> Result<Self, AgentLoadError> {
        ConfigDocument::parse(content).dispatch_settings()
    }

    /// The configured worktree root for `project` and which table supplied it.
    pub fn worktrees_for(&self, project: &Path) -> (Option<&Path>, WorktreeSource) {
        let project = project.to_string_lossy();
        // Stop at the first matching project table even when it omits `worktrees`, matching
        // `AgentProfiles::project`: never fall through to a shadowed entry.
        if let Some((_, worktrees)) = self.project_worktrees.iter().find(|(key, _)| {
            crate::scope::paths_equivalent(&crate::scope::expand_home(key), &project)
        }) {
            if let Some(path) = worktrees.as_deref() {
                return (Some(path), WorktreeSource::Project);
            }
        }
        if let Some(path) = self.worktrees.as_deref() {
            return (Some(path), WorktreeSource::Dispatch);
        }
        (None, WorktreeSource::Default)
    }

    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let invalid = |message: String| AgentLoadError::InvalidDocument {
            message: format!("[dispatch] {message}"),
        };
        let (worktrees, prompt, prompt_append, pull_request) = match document.get("dispatch") {
            None => (None, None, None, None),
            Some(dispatch) => {
                let table = dispatch
                    .as_table_like()
                    .ok_or_else(|| invalid("must be a table".into()))?;
                if let Some(key) = table.iter().map(|(key, _)| key).find(|key| {
                    !matches!(
                        *key,
                        "worktrees" | "prompt" | "prompt_append" | "pull_request"
                    )
                }) {
                    return Err(invalid(format!("unknown key {key:?}")));
                }
                let worktrees = table
                    .get("worktrees")
                    .map(|item| parse_worktrees(item, |message| invalid(message.to_string())))
                    .transpose()?;
                let string = |key: &str| {
                    table
                        .get(key)
                        .map(|item| {
                            item.as_str()
                                .map(str::to_string)
                                .ok_or_else(|| invalid(format!("{key} must be a string")))
                        })
                        .transpose()
                };
                let prompt = string("prompt")?;
                let prompt_append = string("prompt_append")?;
                if prompt.is_some() && prompt_append.is_some() {
                    return Err(invalid(PROMPT_AND_APPEND_CONFLICT.into()));
                }
                let pull_request = string("pull_request")?
                    .map(|value| PullRequestMode::parse(&value).map_err(invalid))
                    .transpose()?;
                (worktrees, prompt, prompt_append, pull_request)
            }
        };
        let mut project_worktrees = Vec::new();
        // If `[project]` or an entry is not a table, let `AgentProfiles` report that error.
        if let Some(projects) = document
            .get("project")
            .and_then(|item| item.as_table_like())
        {
            for (path, item) in projects.iter() {
                let Some(table) = item.as_table_like() else {
                    continue;
                };
                let worktrees = table
                    .get("worktrees")
                    .map(|worktrees_item| {
                        parse_worktrees(worktrees_item, |message| AgentLoadError::InvalidDocument {
                            message: format!("project {path:?}: {message}"),
                        })
                    })
                    .transpose()?;
                project_worktrees.push((path.to_string(), worktrees));
            }
        }
        Ok(Self {
            worktrees,
            prompt,
            prompt_append,
            pull_request,
            project_worktrees,
        })
    }
}

fn parse_worktrees(
    item: &toml_edit::Item,
    refuse: impl FnOnce(&str) -> AgentLoadError,
) -> Result<PathBuf, AgentLoadError> {
    let Some(raw) = item.as_str() else {
        return Err(refuse("worktrees must be a string"));
    };
    let expanded = PathBuf::from(crate::scope::expand_home(raw.trim()));
    if !expanded.is_absolute() {
        return Err(refuse(&format!(
            "worktrees {raw:?} must be an absolute path or start with ~"
        )));
    }
    Ok(expanded)
}

/// The keys of `[serve]`. A backup pushes no value under any other key there
/// ([`crate::backup::sanitized_config`]).
pub(crate) const SERVE_KEYS: &[&str] = &["allowed_roots"];

/// `[serve]` in `config.toml`: what this machine lets a remote board do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeSettings {
    /// Directories a remote board may work in, `~` expanded and absolute. Empty allows none.
    pub allowed_roots: Vec<PathBuf>,
}

impl ServeSettings {
    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let Some(item) = document.get("serve") else {
            return Ok(Self::default());
        };
        let label = "[serve]";
        let table = checked_table(label, item, SERVE_KEYS)?;
        let Some(roots) = table.get("allowed_roots") else {
            return Ok(Self::default());
        };
        let refuse = || {
            refused_table(
                label,
                "allowed_roots must be a list of absolute paths, or paths starting with ~",
            )
        };
        let allowed_roots = roots
            .as_array()
            .ok_or_else(refuse)?
            .iter()
            .map(|root| {
                let root = root.as_str().ok_or_else(refuse)?;
                let root = PathBuf::from(crate::scope::expand_home(root.trim()));
                root.is_absolute().then_some(root).ok_or_else(refuse)
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { allowed_roots })
    }
}

/// The keys of `[runner]`.
pub(crate) const RUNNER_KEYS: &[&str] = &["enabled", "confirm"];

/// `[runner]` in `config.toml`: whether this machine runs agents for the board it joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerSettings {
    pub enabled: bool,
    /// Ask whoever sits here before each launch, prompt, cleanup and merge.
    pub confirm: bool,
}

impl Default for RunnerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            confirm: true,
        }
    }
}

impl RunnerSettings {
    fn from_table(document: &toml_edit::Table) -> Result<Self, AgentLoadError> {
        let Some(item) = document.get("runner") else {
            return Ok(Self::default());
        };
        let label = "[runner]";
        let table = checked_table(label, item, RUNNER_KEYS)?;
        let flag = |key: &str, default: bool| match table.get(key) {
            None => Ok(default),
            Some(item) => item
                .as_bool()
                .ok_or_else(|| refused_table(label, format!("{key} must be true or false"))),
        };
        let default = Self::default();
        Ok(Self {
            enabled: flag("enabled", default.enabled)?,
            confirm: flag("confirm", default.confirm)?,
        })
    }
}

/// A refusal naming the table. It never quotes a value: one may hold a credential.
fn refused_table(label: &str, message: impl fmt::Display) -> AgentLoadError {
    AgentLoadError::InvalidDocument {
        message: format!("{label} {message}"),
    }
}

/// `item` as a table holding only `keys`.
fn checked_table<'a>(
    label: &str,
    item: &'a toml_edit::Item,
    keys: &[&str],
) -> Result<&'a dyn TableLike, AgentLoadError> {
    let table = item
        .as_table_like()
        .ok_or_else(|| refused_table(label, "must be a table"))?;
    match table.iter().find(|(key, _)| !keys.contains(key)) {
        Some((key, _)) => Err(refused_table(label, format!("unknown key {key:?}"))),
        None => Ok(table),
    }
}

/// Typed failures from reading or validating `config.toml`.
#[derive(Debug)]
pub enum AgentLoadError {
    Io { path: PathBuf, source: io::Error },
    MalformedToml { source: Box<toml_edit::TomlError> },
    InvalidDocument { message: String },
    InvalidName { name: String, message: String },
    InvalidProfile { name: String, message: String },
}

impl fmt::Display for AgentLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(formatter, "could not read {}: {source}", path.display())
            }
            Self::MalformedToml { source } => {
                write!(formatter, "config.toml is malformed: {source}")
            }
            Self::InvalidDocument { message } => write!(formatter, "config.toml: {message}"),
            Self::InvalidName { name, message } => {
                write!(
                    formatter,
                    "config.toml: invalid agent name {name:?}: {message}"
                )
            }
            Self::InvalidProfile { name, message } => {
                write!(formatter, "config.toml: agent {name:?}: {message}")
            }
        }
    }
}

impl Error for AgentLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::MalformedToml { source } => Some(source.as_ref()),
            Self::InvalidDocument { .. }
            | Self::InvalidName { .. }
            | Self::InvalidProfile { .. } => None,
        }
    }
}

fn validate_name(name: &str) -> Result<(), AgentLoadError> {
    match normalize_thread(name) {
        Ok(normalized) if normalized == name => Ok(()),
        Ok(normalized) => Err(AgentLoadError::InvalidName {
            name: name.into(),
            message: format!("name must already be normalized as {normalized:?}"),
        }),
        Err(error) => Err(AgentLoadError::InvalidName {
            name: name.into(),
            message: thread_refusal_message(error).replacen("thread", "agent name", 1),
        }),
    }
}

fn invalid_profile(name: &str, message: impl Into<String>) -> AgentLoadError {
    AgentLoadError::InvalidProfile {
        name: name.into(),
        message: message.into(),
    }
}

fn parse_profile(name: &str, table: &dyn TableLike) -> Result<AgentProfile, AgentLoadError> {
    if let Some(key) = table
        .iter()
        .map(|(key, _)| key)
        .find(|key| !matches!(*key, "command" | "prompt" | "prompt_append" | "env"))
    {
        return Err(invalid_profile(name, format!("unknown key {key:?}")));
    }

    let command = table
        .get("command")
        .and_then(|item| item.as_array())
        .filter(|array| !array.is_empty())
        .ok_or_else(|| invalid_profile(name, "needs a non-empty command array"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid_profile(name, "command entries must be strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let prompt = table
        .get("prompt")
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid_profile(name, "prompt must be a string"))
        })
        .transpose()?;

    let prompt_append = table
        .get("prompt_append")
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid_profile(name, "prompt_append must be a string"))
        })
        .transpose()?;
    if prompt.is_some() && prompt_append.is_some() {
        return Err(invalid_profile(name, PROMPT_AND_APPEND_CONFLICT));
    }

    let env = match table.get("env") {
        None => BTreeMap::new(),
        Some(item) => item
            .as_table_like()
            .ok_or_else(|| invalid_profile(name, "env must be a string table"))?
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .map(|value| (key.to_string(), value.to_string()))
                    .ok_or_else(|| invalid_profile(name, "env values must be strings"))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?,
    };

    Ok(AgentProfile {
        command,
        prompt,
        prompt_append,
        env,
    })
}

fn parse_projects(
    item: &toml_edit::Item,
) -> Result<Vec<(String, ProjectSettings)>, AgentLoadError> {
    let invalid = |message: String| AgentLoadError::InvalidDocument { message };
    let projects = item
        .as_table_like()
        .ok_or_else(|| invalid("expected [project.\"<path>\"] tables".into()))?;
    projects
        .iter()
        .map(|(path, item)| {
            let refuse = |message: &str| invalid(format!("project {path:?}: {message}"));
            let table = item
                .as_table_like()
                .ok_or_else(|| refuse("must be a [project.\"<path>\"] table"))?;
            // `worktrees` is validated by `DispatchSettings` so a bad value keeps profiles usable.
            if let Some(key) = table.iter().map(|(key, _)| key).find(|key| {
                !matches!(
                    *key,
                    "review_on" | "prompt" | "prompt_append" | "pull_request" | "worktrees"
                )
            }) {
                return Err(refuse(&format!("unknown key {key:?}")));
            }
            let string = |key: &str| {
                table
                    .get(key)
                    .map(|item| {
                        item.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| refuse(&format!("{key} must be a string")))
                    })
                    .transpose()
            };
            let review_on = string("review_on")?
                .map(|value| parse_review_on(&value).map_err(|message| refuse(&message)))
                .transpose()?
                .flatten();
            let prompt = string("prompt")?;
            let prompt_append = string("prompt_append")?;
            if prompt.is_some() && prompt_append.is_some() {
                return Err(refuse(PROMPT_AND_APPEND_CONFLICT));
            }
            let pull_request = string("pull_request")?
                .map(|value| PullRequestMode::parse(&value).map_err(|message| refuse(&message)))
                .transpose()?;
            Ok((
                path.to_string(),
                ProjectSettings {
                    review_on,
                    prompt,
                    prompt_append,
                    pull_request,
                },
            ))
        })
        .collect()
}

/// `review_on` by the `--on` name rule: empty, `you`, or `me` is you (`None`); anything else
/// must be a valid name, kept normalized.
fn parse_review_on(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    let name = value.strip_prefix('@').unwrap_or(value);
    if name.is_empty()
        || name.eq_ignore_ascii_case(crate::domain::OWNER)
        || name.eq_ignore_ascii_case("me")
    {
        return Ok(None);
    }
    normalize_thread(name).map(Some).map_err(|error| {
        format!(
            "review_on {value:?}: {}",
            thread_refusal_message(error).replacen("thread", "name", 1)
        )
    })
}

fn render_template(template: &str, context: &RenderContext<'_>, on: &str) -> String {
    let number = context.number.to_string();
    let mut replacements = context.replacements(&number).to_vec();
    replacements.push(("{on}", on));
    substitute(template, &replacements)
}

/// Replace each placeholder of `template` once: a value is never read for placeholders.
fn substitute(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut remaining = template;
    while !remaining.is_empty() {
        if let Some((placeholder, value)) = replacements
            .iter()
            .find(|(placeholder, _)| remaining.starts_with(placeholder))
        {
            rendered.push_str(value);
            remaining = &remaining[placeholder.len()..];
        } else {
            let character = remaining.chars().next().expect("remaining is not empty");
            rendered.push(character);
            remaining = &remaining[character.len_utf8()..];
        }
    }
    rendered
}

/// One `/bin/sh` single-quoted word. NUL is dropped: no program argument or variable can
/// carry it.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\0', "").replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "tsk-agents-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, content: &str) {
            fs::write(self.0.join("config.toml"), content).expect("write config.toml");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn one_read_serves_every_setting_and_a_rewrite_is_read_again() {
        let dir = TempDir::new("config-cache");
        dir.write("[board]\nme = \"sam\"\ngroup = \"thread\"\n\n[merge]\nmethod = \"squash\"\n");
        let before = config_reads();
        with_config_cache(|| {
            let profiles = AgentProfiles::load(dir.path()).expect("profiles");
            assert_eq!(
                OwnerName::load(dir.path(), &profiles).name.as_deref(),
                Some("sam")
            );
            assert_eq!(
                BoardDefaults::load(dir.path()).unwrap().group,
                GroupBy::Thread
            );
            assert_eq!(MergeMethod::load(dir.path()).unwrap(), MergeMethod::Squash);
            assert_eq!(config_reads() - before, 1, "one read for every setting");

            // A replace, as every writer does it: a new file under the same name.
            let staged = dir.path().join("config.toml.new");
            fs::write(&staged, "[merge]\nmethod = \"rebase\"\n").expect("stage");
            fs::rename(&staged, dir.path().join("config.toml")).expect("replace");
            assert_eq!(MergeMethod::load(dir.path()).unwrap(), MergeMethod::Rebase);
            assert_eq!(config_reads() - before, 2, "a changed file is read again");
        });
        MergeMethod::load(dir.path()).unwrap();
        assert_eq!(
            config_reads() - before,
            3,
            "outside the scope every load reads"
        );
    }

    #[test]
    fn a_bad_table_leaves_the_other_settings_readable() {
        let config = ConfigDocument::parse(
            "[board]\nme = \"sam\"\n\n[merge]\nmethod = \"fast\"\n\n[agent.pi]\ncommand = [\"pi\"]\n",
        );
        assert!(config.merge_method().is_err());
        let profiles = config.agent_profiles().expect("profiles unaffected");
        assert_eq!(profiles.names().collect::<Vec<_>>(), ["pi"]);
        assert_eq!(config.owner_name(&profiles).name.as_deref(), Some("sam"));
        assert_eq!(config.board_defaults().unwrap(), BoardDefaults::default());

        let malformed = ConfigDocument::parse("[board\n");
        assert!(matches!(
            malformed.agent_profiles(),
            Err(AgentLoadError::MalformedToml { .. })
        ));
        assert_eq!(
            malformed.owner_name(&AgentProfiles::default()),
            OwnerName::default()
        );
    }

    #[test]
    fn seeding_an_existing_file_writes_nothing_to_the_state_dir() {
        let dir = TempDir::new("seed-existing");
        dir.write("");
        let before = fs::metadata(dir.path().join("config.toml"))
            .expect("metadata")
            .modified()
            .expect("mtime");

        assert!(!seed_on_open(dir.path()).expect("seed"));

        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["config.toml".to_string()], "{names:?}");
        let after = fs::metadata(dir.path().join("config.toml"))
            .expect("metadata")
            .modified()
            .expect("mtime");
        assert_eq!(before, after);
        assert_eq!(
            fs::read_to_string(dir.path().join("config.toml")).expect("read"),
            ""
        );
    }

    fn context<'a>() -> RenderContext<'a> {
        RenderContext {
            number: 101,
            title: "Load profiles",
            notes: "First line\nSecond line",
            steps: "[ ] parse\n[x] validate",
            artifacts: "- PR #42: https://example.com/pull/42\n- /tmp/shot.png",
            worktree: "/tmp/tsk-t101",
            branch: "tsk/t101-load-profiles",
            base: "dispatch",
        }
    }

    #[test]
    fn base_placeholder_uses_the_target_branch() {
        let profiles = AgentProfiles::parse("[agent.builder]\ncommand = [\"echo\", \"{base}\"]\nprompt = \"Open the PR into {base}\"\n").unwrap();
        let rendered = profiles.get("builder").unwrap().render(
            &context(),
            None,
            None,
            RepositoryRemote::Present,
        );
        assert_eq!(
            rendered.argv,
            vec!["echo", "dispatch", "Open the PR into dispatch"]
        );
    }

    #[test]
    fn missing_file_loads_an_empty_profile_set() {
        let dir = TempDir::new("missing");
        let profiles = AgentProfiles::load(dir.path()).expect("missing file is valid");
        assert!(profiles.is_empty());
    }

    #[test]
    fn valid_file_loads_multiple_profiles() {
        let dir = TempDir::new("multiple");
        dir.write(
            r#"
[agent.implementer]
command = ["pi", "--model", "anthropic/claude"]
prompt = "Work on T{number}: {title}"

[agent.reviewer]
command = ["claude", "--print"]
"#,
        );

        let profiles = AgentProfiles::load(dir.path()).expect("valid profiles");
        assert_eq!(profiles.names().count(), 2);
        assert_eq!(
            profiles.get("implementer").expect("implementer").command,
            ["pi", "--model", "anthropic/claude"]
        );
        assert_eq!(
            profiles
                .get("implementer")
                .expect("implementer")
                .prompt
                .as_deref(),
            Some("Work on T{number}: {title}")
        );
        assert_eq!(
            profiles.get("reviewer").expect("reviewer").command,
            ["claude", "--print"]
        );
    }

    #[test]
    fn malformed_toml_is_a_typed_load_error_with_a_human_message() {
        let dir = TempDir::new("malformed");
        dir.write("[agent.implementer\ncommand = [\"pi\"]");

        let error = AgentProfiles::load(dir.path()).expect_err("malformed file refused");
        assert!(matches!(error, AgentLoadError::MalformedToml { .. }));
        assert!(error.to_string().contains("config.toml"));
    }

    #[test]
    fn unknown_top_level_settings_are_ignored_beside_profiles() {
        let dir = TempDir::new("unknown-top-level");
        dir.write(
            r#"
theme = "future"

[board]
wide = true

[agent.implementer]
command = ["pi"]
"#,
        );

        let profiles = AgentProfiles::load(dir.path()).expect("unknown settings ignored");
        assert_eq!(profiles.names().collect::<Vec<_>>(), vec!["implementer"]);

        dir.write("[board]\nwide = true\n");
        let profiles = AgentProfiles::load(dir.path()).expect("settings without profiles");
        assert!(profiles.is_empty());
    }

    #[test]
    fn merge_method_defaults_to_merge_and_reads_each_value() {
        let dir = TempDir::new("merge-method");
        assert_eq!(MergeMethod::load(dir.path()).unwrap(), MergeMethod::Merge);
        dir.write("[agent.x]\ncommand = [\"x\"]\n");
        assert_eq!(MergeMethod::load(dir.path()).unwrap(), MergeMethod::Merge);
        for (value, method) in [
            ("merge", MergeMethod::Merge),
            ("squash", MergeMethod::Squash),
            ("rebase", MergeMethod::Rebase),
        ] {
            dir.write(&format!("[merge]\nmethod = \"{value}\"\n"));
            assert_eq!(MergeMethod::load(dir.path()).unwrap(), method);
            assert_eq!(method.name(), value);
        }
        // A broken profile never blocks the merge setting, and the reverse.
        dir.write("[merge]\nmethod = \"squash\"\n[agent.x]\nprompt = 1\n");
        assert_eq!(MergeMethod::load(dir.path()).unwrap(), MergeMethod::Squash);
        dir.write("[merge]\nmethod = \"fast-forward\"\n[agent.x]\ncommand = [\"x\"]\n");
        assert_eq!(AgentProfiles::load(dir.path()).unwrap().names().count(), 1);
    }

    #[test]
    fn an_unknown_merge_method_or_key_is_a_clear_config_error() {
        let dir = TempDir::new("merge-method-bad");
        for (content, needle) in [
            (
                "[merge]\nmethod = \"fast-forward\"\n",
                "method \"fast-forward\" is not merge, squash, or rebase",
            ),
            ("[merge]\nmethod = 1\n", "method must be a string"),
            ("[merge]\nmetod = \"squash\"\n", "unknown key \"metod\""),
            ("merge = \"squash\"\n", "[merge] must be a table"),
        ] {
            dir.write(content);
            let error = MergeMethod::load(dir.path()).expect_err(content);
            assert!(
                error.to_string().starts_with("config.toml: [merge]"),
                "{error}"
            );
            assert!(error.to_string().contains(needle), "{error}");
        }
    }

    #[test]
    fn diff_settings_read_one_command_and_refuse_anything_else() {
        let dir = TempDir::new("diff");
        assert!(DiffSettings::load(dir.path()).unwrap().command.is_empty());
        // A broken profile never blocks it.
        dir.write("[diff]\ncommand = [\"leaf\", \"diff\"]\n[agent.x]\nprompt = 1\n");
        assert_eq!(
            DiffSettings::load(dir.path()).unwrap().command,
            ["leaf", "diff"]
        );
        for (content, needle) in [
            ("diff = 1\n", "must be a table"),
            ("[diff]\ntool = [\"x\"]\n", "unknown key \"tool\""),
            ("[diff]\n", "command must be"),
            ("[diff]\ncommand = \"leaf\"\n", "command must be"),
            ("[diff]\ncommand = []\n", "command must be"),
            ("[diff]\ncommand = [\"x\", 1]\n", "command must be"),
            ("[diff]\ncommand = [\"{title}\"]\n", "command must be"),
        ] {
            dir.write(content);
            let error = DiffSettings::load(dir.path()).expect_err(content);
            assert!(
                error.to_string().starts_with("config.toml: [diff] "),
                "{error}"
            );
            assert!(error.to_string().contains(needle), "{error}");
        }
    }

    #[test]
    fn a_diff_command_leaves_out_an_agent_it_does_not_have() {
        let context = RenderContext {
            number: 12,
            title: "{agent_pane} {base_commit}",
            notes: "",
            steps: "",
            artifacts: "",
            worktree: "/w",
            branch: "tsk/t12",
            base: "main",
        };
        let render = |command: &[&str], pane| {
            let command = command.iter().map(|part| part.to_string()).collect();
            DiffSettings { command }.render(&context, "abc", pane)
        };
        let command = [
            "x",
            "{base_commit}...-",
            "{title}",
            "--to={agent_pane}",
            "z",
        ];
        // A value is never read for placeholders.
        assert_eq!(
            render(&command, Some("p1")),
            ["x", "abc...-", "{agent_pane} {base_commit}", "--to=p1", "z"]
        );
        assert_eq!(
            render(&command, None),
            ["x", "abc...-", "{agent_pane} {base_commit}", "z"]
        );
        let apart = ["x", "--wrap", "--to", "{agent_pane}", "z"];
        assert_eq!(
            render(&apart, Some("p1")),
            ["x", "--wrap", "--to", "p1", "z"]
        );
        assert_eq!(render(&apart, None), ["x", "--wrap", "z"]);
        assert_eq!(render(&["x", "a", "{agent_pane}"], None), ["x", "a"]);
        for plain in ["--", "-"] {
            assert_eq!(render(&["x", plain, "{agent_pane}"], None), ["x", plain]);
        }
    }

    /// A tool that failed or only printed something waits for a key. One that was used does not.
    #[cfg(unix)]
    #[test]
    fn a_viewer_waits_only_when_its_output_would_be_lost() {
        use std::io::Write;
        use std::process::Stdio;
        let dir = TempDir::new("viewer");
        let run = |program: &str| {
            let launcher = dir.path().join("viewer.sh");
            let argv = ["/bin/sh", "-c", program].map(str::to_string).to_vec();
            let rendered = RenderedLaunch {
                argv,
                env: BTreeMap::new(),
            };
            let script = rendered.shell_viewer_script(&launcher.to_string_lossy());
            fs::write(&launcher, script).expect("script");
            let mut child = Command::new("/bin/sh")
                .arg(&launcher)
                .arg("login")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("run");
            let _ = child.stdin.take().expect("stdin").write_all(b"\n");
            let output = child.wait_with_output().expect("wait");
            assert!(!launcher.exists(), "it deletes itself");
            let text = String::from_utf8(output.stdout).expect("text");
            (text.contains("Press Enter"), output.status.code())
        };
        assert_eq!(run("echo short"), (true, Some(0)));
        assert_eq!(run("sleep 2.1; exit 3"), (true, Some(3)));
        assert_eq!(run("sleep 2.1"), (false, Some(0)));
        // The pager was quit.
        assert_eq!(run("sleep 2.1; kill -s PIPE $$"), (false, Some(0)));
    }

    #[test]
    fn a_powershell_viewer_goes_to_the_worktree_by_itself() {
        let rendered = RenderedLaunch {
            argv: vec!["leaf".into(), "diff".into()],
            env: BTreeMap::new(),
        };
        let cwd = Path::new(r"C:\Users\it's me\w");
        let script = rendered.powershell_viewer_script(cwd, false);
        let encoded = base64_text(&cwd.to_string_lossy());
        assert!(script.contains(&format!("Set-Location -LiteralPath (TskText '{encoded}')")));
        assert!(!script.contains("Read-Host") && !script.contains("it's me"));
        assert!(rendered
            .powershell_viewer_script(cwd, true)
            .contains("Read-Host"));
        assert!(!rendered.powershell_script().contains("Set-Location"));
    }

    #[test]
    fn starter_diff_example_parses_once_uncommented() {
        let uncommented = STARTER_CONFIG
            .replace("# [diff]", "[diff]")
            .replace("# command = [\"git\"", "command = [\"git\"");
        let settings = ConfigDocument::parse(&uncommented)
            .diff_settings()
            .expect("starter parses");
        assert_eq!(settings.command, ["git", "diff", "{base_commit}"]);
    }

    #[test]
    fn board_defaults_read_each_key_and_default_to_ungrouped_recent() {
        let dir = TempDir::new("board-defaults");
        assert_eq!(
            BoardDefaults::load(dir.path()).unwrap(),
            BoardDefaults::default()
        );
        dir.write("[agent.x]\ncommand = [\"x\"]\n");
        assert_eq!(
            BoardDefaults::load(dir.path()).unwrap(),
            BoardDefaults::default()
        );
        dir.write(
            "[board]\ngroup = \"assignee\"\nsort = \"title\"\n\
             project_group = \"thread\"\nproject_sort = \"assignee\"\n",
        );
        assert_eq!(
            BoardDefaults::load(dir.path()).unwrap(),
            BoardDefaults {
                group: GroupBy::Assignee,
                sort: SortBy::Title,
                project_group: GroupBy::Thread,
                project_sort: SortBy::Assignee,
                messages_hidden: false,
            }
        );
        for group in GroupBy::ALL {
            dir.write(&format!("[board]\ngroup = \"{}\"\n", group.word()));
            assert_eq!(BoardDefaults::load(dir.path()).unwrap().group, group);
        }
        for sort in SortBy::ALL {
            dir.write(&format!("[board]\nsort = \"{}\"\n", sort.word()));
            assert_eq!(BoardDefaults::load(dir.path()).unwrap().sort, sort);
        }
        for (word, hidden) in [("shown", false), ("hidden", true)] {
            dir.write(&format!("[board]\nmessages = \"{word}\"\n"));
            assert_eq!(
                BoardDefaults::load(dir.path()).unwrap().messages_hidden,
                hidden
            );
        }
        // A broken profile never blocks the board defaults, and the reverse.
        dir.write("[board]\ngroup = \"thread\"\n[agent.x]\nprompt = 1\n");
        assert_eq!(
            BoardDefaults::load(dir.path()).unwrap().group,
            GroupBy::Thread
        );
        dir.write("[board]\ngroup = \"status\"\n[agent.x]\ncommand = [\"x\"]\n");
        assert_eq!(AgentProfiles::load(dir.path()).unwrap().names().count(), 1);
    }

    #[test]
    fn an_unknown_board_key_or_value_is_a_clear_config_error() {
        let dir = TempDir::new("board-defaults-bad");
        for (content, needle) in [
            (
                "[board]\ngroup = \"status\"\n",
                "group \"status\" is not none, project, thread, or assignee",
            ),
            (
                "[board]\nsort = \"age\"\n",
                "sort \"age\" is not recent, project, thread, title, assignee, or due",
            ),
            (
                "[board]\nproject_group = \"project\"\n",
                "project_group \"project\" is not none, thread, or assignee",
            ),
            (
                "[board]\nproject_sort = \"project\"\n",
                "project_sort \"project\" is not recent, thread, title, assignee, or due",
            ),
            (
                "[board]\nmessages = \"off\"\n",
                "messages \"off\" is not shown or hidden",
            ),
            ("[board]\ngroup = 1\n", "group must be a string"),
            ("[board]\nwide = true\n", "unknown key \"wide\""),
            ("board = \"project\"\n", "[board] must be a table"),
        ] {
            dir.write(content);
            let error = BoardDefaults::load(dir.path()).expect_err(content);
            assert!(
                error.to_string().starts_with("config.toml: [board]"),
                "{error}"
            );
            assert!(error.to_string().contains(needle), "{error}");
        }
    }

    /// `[board] me` is read on its own: a valid name shows for you, a bad one or a profile's
    /// name keeps `you` and says why, and none of it touches the layout defaults.
    #[test]
    fn board_me_names_you_unless_it_is_bad_or_a_profile() {
        let profiles = AgentProfiles::parse("[agent.pi]\ncommand = [\"pi\"]\n").expect("profiles");
        let read = |content: &str| OwnerName::parse(content, &profiles);
        assert_eq!(read(""), OwnerName::default());
        assert_eq!(
            read("[board]\nme = \"Saeed\"\n"),
            OwnerName {
                name: Some("saeed".into()),
                error: None
            }
        );
        for (content, needle) in [
            ("[board]\nme = \"pi\"\n", "me \"pi\" is an agent profile"),
            ("[board]\nme = \"sam smith\"\n", "use letters, numbers"),
            ("[board]\nme = 7\n", "me must be a string"),
        ] {
            let owner = read(content);
            assert_eq!(owner.name, None, "{content}");
            let error = owner.error.expect("refused");
            assert!(error.starts_with("config.toml: [board] "), "{error}");
            assert!(error.contains(needle), "{error}");
        }
        assert_eq!(
            BoardDefaults::parse("[board]\nme = \"pi\"\ngroup = \"thread\"\n")
                .expect("me never breaks the layout")
                .group,
            GroupBy::Thread
        );
    }

    #[test]
    fn starter_merge_example_holds_the_default_once_uncommented() {
        let uncommented = STARTER_CONFIG
            .replace("# [merge]\n", "[merge]\n")
            .replace("# method = ", "method = ");
        assert!(uncommented.contains("[merge]\nmethod = "));
        assert_eq!(
            MergeMethod::parse(&uncommented).expect("example parses"),
            MergeMethod::default()
        );
    }

    #[test]
    fn dispatch_worktrees_defaults_expands_home_and_refuses_relative_paths() {
        let dir = TempDir::new("dispatch-worktrees");
        assert_eq!(DispatchSettings::load(dir.path()).unwrap().worktrees, None);
        dir.write("[dispatch]\n");
        assert_eq!(DispatchSettings::load(dir.path()).unwrap().worktrees, None);
        let absolute = if cfg!(windows) { r"C:\wt" } else { "/srv/wt" };
        dir.write(&format!("[dispatch]\nworktrees = '{absolute}'\n"));
        assert_eq!(
            DispatchSettings::load(dir.path()).unwrap().worktrees,
            Some(PathBuf::from(absolute))
        );
        let home = crate::scope::expand_home("~");
        if home != "~" {
            dir.write("[dispatch]\nworktrees = \"~/code/wt\"\n");
            assert_eq!(
                DispatchSettings::load(dir.path()).unwrap().worktrees,
                Some(PathBuf::from(home).join("code").join("wt"))
            );
        }
        // A broken profile never blocks the setting, and the reverse.
        dir.write(&format!(
            "[dispatch]\nworktrees = '{absolute}'\n[agent.x]\nprompt = 1\n"
        ));
        assert!(DispatchSettings::load(dir.path()).is_ok());
        dir.write("[dispatch]\nworktrees = 1\n[agent.x]\ncommand = [\"x\"]\n");
        assert_eq!(AgentProfiles::load(dir.path()).unwrap().names().count(), 1);
        for (content, needle) in [
            (
                "[dispatch]\nworktrees = \"code/wt\"\n",
                "worktrees \"code/wt\" must be an absolute path or start with ~",
            ),
            ("[dispatch]\nworktrees = 1\n", "worktrees must be a string"),
            ("[dispatch]\nroot = \"/x\"\n", "unknown key \"root\""),
            ("dispatch = 1\n", "must be a table"),
        ] {
            let error = DispatchSettings::parse(content).unwrap_err().to_string();
            assert!(error.starts_with("config.toml: [dispatch] "), "{error}");
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn starter_dispatch_example_parses_once_uncommented() {
        let uncommented = STARTER_CONFIG
            .replace("# [dispatch]\n", "[dispatch]\n")
            .replace("# worktrees = ", "worktrees = ");
        assert!(uncommented.contains("[dispatch]\nworktrees = "));
        if crate::scope::expand_home("~") != "~" {
            let settings = DispatchSettings::parse(&uncommented).expect("example parses");
            assert!(settings
                .worktrees
                .is_some_and(|path| path.ends_with(Path::new("code").join("worktrees"))));
        }
    }

    #[test]
    fn starter_board_example_parses_once_uncommented() {
        assert_eq!(
            BoardDefaults::parse(STARTER_CONFIG).expect("starter parses"),
            BoardDefaults::default()
        );
        let mut in_block = false;
        let uncommented = STARTER_CONFIG
            .lines()
            .map(|line| {
                in_block = line == "# [board]" || (in_block && !line.is_empty());
                if in_block {
                    line.strip_prefix("# ").unwrap_or(line)
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            BoardDefaults::parse(&uncommented).expect("uncommented example parses"),
            BoardDefaults::default(),
            "the example holds the defaults"
        );
        assert_eq!(
            OwnerName::parse(&uncommented, &AgentProfiles::default()).name,
            Some("sam".to_string())
        );
    }

    #[test]
    fn unknown_keys_inside_a_profile_still_refuse() {
        let dir = TempDir::new("unknown-profile-key");
        dir.write(
            "[board]\nwide = true\n\n[agent.implementer]\ncommand = [\"pi\"]\ncomand = [\"x\"]\n",
        );

        let error = AgentProfiles::load(dir.path()).expect_err("profile typo refused");
        assert!(matches!(
            error,
            AgentLoadError::InvalidProfile { ref name, .. } if name == "implementer"
        ));
        assert!(error.to_string().contains("config.toml"), "{error}");
        assert!(error.to_string().contains("comand"), "{error}");
    }

    #[test]
    fn a_non_table_agent_key_still_refuses() {
        let dir = TempDir::new("agent-scalar");
        dir.write("agent = \"pi\"\n");

        let error = AgentProfiles::load(dir.path()).expect_err("scalar agent refused");
        assert!(matches!(error, AgentLoadError::InvalidDocument { .. }));
    }

    #[test]
    fn profile_key_must_already_be_normalized() {
        let dir = TempDir::new("bad-key");
        dir.write(
            r#"
[agent.Implementer]
command = ["pi"]
"#,
        );

        let error = AgentProfiles::load(dir.path()).expect_err("mixed-case key refused");
        assert!(matches!(
            error,
            AgentLoadError::InvalidName { ref name, .. } if name == "Implementer"
        ));
        assert!(error.to_string().contains("Implementer"));
    }

    #[test]
    fn command_is_required_and_must_not_be_empty() {
        for (label, content) in [
            ("missing-command", "[agent.implementer]\nprompt = \"Go\"\n"),
            ("empty-command", "[agent.implementer]\ncommand = []\n"),
        ] {
            let dir = TempDir::new(label);
            dir.write(content);
            let error = AgentProfiles::load(dir.path()).expect_err("command refused");
            assert!(matches!(
                error,
                AgentLoadError::InvalidProfile { ref name, .. } if name == "implementer"
            ));
            assert!(error.to_string().contains("non-empty command"));
        }
    }

    #[test]
    fn rendering_substitutes_known_placeholders_including_multiline_text() {
        let profile = AgentProfile {
            command: vec![
                "runner".into(),
                "{number}".into(),
                "{title}".into(),
                "{notes}".into(),
                "{steps}".into(),
                "{artifacts}".into(),
                "{worktree}".into(),
                "{branch}".into(),
                "{prompt}".into(),
                "{unknown}".into(),
            ],
            prompt: Some("Task T{number}\n{notes}\n{steps}".into()),
            prompt_append: None,
            env: Default::default(),
        };

        let rendered = profile.render(&context(), None, None, RepositoryRemote::Present);
        assert_eq!(
            rendered.argv,
            [
                "runner",
                "101",
                "Load profiles",
                "First line\nSecond line",
                "[ ] parse\n[x] validate",
                "- PR #42: https://example.com/pull/42\n- /tmp/shot.png",
                "/tmp/tsk-t101",
                "tsk/t101-load-profiles",
                "{prompt}",
                "{unknown}",
                "Task T101\nFirst line\nSecond line\n[ ] parse\n[x] validate",
            ]
        );
    }

    #[test]
    fn rendering_appends_the_default_prompt_when_command_has_no_placeholders() {
        let profile = AgentProfile {
            command: vec!["fable".into()],
            prompt: None,
            prompt_append: None,
            env: Default::default(),
        };

        let rendered = profile.render(&context(), None, None, RepositoryRemote::Present);
        assert_eq!(
            rendered.argv,
            [
                "fable",
                render_template(DEFAULT_PROMPT, &context(), "you").as_str()
            ]
        );
    }

    #[test]
    fn rendering_appends_a_profile_prompt_instead_of_the_default() {
        let profile = AgentProfile {
            command: vec!["pi".into(), "--model".into(), "opus".into()],
            prompt: Some("Review T{number}: {title}".into()),
            prompt_append: None,
            env: Default::default(),
        };

        let rendered = profile.render(&context(), None, None, RepositoryRemote::Present);
        assert_eq!(
            rendered.argv,
            ["pi", "--model", "opus", "Review T101: Load profiles"]
        );
        assert!(!rendered.argv.last().expect("prompt").contains("tsk guide"));
    }

    #[test]
    fn rendering_uses_the_builtin_prompt_when_profile_omits_one() {
        let profile = AgentProfile {
            command: vec!["pi".into()],
            prompt: None,
            prompt_append: None,
            env: Default::default(),
        };

        let rendered = profile.render(&context(), None, None, RepositoryRemote::Present);
        assert_eq!(
            rendered.argv.last().expect("appended prompt"),
            "You were dispatched to T101 (Load profiles) in worktree /tmp/tsk-t101 on branch tsk/t101-load-profiles, based on dispatch. tsk sets its status on launch: do not start it yourself.

1. Read the task: `tsk list 101 --json --compact --include last-closed`. The notes are your brief. On a relaunch, start with `last_closed`, the record that closed last: its `replies`, or its `feedback` and failed `checks` when it was `sent_back`.
2. Follow the repo's agent instructions: read AGENTS.md or CLAUDE.md, unless it is already in your context.
3. Work only on tsk/t101-load-profiles. Tick steps as you finish them: `tsk steps 101 check <short_id>... --json`. Run the project's checks before saying you are done.
4. Push and open a pull request into dispatch, unless the lines after this list say otherwise. Never merge it.
5. Hand back: `tsk status 101 review --on you --done \"…\" --check \"…\" --json`, one short `--done`, one `--check` per thing to verify, `--next` for what comes after, `--artifact <url|/abs/path>` per link. When you need a decision, block it with your question: `tsk status 101 blocked --on you --why \"…\" --json`, adding `--needs` and one `--option` per choice. If your notes name someone else to hand it to, use that name instead of you. Then stop and wait.
6. `[tsk T101 unblocked] …` answers your block, and `[tsk T101 reply] …` is a reply. `[tsk T101 sent back] …` is review feedback, with any failed checks: address it, then set review again.
7. Never set the task to done; the person who reviews it does.

These commands are all you need; `tsk guide worker` has the rest. Exit 1 is a refusal: fix the cause it names. Exit 2 saved nothing: fix the command. Exit 3 is unsure: read the task before you retry."
        );
    }

    #[test]
    fn prompt_layers_follow_the_prompt_and_render_their_placeholders() {
        let profiles = AgentProfiles::parse(
            "[project.\"/repos/app\"]\nreview_on = \"@Coordinator\"\nprompt_append = \"Project: T{number} to {on}.\\n\"\n\
             [agent.plain]\ncommand = [\"pi\", \"{on}\"]\n\
             [agent.extra]\ncommand = [\"pi\"]\nprompt_append = \"Profile: {branch}.\"\n\
             [agent.own]\ncommand = [\"pi\"]\nprompt = \"Mine, for {on}.\"\n",
        )
        .expect("layers parse");
        let project = profiles.project(Path::new("/repos/app")).expect("project");
        assert_eq!(project.on(), "coordinator");
        let prompt = |name: &str, project| {
            profiles
                .get(name)
                .expect("profile")
                .render(&context(), project, None, RepositoryRemote::Present)
                .argv
                .pop()
                .expect("prompt")
        };
        let default = render_template(DEFAULT_PROMPT, &context(), "coordinator");
        assert!(default.contains("`tsk status 101 review --on coordinator --done"));

        assert_eq!(
            prompt("extra", Some(project)),
            format!(
                "{default}\n\nProject: T101 to coordinator.\n\nProfile: tsk/t101-load-profiles."
            )
        );
        assert_eq!(
            prompt("plain", Some(project)),
            format!("{default}\n\nProject: T101 to coordinator.")
        );
        assert_eq!(
            prompt("own", Some(project)),
            "Mine, for coordinator.\n\nProject: T101 to coordinator."
        );
        // Without project settings `{on}` is you, in the command too.
        let desk = profiles.get("plain").expect("plain").render(
            &context(),
            None,
            None,
            RepositoryRemote::Present,
        );
        assert_eq!(desk.argv[1], "you");
        assert_eq!(
            desk.argv[2],
            render_template(DEFAULT_PROMPT, &context(), "you")
        );
        assert!(desk.argv[2].contains("review --on you --done"));
        assert_eq!(
            prompt("extra", None),
            format!(
                "{}\n\nProfile: tsk/t101-load-profiles.",
                render_template(DEFAULT_PROMPT, &context(), "you")
            )
        );
    }

    #[test]
    fn the_default_prompt_asks_for_a_pull_request_only_where_one_is_wanted() {
        let prompt = |config: &str, remote: RepositoryRemote| {
            let config = format!("{config}[agent.pi]\ncommand = [\"pi\"]\n");
            let document = ConfigDocument::parse(&config);
            let profiles = document.agent_profiles().expect("profiles");
            let dispatch = document.dispatch_settings().expect("dispatch");
            let project = profiles.project(Path::new("/repos/app"));
            let profile = profiles.get("pi").expect("profile");
            let mut argv = profile
                .render(&context(), project, Some(&dispatch), remote)
                .argv;
            argv.pop().expect("prompt")
        };
        let needs_probe = |config: &str| {
            let config = format!("{config}[agent.pi]\ncommand = [\"pi\"]\n");
            let document = ConfigDocument::parse(&config);
            let profiles = document.agent_profiles().expect("profiles");
            let dispatch = document.dispatch_settings().expect("dispatch");
            let project = profiles.project(Path::new("/repos/app"));
            profiles
                .get("pi")
                .expect("profile")
                .needs_remote_probe(project, Some(&dispatch))
        };
        let project = |mode: &str| format!("[project.\"/repos/app\"]\npull_request = \"{mode}\"\n");
        let dispatch = |mode: &str| format!("[dispatch]\npull_request = \"{mode}\"\n");

        let asks = render_template(DEFAULT_PROMPT, &context(), "you");
        let commits = asks.replace(
            "4. Push and open a pull request into dispatch, unless",
            "4. Commit your work on tsk/t101-load-profiles. Do not push it or open a pull request, unless",
        );
        assert_ne!(asks, commits);

        for auto in [String::new(), dispatch("auto"), project("auto")] {
            assert!(needs_probe(&auto), "{auto}");
            assert_eq!(prompt(&auto, RepositoryRemote::Present), asks, "{auto}");
            assert_eq!(prompt(&auto, RepositoryRemote::Absent), commits, "{auto}");
        }
        for off in [dispatch("off"), project("off")] {
            assert!(!needs_probe(&off), "{off}");
            assert_eq!(prompt(&off, RepositoryRemote::Present), commits, "{off}");
        }
        // The project's own setting wins, both ways.
        assert!(needs_probe(&(dispatch("off") + &project("auto"))));
        assert_eq!(
            prompt(
                &(dispatch("off") + &project("auto")),
                RepositoryRemote::Present
            ),
            asks
        );
        assert!(!needs_probe(&(dispatch("auto") + &project("off"))));
        assert_eq!(
            prompt(
                &(dispatch("auto") + &project("off")),
                RepositoryRemote::Present
            ),
            commits
        );
        // A prompt of your own is sent as written and needs no remote probe.
        let own = "[dispatch]\npull_request = \"off\"\nprompt = \"Open a pull request.\"\n";
        assert!(!needs_probe(own));
        assert_eq!(
            prompt(own, RepositoryRemote::Absent),
            "Open a pull request."
        );
        assert!(!needs_probe("[dispatch]\nprompt = \"Custom.\"\n"));
        assert!(!needs_probe(
            "[project.\"/repos/app\"]\nprompt = \"Project custom.\"\n"
        ));
    }

    #[test]
    fn a_bad_pull_request_value_is_an_error_of_its_table() {
        for (value, says) in [
            ("\"never\"", "pull_request \"never\" is not auto or off"),
            ("false", "pull_request must be a string"),
        ] {
            let error = DispatchSettings::parse(&format!("[dispatch]\npull_request = {value}\n"))
                .expect_err("dispatch refuses");
            assert_eq!(error.to_string(), format!("config.toml: [dispatch] {says}"));
            let error =
                AgentProfiles::parse(&format!("[project.\"/a\"]\npull_request = {value}\n"))
                    .expect_err("project refuses");
            assert_eq!(
                error.to_string(),
                format!("config.toml: project \"/a\": {says}")
            );
        }
    }

    #[test]
    fn prompt_with_prompt_append_and_bad_project_settings_are_config_errors() {
        let error = |content: &str| {
            AgentProfiles::parse(content)
                .expect_err(content)
                .to_string()
        };
        assert!(
            error("[agent.both]\ncommand = [\"pi\"]\nprompt = \"a\"\nprompt_append = \"b\"\n")
                .contains("agent \"both\": set prompt or prompt_append, not both")
        );
        assert!(error("[agent.pi]\ncommand = [\"pi\"]\nprompt_append = 3\n")
            .contains("prompt_append must be a string"));
        assert_eq!(
            error("[project.\"/repos/app\"]\nreview = \"x\"\n"),
            "config.toml: project \"/repos/app\": unknown key \"review\""
        );
        assert!(
            error("[project.\"/repos/app\"]\nreview_on = \"two words\"\n")
                .starts_with("config.toml: project \"/repos/app\": review_on \"two words\": ")
        );
        assert!(error("[project.\"/repos/app\"]\nprompt_append = [\"x\"]\n")
            .contains("prompt_append must be a string"));
        assert!(error("project = 1\n").contains("[project."));
        // A bad project section refuses even with no profiles at all.
        assert!(AgentProfiles::parse("[project.\"/a\"]\nother = 1\n").is_err());

        for you in ["", "you", "ME", "@you"] {
            let content = format!("[project.\"/a\"]\nreview_on = \"{you}\"\n");
            let profiles = AgentProfiles::parse(&content).expect("parse");
            let project = profiles.project(Path::new("/a")).expect("project");
            assert_eq!((project.review_on.as_deref(), project.on()), (None, "you"));
        }
    }

    #[test]
    fn three_tier_prompt_precedence_and_append_order_with_placeholders() {
        let render = |config: &str, project_path: Option<&Path>| {
            let profiles = AgentProfiles::parse(config).expect("profiles");
            let dispatch = DispatchSettings::parse(config).expect("dispatch");
            let project = project_path.and_then(|path| profiles.project(path));
            profiles
                .get("pi")
                .expect("pi")
                .render(
                    &context(),
                    project,
                    Some(&dispatch),
                    RepositoryRemote::Present,
                )
                .argv
                .pop()
                .expect("prompt")
        };
        let app = Path::new("/repos/app");

        // 4. Built-in default base when nothing sets `prompt`.
        let default = render_template(DEFAULT_PROMPT, &context(), "you");
        assert_eq!(
            render("[agent.pi]\ncommand = [\"pi\"]\n", Some(app)),
            default
        );

        // 3. `[dispatch] prompt` replaces default; placeholders render.
        let dispatch_base = render(
            "[dispatch]\nprompt = \"Dispatch T{number} ({title}) on {branch} from {base} for {on}.\"\n\
             [project.\"/repos/app\"]\nreview_on = \"lead\"\n\
             [agent.pi]\ncommand = [\"pi\"]\n",
            Some(app),
        );
        assert_eq!(
            dispatch_base,
            "Dispatch T101 (Load profiles) on tsk/t101-load-profiles from dispatch for lead."
        );

        // 2. `[project] prompt` overrides `[dispatch] prompt`.
        let project_base = render(
            "[dispatch]\nprompt = \"Global base.\"\n\
             [project.\"/repos/app\"]\nreview_on = \"lead\"\nprompt = \"Project {worktree} for {on}: {notes} | {steps}\"\n\
             [agent.pi]\ncommand = [\"pi\"]\n",
            Some(app),
        );
        assert_eq!(
            project_base,
            "Project /tmp/tsk-t101 for lead: First line\nSecond line | [ ] parse\n[x] validate"
        );

        // 1. `[agent] prompt` overrides both `[project] prompt` and `[dispatch] prompt`.
        let profile_base = render(
            "[dispatch]\nprompt = \"Global base.\"\n\
             [project.\"/repos/app\"]\nprompt = \"Project base.\"\n\
             [agent.pi]\ncommand = [\"pi\"]\nprompt = \"Profile base.\"\n",
            Some(app),
        );
        assert_eq!(profile_base, "Profile base.");

        // Append order: `[dispatch]`, then `[project]`, then `[agent]`, after whichever base won.
        let stacked_default = render(
            "[dispatch]\nprompt_append = \"D: {base}\"\n\
             [project.\"/repos/app\"]\nreview_on = \"lead\"\nprompt_append = \"P: {on}\"\n\
             [agent.pi]\ncommand = [\"pi\"]\nprompt_append = \"A: T{number}\"\n",
            Some(app),
        );
        let default_lead = render_template(DEFAULT_PROMPT, &context(), "lead");
        assert_eq!(
            stacked_default,
            format!("{default_lead}\n\nD: dispatch\n\nP: lead\n\nA: T101")
        );

        // Cross-table mixing: `[dispatch] prompt` + `[project] prompt_append` + `[agent] prompt_append`.
        let cross_dispatch = render(
            "[dispatch]\nprompt = \"Global base.\"\n\
             [project.\"/repos/app\"]\nprompt_append = \"Project append.\"\n\
             [agent.pi]\ncommand = [\"pi\"]\nprompt_append = \"Profile append.\"\n",
            Some(app),
        );
        assert_eq!(
            cross_dispatch,
            "Global base.\n\nProject append.\n\nProfile append."
        );

        // Cross-table mixing: `[project] prompt` + `[dispatch] prompt_append` + `[agent] prompt_append`.
        let cross_project = render(
            "[dispatch]\nprompt_append = \"Global append.\"\n\
             [project.\"/repos/app\"]\nprompt = \"Project base.\"\n\
             [agent.pi]\ncommand = [\"pi\"]\nprompt_append = \"Profile append.\"\n",
            Some(app),
        );
        assert_eq!(
            cross_project,
            "Project base.\n\nGlobal append.\n\nProfile append."
        );

        // Blank/whitespace appends are omitted; desk tasks still use `[dispatch]` layers with `you`.
        let desk = render(
            "[dispatch]\nprompt = \"Global {on}.\"\n\
             [project.\"/repos/app\"]\nprompt = \"Ignored.\"\n\
             [agent.pi]\ncommand = [\"pi\"]\nprompt_append = \"   \"\n",
            None,
        );
        assert_eq!(desk, "Global you.");
        let desk_append = render(
            "[dispatch]\nprompt_append = \"Global append for {on}.\"\n\
             [project.\"/repos/app\"]\nprompt_append = \"Ignored.\"\n\
             [agent.pi]\ncommand = [\"pi\"]\n",
            None,
        );
        assert_eq!(desk_append, format!("{default}\n\nGlobal append for you."));
    }

    #[test]
    fn dispatch_and_project_prompt_conflicts_and_bad_values_refuse() {
        for (content, expected) in [
            (
                "[dispatch]\nprompt = \"a\"\nprompt_append = \"b\"\n",
                "config.toml: [dispatch] set prompt or prompt_append, not both: prompt replaces the default, prompt_append adds to it",
            ),
            (
                "[dispatch]\nprompt = 1\n",
                "config.toml: [dispatch] prompt must be a string",
            ),
            (
                "[dispatch]\nprompt_append = []\n",
                "config.toml: [dispatch] prompt_append must be a string",
            ),
        ] {
            assert_eq!(
                DispatchSettings::parse(content).unwrap_err().to_string(),
                expected,
                "{content}"
            );
        }
        for (content, expected) in [
            (
                "[project.\"/repos/app\"]\nprompt = \"a\"\nprompt_append = \"b\"\n",
                "config.toml: project \"/repos/app\": set prompt or prompt_append, not both: prompt replaces the default, prompt_append adds to it",
            ),
            (
                "[project.\"/repos/app\"]\nprompt = 2\n",
                "config.toml: project \"/repos/app\": prompt must be a string",
            ),
        ] {
            assert_eq!(
                AgentProfiles::parse(content).unwrap_err().to_string(),
                expected,
                "{content}"
            );
        }
    }

    #[test]
    fn project_worktrees_precedence_matching_and_error_isolation() {
        let dir = TempDir::new("project-worktrees");
        let repo = dir.path().join("app");
        let other = dir.path().join("other");
        let global_wt = dir.path().join("global-wt");
        let proj_wt = dir.path().join("proj-wt");
        let second_wt = dir.path().join("second-wt");
        fs::create_dir_all(&repo).expect("repo");
        fs::create_dir_all(&other).expect("other");

        // Works without any `[dispatch]` table.
        let only_project = format!(
            "[project.'{}']\nworktrees = '{}'\n",
            repo.display(),
            proj_wt.display()
        );
        let settings = DispatchSettings::parse(&only_project).expect("parses without [dispatch]");
        assert_eq!(
            settings.worktrees_for(&repo),
            (Some(proj_wt.as_path()), WorktreeSource::Project)
        );
        assert_eq!(
            settings.worktrees_for(&other),
            (None, WorktreeSource::Default)
        );

        // Precedence: project > dispatch > default; first matching project key wins (trailing slash).
        let layered = format!(
            "[dispatch]\nworktrees = '{}'\n\
             [project.'{}/']\nworktrees = '{}'\n\
             [project.'{}']\nworktrees = '{}'\n",
            global_wt.display(),
            repo.display(),
            proj_wt.display(),
            repo.display(),
            second_wt.display(),
        );
        let settings = DispatchSettings::parse(&layered).expect("layered");
        assert_eq!(
            settings.worktrees_for(&repo),
            (Some(proj_wt.as_path()), WorktreeSource::Project)
        );
        assert_eq!(
            settings.worktrees_for(&other),
            (Some(global_wt.as_path()), WorktreeSource::Dispatch)
        );

        #[cfg(unix)]
        {
            let link = dir.path().join("app-link");
            std::os::unix::fs::symlink(&repo, &link).expect("symlink");
            assert_eq!(
                settings.worktrees_for(&link),
                (Some(proj_wt.as_path()), WorktreeSource::Project)
            );
        }

        let home = crate::scope::expand_home("~");
        if home != "~" {
            let tilde = "[project.\"~/tsk-wt-test-proj\"]\nworktrees = \"~/tsk-wt-test-root\"\n";
            let settings = DispatchSettings::parse(tilde).expect("tilde");
            let expected = Path::new(&home).join("tsk-wt-test-root");
            assert_eq!(
                settings.worktrees_for(&Path::new(&home).join("tsk-wt-test-proj")),
                (Some(expected.as_path()), WorktreeSource::Project)
            );
        }

        // Error isolation: bad `[project] worktrees` fails `DispatchSettings`, NOT `AgentProfiles`.
        for (value, needle) in [
            ("123", "worktrees must be a string"),
            (
                "\"rel/path\"",
                "worktrees \"rel/path\" must be an absolute path or start with ~",
            ),
        ] {
            let content = format!(
                "[project.\"/repos/app\"]\nworktrees = {value}\n[agent.claude]\ncommand = [\"claude\"]\n"
            );
            let profiles = AgentProfiles::parse(&content)
                .expect("bad project worktrees must not break AgentProfiles::load");
            assert_eq!(profiles.names().collect::<Vec<_>>(), ["claude"]);
            let error = DispatchSettings::parse(&content).unwrap_err().to_string();
            assert_eq!(
                error,
                format!("config.toml: project \"/repos/app\": {needle}")
            );
        }

        // Non-table `[project]` or entry lets `AgentProfiles` report the error without panicking.
        assert!(DispatchSettings::parse("project = 1\n").is_ok());
        assert!(AgentProfiles::parse("project = 1\n").is_err());
        assert!(DispatchSettings::parse("[project]\n\"/repos/app\" = 1\n").is_ok());
        assert!(AgentProfiles::parse("[project]\n\"/repos/app\" = 1\n").is_err());
    }

    #[test]
    fn shadowed_project_table_does_not_supply_worktrees_when_first_match_omits_it() {
        let dir = TempDir::new("shadowed-project-worktrees");
        let repo = dir.path().join("app");
        let global_wt = dir.path().join("global-wt");
        let shadowed_wt = dir.path().join("shadowed-wt");
        fs::create_dir_all(&repo).expect("repo");

        // Trailing-slash spelling matches first and omits `worktrees`; the later entry must stay shadowed.
        let with_dispatch = format!(
            "[dispatch]\nworktrees = '{}'\n\
             [project.'{}/']\nreview_on = \"lead\"\n\
             [project.'{}']\nworktrees = '{}'\n",
            global_wt.display(),
            repo.display(),
            repo.display(),
            shadowed_wt.display(),
        );
        let settings = DispatchSettings::parse(&with_dispatch).expect("with dispatch");
        assert_eq!(
            settings.worktrees_for(&repo),
            (Some(global_wt.as_path()), WorktreeSource::Dispatch)
        );

        let without_dispatch = format!(
            "[project.'{}/']\nprompt = \"Custom.\"\n\
             [project.'{}']\nworktrees = '{}'\n",
            repo.display(),
            repo.display(),
            shadowed_wt.display(),
        );
        let settings = DispatchSettings::parse(&without_dispatch).expect("without dispatch");
        assert_eq!(
            settings.worktrees_for(&repo),
            (None, WorktreeSource::Default)
        );

        let home = crate::scope::expand_home("~");
        if home != "~" {
            let aliased = format!(
                "[project.'~/tsk-shadow-test-proj']\nreview_on = \"lead\"\n\
                 [project.'{}']\nworktrees = '{}'\n",
                Path::new(&home).join("tsk-shadow-test-proj").display(),
                shadowed_wt.display(),
            );
            let settings = DispatchSettings::parse(&aliased).expect("aliased");
            assert_eq!(
                settings.worktrees_for(&Path::new(&home).join("tsk-shadow-test-proj")),
                (None, WorktreeSource::Default)
            );
        }
    }

    #[test]
    fn project_keys_expand_home_and_match_symlinked_or_slashed_spellings() {
        let dir = TempDir::new("project-match");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).expect("repo");
        let settings = |key: &str| {
            let content = format!(
                "[project.'{key}']\nreview_on = \"lead\"\n[project.'/elsewhere']\nreview_on = \"other\"\n"
            );
            AgentProfiles::parse(&content).expect("parse")
        };
        let found = |profiles: &AgentProfiles, path: &Path| {
            profiles
                .project(path)
                .map(|project| project.on().to_string())
        };

        let slashed = settings(&format!("{}/", repo.display()));
        assert_eq!(found(&slashed, &repo).as_deref(), Some("lead"));
        assert_eq!(found(&slashed, &dir.path().join("other")), None);

        let home = crate::scope::expand_home("~");
        if home != "~" {
            let key = "~/tsk-project-key-test";
            assert_eq!(
                found(
                    &settings(key),
                    &Path::new(&home).join("tsk-project-key-test")
                )
                .as_deref(),
                Some("lead")
            );
        }

        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&repo, &link).expect("symlink");
            assert_eq!(
                found(&settings(&link.to_string_lossy()), &repo).as_deref(),
                Some("lead")
            );
            assert_eq!(
                found(&settings(&repo.to_string_lossy()), &link).as_deref(),
                Some("lead")
            );
        }
    }

    /// Run a Unix launcher the way a pane does: `pane -c '<typed line>'`, with `SHELL` set to
    /// `login`. A fake agent in `login-bin` records its arguments and whether `TSK_TEST_KEY`
    /// arrived; `bare` names it without its directory, for the login shell's PATH to find.
    #[cfg(unix)]
    fn run_unix_launcher(
        dir: &TempDir,
        pane: &str,
        login: &str,
        title: &str,
        bare: bool,
    ) -> (Vec<String>, String) {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.path().join("login-bin");
        fs::create_dir_all(&bin).expect("login bin");
        let agent = bin.join("tsk-test-agent");
        fs::write(
            &agent,
            "#!/bin/sh\nfor argument; do printf '%s\\0' \"$argument\"; done > \"$TSK_TEST_OUT\"\n\
             printf '%s' \"${TSK_TEST_KEY+set}\" > \"$TSK_TEST_OUT.env\"\n",
        )
        .expect("agent");
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("chmod");
        let profile = AgentProfile {
            command: vec![
                match bare {
                    true => "tsk-test-agent".into(),
                    false => agent.to_string_lossy().into_owned(),
                },
                "{title}".into(),
            ],
            prompt: Some("Do T{number}: {title}".into()),
            prompt_append: None,
            env: [("TSK_TEST_KEY".to_string(), "secret value".to_string())].into(),
        };
        let rendered = profile.render(
            &RenderContext { title, ..context() },
            None,
            None,
            RepositoryRemote::Present,
        );
        let launchers = dir.path().join("launchers");
        fs::create_dir_all(&launchers).expect("launchers");
        let launcher = launchers.join("dispatch-w1.sh");
        let launcher_text = launcher.to_string_lossy().into_owned();
        fs::write(&launcher, rendered.shell_script(&launcher_text)).expect("launcher");
        let out = dir.path().join("out");
        let _ = fs::remove_file(&out);
        let status = Command::new(pane)
            .arg("-c")
            .arg(format!("/bin/sh \"{launcher_text}\""))
            .current_dir(dir.path())
            .env("SHELL", login)
            .env("HOME", dir.path())
            .env("ZDOTDIR", dir.path())
            .env("TSK_TEST_OUT", &out)
            .env_remove("TSK_TEST_KEY")
            .status()
            .expect("run pane shell");
        assert!(status.success(), "{pane} / {login}: {status}");
        assert!(!launcher.exists(), "the launcher deletes itself");
        let received = fs::read(&out).expect("agent ran");
        let arguments = String::from_utf8(received)
            .expect("utf-8")
            .split_terminator('\0')
            .map(str::to_string)
            .collect();
        let env = fs::read_to_string(dir.path().join("out.env")).expect("env mark");
        (arguments, env)
    }

    #[cfg(unix)]
    const HOSTILE_TITLES: &[&str] = &[
        "Don't; touch pwned",
        "x\\'; touch pwned; echo '",
        "\\'(touch pwned)\\'",
        "$(touch pwned) and `touch pwned` and ${HOME}",
        "say \"hi\"; touch pwned",
        "two\nlines; touch pwned",
        "del\u{7f}\u{7f}\u{7f}\u{7f}touch pwned",
        "ctrl \u{15}\u{3}\u{1b}[A touch pwned",
    ];

    /// Every POSIX shell on the machine, as the pane and as the login shell: task text and
    /// `env` values reach the agent byte for byte and nothing in them runs.
    #[cfg(unix)]
    #[test]
    fn a_unix_launcher_hands_hostile_titles_to_the_agent_verbatim_under_every_shell() {
        let shells: Vec<&str> = [
            "/bin/sh",
            "/bin/bash",
            "/bin/dash",
            "/bin/zsh",
            "/usr/bin/zsh",
            "/opt/homebrew/bin/zsh",
        ]
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
        assert!(shells.len() >= 2, "{shells:?}");
        for shell in shells {
            for title in HOSTILE_TITLES {
                let dir = TempDir::new("launch");
                let (arguments, env) = run_unix_launcher(&dir, shell, shell, title, false);
                assert_eq!(
                    arguments,
                    [title.to_string(), format!("Do T101: {title}")],
                    "{shell}"
                );
                assert_eq!(env, "set", "{shell}: the env value arrives");
                assert!(!dir.path().join("pwned").exists(), "{shell}: {title:?}");
            }
        }
    }

    /// The login shell, whatever it is (fish, nushell…), is handed only a fixed command
    /// naming the launcher: it never parses task text or `env` values. A recording shell
    /// stands in for one that is not POSIX; only its PATH finds the agent, by bare name.
    #[cfg(unix)]
    #[test]
    fn the_login_shell_parses_only_a_fixed_command_without_task_text() {
        use std::os::unix::fs::PermissionsExt;
        for title in HOSTILE_TITLES {
            let dir = TempDir::new("login");
            let login = dir.path().join("login-shell");
            fs::write(
                &login,
                format!(
                    "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$TSK_TEST_OUT.login\"\n\
                     [ \"$1\" = -l ] && [ \"$2\" = -c ] || exit 9\n\
                     PATH='{}/login-bin':\"$PATH\"\nexport PATH\nexec /bin/sh -c \"$3\"\n",
                    dir.path().display()
                ),
            )
            .expect("login shell");
            fs::set_permissions(&login, fs::Permissions::from_mode(0o755)).expect("chmod");
            let (arguments, env) =
                run_unix_launcher(&dir, "/bin/sh", &login.to_string_lossy(), title, true);
            assert_eq!(arguments[0], *title);
            assert_eq!(env, "set");
            let recorded = fs::read_to_string(dir.path().join("out.login")).expect("recorded");
            let launcher = dir.path().join("launchers").join("dispatch-w1.sh");
            assert_eq!(
                recorded,
                format!("-l\0-c\0/bin/sh \"{}\" login\0", launcher.display())
            );
        }
    }

    #[test]
    fn a_unix_launcher_keeps_env_values_and_task_text_off_its_typed_line() {
        let profile = AgentProfile {
            command: vec!["agent".into()],
            prompt: Some("{title}".into()),
            prompt_append: None,
            env: [("API_TOKEN".to_string(), "it's secret".to_string())].into(),
        };
        let rendered = profile.render(&context(), None, None, RepositoryRemote::Present);
        let script = rendered.shell_script("/state/launchers/dispatch-w1.sh");
        let (login, rest) = script.split_once("\nrm -f").expect("login stage");
        assert!(
            !login.contains("secret") && !login.contains("Load profiles"),
            "{login}"
        );
        assert!(
            login.contains("-l -c '/bin/sh \"/state/launchers/dispatch-w1.sh\" login'"),
            "{login}"
        );
        // The value is a shell assignment, never an argument of env(1) or any program.
        assert!(
            rest.ends_with(
                "\nexport 'API_TOKEN'='it'\\''s secret'\nexec 'agent' 'Load profiles'\n"
            ),
            "{rest}"
        );
        assert!(!script.contains("env "), "{script}");
        assert_eq!(
            rendered.argv,
            ["agent", "Load profiles"],
            "no env in the argv"
        );
    }

    #[test]
    fn a_unix_launch_refuses_an_env_key_sh_cannot_export() {
        let env = |key: &str| BTreeMap::from([(key.to_string(), "v".to_string())]);
        for good in ["API_TOKEN", "_x", "a1"] {
            assert_eq!(unix_env_refusal(&env(good)), None, "{good}");
        }
        for bad in ["1A", "A-B", "A B", "ProgramFiles(x86)", "", "K='x"] {
            let refusal = unix_env_refusal(&env(bad)).expect(bad);
            assert!(
                refusal.starts_with(&format!("env key {bad:?} is not a variable name")),
                "{refusal}"
            );
        }
    }

    /// Like `TskProgram`: only a name whose every match is a batch file is batch-only, in
    /// `PATH` order; an executable or `.ps1` anywhere, or no match at all, is left to the pane.
    #[test]
    fn batch_only_program_finds_a_name_that_resolves_only_to_batch_files() {
        let first = TempDir::new("batch-first");
        let second = TempDir::new("batch-second");
        let touch = |dir: &TempDir, name: &str| {
            fs::write(dir.path().join(name), "").expect("touch");
            dir.path().join(name)
        };
        let path = std::ffi::OsString::from(format!(
            "{};\"{}\"",
            first.path().display(),
            second.path().display()
        ));
        let pathext = std::ffi::OsString::from(".exe;.bat;.cmd");
        let resolve = |program: &str| batch_only_program(program, Some(&path), Some(&pathext));

        let cmd = touch(&first, "agent.cmd");
        touch(&second, "agent.bat");
        assert_eq!(resolve("agent"), Some(cmd.clone()));
        assert_eq!(resolve("agent.cmd"), Some(cmd.clone()));
        touch(&second, "agent.exe");
        assert_eq!(resolve("agent"), None, "an executable later in PATH runs");
        touch(&first, "shim.cmd");
        touch(&first, "shim.ps1");
        assert_eq!(resolve("shim"), None, "a PowerShell script runs");
        assert_eq!(resolve("missing"), None, "nothing found: the pane says so");
        assert_eq!(
            resolve(&cmd.to_string_lossy()),
            Some(cmd.clone()),
            "an absolute path is checked itself"
        );
        assert_eq!(resolve(r"tools\agent"), None, "relative to the worktree");
        assert_eq!(
            batch_only_program("agent", None, Some(&pathext)),
            None,
            "no PATH"
        );

        let refusal = batch_only_refusal("agent", &cmd);
        assert!(refusal.starts_with(&format!(
            "not starting agent: it resolves only to the batch file {}, ",
            cmd.display()
        )));
        assert!(refusal.ends_with(BATCH_ONLY_ADVICE));
        assert!(
            POWERSHELL_PRELUDE.contains(&format!("$($Found[0].Path), {BATCH_ONLY_ADVICE}\")")),
            "the launcher refuses in the same words"
        );
    }

    #[test]
    fn powershell_launcher_embeds_env_program_and_arguments_encoded_in_order() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let profile = AgentProfile {
            command: vec!["claude".into(), "--add-dir".into(), "{worktree}".into()],
            prompt: Some("Don't \"quote\" $HOME %PATH% `x`; T{number}\ncafé".into()),
            prompt_append: None,
            env: [(
                "GIT_AUTHOR_NAME".to_string(),
                "a \"b\" (via tsk)".to_string(),
            )]
            .into(),
        };
        let rendered = profile.render(
            &RenderContext {
                worktree: r"C:\Users\Some One\.herdr\worktrees\app\tsk-t101",
                ..context()
            },
            None,
            None,
            RepositoryRemote::Present,
        );
        let script = rendered.powershell_script();

        assert!(script.is_ascii(), "{script}");
        assert!(script.starts_with(POWERSHELL_PRELUDE));
        let values = script
            .split("(TskText '")
            .skip(1)
            .map(|rest| {
                let encoded = &rest[..rest.find('\'').expect("closing quote")];
                String::from_utf8(STANDARD.decode(encoded).expect("base64")).expect("utf-8")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                "GIT_AUTHOR_NAME",
                "a \"b\" (via tsk)",
                "claude",
                "--add-dir",
                r"C:\Users\Some One\.herdr\worktrees\app\tsk-t101",
                "Don't \"quote\" $HOME %PATH% `x`; T101\ncafé",
            ]
        );
        assert_eq!(
            script.matches("(TskArgument ").count(),
            3,
            "program is not an argument"
        );
        assert!(script.ends_with("& $TskCommand @TskArguments\nexit $LASTEXITCODE\n"));
    }

    /// The default prompt as the starter file quotes it, unwrapped: `#   ` prefixes stripped,
    /// a bare `#` is a paragraph break, a `N. ` line starts a new line, and any other line
    /// continues the one before it.
    fn starter_quoted_default_prompt() -> String {
        let lines = STARTER_CONFIG
            .lines()
            .skip_while(|line| !line.starts_with("# The default prompt, used when"))
            .skip(2)
            .take_while(|line| !line.starts_with("# ==="))
            .collect::<Vec<_>>();
        let mut prompt = String::new();
        for line in lines {
            if line == "#" {
                prompt.push_str("\n\n");
                continue;
            }
            let text = line.strip_prefix("#   ").expect("quoted prompt line");
            let starts_item = text.split_once(". ").is_some_and(|(number, _)| {
                !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
            });
            if prompt.is_empty() || prompt.ends_with('\n') {
                prompt.push_str(text);
            } else if starts_item {
                prompt.push('\n');
                prompt.push_str(text);
            } else {
                prompt.push(' ');
                prompt.push_str(text.trim_start());
            }
        }
        prompt.trim_end().to_string()
    }

    #[test]
    fn starter_file_defines_every_setting_the_parsers_accept() {
        for key in [
            "command = ",
            "prompt = ",
            "prompt_append = ",
            "[agent.<name>.env]",
            "method ",
            "group ",
            "sort ",
            "project_group ",
            "project_sort ",
            "messages ",
            "me ",
            "kind ",
            "url ",
            "every ",
            "allowed_roots ",
            "enabled ",
            "confirm ",
        ] {
            assert!(
                STARTER_CONFIG.contains(&format!("#   {key}")),
                "the starter defines {key:?}"
            );
        }
        let project_section = STARTER_CONFIG
            .split("# Project settings\n")
            .nth(1)
            .and_then(|rest| rest.split("# Global config\n").next())
            .expect("Project settings section");
        for key in [
            "review_on ",
            "prompt ",
            "prompt_append ",
            "pull_request ",
            "worktrees ",
        ] {
            assert!(
                project_section.contains(&format!("#   {key}")),
                "Project settings documents {key:?}"
            );
        }
        let dispatch_section = STARTER_CONFIG
            .split("# Worktree location and global prompt defaults")
            .nth(1)
            .and_then(|rest| rest.split("\n\n").next())
            .expect("[dispatch] section");
        for key in ["worktrees ", "prompt ", "prompt_append ", "pull_request "] {
            assert!(
                dispatch_section.contains(&format!("#   {key}")),
                "[dispatch] documents {key:?}"
            );
        }
    }

    #[test]
    fn the_starter_serve_example_parses_once_uncommented() {
        let mut example = STARTER_CONFIG.to_string();
        for line in ["[serve]", "allowed_roots = [\"~/code\"]"] {
            let commented = format!("\n# {line}\n");
            assert_eq!(example.matches(&commented).count(), 1, "{line}");
            example = example.replace(&commented, &format!("\n{line}\n"));
        }
        let settings = ConfigDocument::parse(&example).serve_settings();
        assert_eq!(settings.expect("serve").allowed_roots.len(), 1);
    }

    #[test]
    fn a_runner_is_off_and_asks_unless_its_own_config_says_otherwise() {
        let read = |text: &str| ConfigDocument::parse(text).runner_settings();
        let off = RunnerSettings {
            enabled: false,
            confirm: true,
        };
        for text in ["", "[runner]\n", "[serve]\nallowed_roots = []\n"] {
            assert_eq!(read(text).expect(text), off);
        }
        let on = read("[runner]\nenabled = true\n").expect("on");
        assert!(on.enabled && on.confirm, "a person is still asked");
        let headless = read("runner = { enabled = true, confirm = false }\n").expect("both");
        assert!(headless.enabled && !headless.confirm);
        for text in [
            "[runner]\nenabled = \"s3cret\"\n",
            "[runner]\nconfirm = 0\n",
            "[runner]\ntoken = \"s3cret\"\n",
            "runner = true\n",
        ] {
            let error = read(text).expect_err(text).to_string();
            assert!(!error.contains("s3cret"), "{error}");
        }
        let mut example = STARTER_CONFIG.to_string();
        for line in ["[runner]", "enabled = true", "confirm = true"] {
            let commented = format!("\n# {line}\n");
            assert_eq!(example.matches(&commented).count(), 1, "{line}");
            example = example.replace(&commented, &format!("\n{line}\n"));
        }
        assert!(read(&example).expect("the starter's example").enabled);
    }

    #[test]
    fn starter_file_quotes_the_default_prompt_verbatim() {
        assert_eq!(starter_quoted_default_prompt(), DEFAULT_PROMPT);
    }

    #[test]
    fn starter_file_has_no_active_profiles_and_every_example_parses() {
        assert!(AgentProfiles::parse(STARTER_CONFIG)
            .expect("starter parses")
            .is_empty());

        // Uncomment each block from its `# [agent.` header to the next blank line, as the
        // header tells the user to; prose comments around the blocks stay comments.
        let mut in_block = false;
        let examples = STARTER_CONFIG
            .lines()
            .map(|line| {
                in_block = line.starts_with("# [agent.")
                    || line.starts_with("# [project.")
                    || (in_block && !line.is_empty());
                if in_block {
                    line.strip_prefix("# ")
                        .unwrap_or(line.trim_start_matches('#'))
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let profiles = AgentProfiles::parse(&examples).expect("uncommented examples parse");
        assert_eq!(
            profiles.names().collect::<Vec<_>>(),
            [
                "builder",
                "claude-reviewed",
                "claude-win",
                "codex",
                "grok",
                "opus"
            ]
        );
        assert!(profiles
            .get("claude-reviewed")
            .expect("append example")
            .prompt_append
            .is_some());
        let home = crate::scope::expand_home("~/code/my-app");
        let project = profiles.project(Path::new(&home)).expect("project example");
        assert_eq!(project.on(), "coordinator");
        assert!(project.prompt_append.is_some());
        assert_eq!(
            profiles.get("claude-win").expect("windows example").command,
            [r"C:\Users\you\.local\bin\claude.exe"]
        );
        let grok = profiles.get("grok").expect("grok example");
        assert!(grok
            .prompt
            .as_deref()
            .expect("grok prompt")
            .starts_with("Fix T{number}: {title}\n\n{notes}"));
        assert_eq!(
            profiles.get("builder").expect("env example").env["GIT_AUTHOR_NAME"],
            "builder (via tsk)"
        );
        assert!(profiles.get("codex").expect("codex").prompt.is_none());
    }

    #[test]
    fn environment_is_loaded_and_passed_through_when_rendering() {
        let dir = TempDir::new("env");
        dir.write(
            r#"
[agent.implementer]
command = ["pi"]

[agent.implementer.env]
PI_MODEL = "anthropic/claude"
LITERAL = "{branch}"
"#,
        );

        let profiles = AgentProfiles::load(dir.path()).expect("valid environment");
        let rendered = profiles.get("implementer").expect("implementer").render(
            &context(),
            None,
            None,
            RepositoryRemote::Present,
        );
        assert_eq!(rendered.env["PI_MODEL"], "anthropic/claude");
        assert_eq!(rendered.env["LITERAL"], "{branch}");
        let script = rendered.shell_script("/state/launchers/dispatch-w1.sh");
        assert!(
            script.contains(
                "export 'LITERAL'='{branch}'\nexport 'PI_MODEL'='anthropic/claude'\nexec 'pi'"
            ),
            "{script}"
        );
    }

    /// Beside tables that no tsk reads any more, and whatever is wrong with another one.
    #[test]
    fn a_serve_table_stands_and_fails_alone() {
        const REST: &str = "[env.box]\nssh = 7\n[master]\nssh = \"-o\"\n\
            [agent.pi]\ncommand = [\"pi\"]\n[[backup]]\nurl = \"/srv/b.git\"\n";
        let home = std::env::temp_dir().join("tsk-roots");
        let good = format!(
            "serve = {{ allowed_roots = ['{}', \"~/code\"] }}\n{REST}",
            home.display()
        );
        let read = |config: &str| {
            let document = ConfigDocument::parse(config);
            let profiles = document.agent_profiles().expect("profiles");
            assert!(profiles.get("pi").is_some());
            let targets = crate::backup::parse_targets(config).expect("targets");
            assert_eq!(targets.len(), 1);
            document.serve_settings()
        };
        let roots = read(&good).expect("serve").allowed_roots;
        assert_eq!(roots[0], home);
        assert!(roots[1].is_absolute() && roots[1].ends_with("code"));
        assert!(read(REST).expect("none").allowed_roots.is_empty());
        for bad in [
            "serve = [\"s3cret\"]\n",
            "[serve]\nallowed_roots = \"/s3cret\"\n",
            "[serve]\nallowed_roots = [\"/\", \"s3cret\"]\n",
            "[serve]\nallowed_roots = [\"~/a\", 7]\n",
            "[serve]\ntoken = \"s3cret\"\n",
        ] {
            let error = read(&format!("{bad}{REST}")).expect_err(bad).to_string();
            assert!(error.starts_with("config.toml: "), "{error}");
            assert!(!error.contains("s3cret"), "{error}");
        }
        let broken = ConfigDocument::parse(&format!("{good}[agent.claude]\ncommand = 7\n"));
        assert!(broken.agent_profiles().is_err() && broken.serve_settings().is_ok());
    }
}
