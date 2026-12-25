//! Backup target configuration: loading, validating, adding, removing, and sanitizing `config.toml`.

use std::fs;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use crate::agents::{ENVIRONMENT_KEYS, MASTER_KEYS, SERVE_KEYS};
use crate::domain::{AgentHost, EnvId};

use super::fnv1a;
use super::redact::{redacted, shown_location, without_credentials};
use super::schedule::{load_status, save_status, with_run_lock};

/// Value every `[agent.<name>.env]` entry takes in a backed-up `config.toml`, and every value
/// of `[env.<name>]`, `[master]` and `[serve]` that may hold a secret.
pub const ENV_PLACEHOLDER: &str = "<not backed up>";

/// Where a target writes. Git is the only kind; `kind` stays in the entry's grammar so
/// another can be added without changing existing files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Git,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Git => "git",
        }
    }
}

/// How often a target is backed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    Save,
    Daily,
}

impl Every {
    pub const ALL: [Every; 2] = [Every::Save, Every::Daily];

    pub fn word(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Daily => "daily",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|every| every.word() == word)
    }

    /// How often, for people: `every save` or `daily`.
    pub fn phrase(self) -> &'static str {
        match self {
            Self::Save => "every save",
            Self::Daily => "daily",
        }
    }
}

/// What started a background run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Save,
    Open,
}

impl Trigger {
    pub fn word(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Open => "open",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "save" => Some(Self::Save),
            "open" => Some(Self::Open),
            _ => None,
        }
    }
}

/// One `[[backup]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: Kind,
    /// The repository URL or path, as written in the entry.
    pub location: String,
    pub every: Every,
}

impl Target {
    /// A target backed up on every save: the commit is local and quick, and the push runs in
    /// the background child, coalesced so a burst of saves pushes at most twice.
    pub fn new(location: String) -> Self {
        Self {
            kind: Kind::Git,
            location,
            every: Every::Save,
        }
    }

    /// Identity in `backup-status.json`.
    pub(super) fn key(&self) -> String {
        format!("{}:{}", self.kind.word(), self.location)
    }

    /// Short stable id, naming a git target's clone.
    pub(super) fn id(&self) -> String {
        format!("{:016x}", fnv1a(self.key().as_bytes()))
    }
}

/// Read the `[[backup]]` entries of `<state_dir>/config.toml`. A missing file or table is no
/// targets. Only this table is validated, so a broken profile never blocks backups.
pub fn load_targets(state_dir: &Path) -> Result<Vec<Target>, String> {
    match crate::agents::read_config(state_dir) {
        Ok(Some(content)) => parse_targets(&content),
        Ok(None) => Ok(Vec::new()),
        Err(error) => Err(format!("could not read config.toml: {error}")),
    }
}

pub fn parse_targets(content: &str) -> Result<Vec<Target>, String> {
    let document: DocumentMut = content
        .parse()
        .map_err(|error| format!("config.toml is malformed: {error}"))?;
    let Some(item) = document.get("backup") else {
        return Ok(Vec::new());
    };
    let entries =
        backup_entries(item).ok_or("config.toml: backup must be a list of [[backup]] tables")?;
    let mut targets = Vec::new();
    for (index, table) in entries.into_iter().enumerate() {
        let table =
            table.ok_or_else(|| format!("config.toml: backup {} must be a table", index + 1))?;
        targets.push(parse_target(index, table)?);
    }
    Ok(targets)
}

/// The entries of `backup` in both shapes the loader takes: `[[backup]]` tables, or an
/// inline `backup = [{ … }]` list (`None` for an element that is not a table). `None` when
/// `backup` is neither. The loader and [`sanitized_config`] both read through it, so a shape
/// one accepts is never missed by the other.
fn backup_entries(item: &toml_edit::Item) -> Option<Vec<Option<&dyn TableLike>>> {
    if let Some(tables) = item.as_array_of_tables() {
        return Some(
            tables
                .iter()
                .map(|table| Some(table as &dyn TableLike))
                .collect(),
        );
    }
    let array = item.as_array()?;
    Some(
        array
            .iter()
            .map(|value| value.as_inline_table().map(|table| table as &dyn TableLike))
            .collect(),
    )
}

/// [`backup_entries`], writable, skipping elements that are not tables.
fn backup_entries_mut(item: &mut toml_edit::Item) -> Vec<&mut dyn TableLike> {
    if item.is_array_of_tables() {
        return item
            .as_array_of_tables_mut()
            .into_iter()
            .flat_map(|tables| tables.iter_mut())
            .map(|table| table as &mut dyn TableLike)
            .collect();
    }
    match item.as_array_mut() {
        Some(array) => array
            .iter_mut()
            .filter_map(|value| value.as_inline_table_mut())
            .map(|table| table as &mut dyn TableLike)
            .collect(),
        None => Vec::new(),
    }
}

fn parse_target(index: usize, table: &dyn TableLike) -> Result<Target, String> {
    let invalid = |message: String| format!("config.toml: [[backup]] {}: {message}", index + 1);
    // Redact before quoting: an escape such as `\n` glued to a URL's scheme would hide its
    // credentials from [`redacted`] once the error is shown.
    let quoted = |text: &str| format!("{:?}", redacted(text));
    let string = |key: &str| -> Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(item) => item
                .as_str()
                .map(|value| Some(value.to_string()))
                .ok_or_else(|| invalid(format!("{key} must be a string"))),
        }
    };
    match string("kind")?.as_deref() {
        None | Some("git") => {}
        Some(other) => return Err(invalid(format!("kind {} is not git", quoted(other)))),
    }
    if let Some(key) = table
        .iter()
        .map(|(key, _)| key)
        .find(|key| !["kind", "url", "every"].contains(key))
    {
        return Err(invalid(format!("unknown key {}", quoted(key))));
    }
    let location = string("url")?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid("url is required".into()))?;
    let mut target = Target::new(location);
    if let Some(word) = string("every")? {
        target.every = Every::parse(&word)
            .ok_or_else(|| invalid(format!("every {} is not save or daily", quoted(&word))))?;
    }
    Ok(target)
}

/// What `tsk backup add` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// The target existed; its frequency changed.
    Updated,
    /// The target existed with this frequency already.
    Unchanged,
}

/// Add a `[[backup]]` entry to `config.toml`, creating the file if needed and keeping every
/// other line of it. An existing entry for the same target only has its `every` updated.
pub fn add_target(
    state_dir: &Path,
    location: &str,
    every: Option<Every>,
) -> Result<(Target, AddOutcome), String> {
    // Under the run lock, like a remove: two edits of config.toml never interleave, so
    // neither drops the other's target.
    with_run_lock(state_dir, true, || {
        Ok(add_target_locked(state_dir, location, every))
    })
    .map_err(|error| error.to_string())
    .and_then(|added| added)
}

fn add_target_locked(
    state_dir: &Path,
    location: &str,
    every: Option<Every>,
) -> Result<(Target, AddOutcome), String> {
    let existing = load_targets(state_dir)?;
    let content = crate::agents::read_config(state_dir)
        .map_err(|error| format!("could not read config.toml: {error}"))?
        .unwrap_or_default();
    let mut document: DocumentMut = content
        .parse()
        .map_err(|error| format!("config.toml is malformed: {error}"))?;
    if let Some(index) = existing
        .iter()
        .position(|target| target.location == location)
    {
        let mut target = existing[index].clone();
        let Some(every) = every.filter(|every| *every != target.every) else {
            return Ok((target, AddOutcome::Unchanged));
        };
        target.every = every;
        let entry = document
            .get_mut("backup")
            .and_then(|item| item.as_array_of_tables_mut())
            .and_then(|tables| tables.get_mut(index))
            .ok_or("config.toml: write `every` by hand for an inline backup list")?;
        entry["every"] = toml_edit::value(every.word());
        write_document(state_dir, &document)?;
        return Ok((target, AddOutcome::Updated));
    }
    let mut target = Target::new(location.to_string());
    if let Some(every) = every {
        target.every = every;
    }
    let mut table = toml_edit::Table::new();
    table["url"] = toml_edit::value(location);
    table["every"] = toml_edit::value(target.every.word());
    match document.get_mut("backup") {
        None => {
            let mut tables = toml_edit::ArrayOfTables::new();
            tables.push(table);
            document.insert("backup", toml_edit::Item::ArrayOfTables(tables));
        }
        Some(item) => item
            .as_array_of_tables_mut()
            .ok_or("config.toml: add the target by hand to the inline backup list")?
            .push(table),
    }
    write_document(state_dir, &document)?;
    Ok((target, AddOutcome::Added))
}

/// Remove the `[[backup]]` entry `selector` names: its URL or path as written or as
/// `tsk backup list` shows it, or its number there. Its status is forgotten; backups
/// already pushed stay.
pub fn remove_target(state_dir: &Path, selector: &str) -> Result<Target, String> {
    // Under the run lock: a run reads its targets and saves its status under it, so it never
    // pushes to this target afterwards or writes its status back.
    with_run_lock(state_dir, true, || {
        Ok(remove_target_locked(state_dir, selector))
    })
    .map_err(|error| error.to_string())
    .and_then(|removed| removed)
}

fn remove_target_locked(state_dir: &Path, selector: &str) -> Result<Target, String> {
    let targets = load_targets(state_dir)?;
    let absolute = absolute_path(selector);
    let exact = targets.iter().position(|target| {
        target.location == selector
            || absolute
                .as_deref()
                .is_some_and(|path| target.location == path)
    });
    let index = match selector
        .parse::<usize>()
        .ok()
        .filter(|number| (1..=targets.len()).contains(number))
        .map(|number| number - 1)
        .or(exact)
    {
        Some(index) => index,
        // As `tsk backup list` shows it: two targets that differ only in credentials look
        // alike there, and removing either one silently would be a guess.
        None => {
            let shown: Vec<usize> = (0..targets.len())
                .filter(|&index| shown_location(&targets[index].location) == selector)
                .collect();
            match shown.as_slice() {
                [index] => *index,
                [] => return Err(format!("no backup target {}", shown_location(selector))),
                _ => {
                    return Err(format!(
                        "{} names {} targets; remove one by its number in tsk backup list, or its full URL",
                        shown_location(selector),
                        shown.len()
                    ))
                }
            }
        }
    };
    let content = crate::agents::read_config(state_dir)
        .map_err(|error| format!("could not read config.toml: {error}"))?
        .unwrap_or_default();
    let mut document: DocumentMut = content
        .parse()
        .map_err(|error| format!("config.toml is malformed: {error}"))?;
    let tables = document
        .get_mut("backup")
        .and_then(|item| item.as_array_of_tables_mut())
        .ok_or("config.toml: remove the target by hand from the inline backup list")?;
    tables.remove(index);
    if tables.is_empty() {
        document.remove("backup");
    }
    write_document(state_dir, &document)?;
    let removed = targets[index].clone();
    let mut status = load_status(state_dir);
    status.targets.remove(&removed.key());
    let _ = save_status(state_dir, &status);
    Ok(removed)
}

fn write_document(state_dir: &Path, document: &DocumentMut) -> Result<(), String> {
    crate::agents::write_config(state_dir, &document.to_string())
        .map_err(|error| format!("could not write config.toml: {error}"))
}

/// `path` made absolute against the working directory, when it names an existing directory
/// (a local repository), so the target works from any directory.
pub fn absolute_path(path: &str) -> Option<String> {
    let path = Path::new(path);
    if !path.is_dir() {
        return None;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let absolute = fs::canonicalize(&absolute).unwrap_or(absolute);
    absolute.to_str().map(plain_path)
}

/// A Windows verbatim path (`\\?\C:\…`, `\\?\UNC\server\share\…`), as `canonicalize`
/// returns, in its ordinary spelling (`C:\…`, `\\server\share\…`), which git and people
/// can use. Any other path, including a verbatim one with no drive or UNC form, is unchanged.
pub fn plain_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        let drive = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'\\');
        if drive {
            return rest.to_string();
        }
    }
    path.to_string()
}

/// `config.toml` as a backup pushes it: every value of every `[agent.<name>.env]` table
/// replaced by [`ENV_PLACEHOLDER`] (the keys stay, so a restore shows what to fill in), under a
/// comment saying so. No comment of the user's is pushed: a commented-out key or an old token
/// noted after a value is still a secret, and nothing can tell it from prose. A file that does
/// not parse is not pushed at all, since its secrets cannot be found.
pub fn sanitized_config(content: &str) -> Option<String> {
    let mut document: DocumentMut = content.parse().ok()?;
    if let Some(agents) = document
        .get_mut("agent")
        .and_then(|item| item.as_table_like_mut())
    {
        for (_, profile) in agents.iter_mut() {
            let Some(env) = profile
                .as_table_like_mut()
                .and_then(|profile| profile.get_mut("env"))
                .and_then(|env| env.as_table_like_mut())
            else {
                continue;
            };
            for (_, value) in env.iter_mut() {
                *value = toml_edit::value(ENV_PLACEHOLDER);
            }
        }
    }
    // A token written into a target's URL (`https://user:token@host/…`) is removed, in
    // either shape the loader takes.
    if let Some(backups) = document.get_mut("backup") {
        for table in backup_entries_mut(backups) {
            let stripped = table
                .get("url")
                .and_then(|url| url.as_str())
                .and_then(without_credentials);
            if let (Some(stripped), Some(url)) = (stripped, table.get_mut("url")) {
                *url = toml_edit::value(stripped);
            }
        }
    }
    // The loader refuses a table with an unknown key, but the file is pushed all the same, so
    // these are cleaned by shape and not by whether they load.
    if let Some(item) = document.get_mut("env") {
        match item.as_table_like_mut() {
            Some(environments) => {
                for (_, environment) in environments.iter_mut() {
                    clean_table(environment, ENVIRONMENT_KEYS);
                }
            }
            None => *item = toml_edit::value(ENV_PLACEHOLDER),
        }
    }
    for (name, keys) in [("master", MASTER_KEYS), ("serve", SERVE_KEYS)] {
        if let Some(item) = document.get_mut(name) {
            clean_table(item, keys);
        }
    }
    let document = DocumentMut::from(without_comments(document.as_table()));
    Some(format!(
        "# Backed up by tsk. Values under [agent.<name>.env], credentials in URLs and ssh\n# destinations, and comments are never pushed: a value left out reads\n# \"{ENV_PLACEHOLDER}\" here. Fill them in by hand after copying a table over.\n{document}"
    ))
}

/// Clean one settings table for a push: a value under a key tsk does not know, or of a shape
/// tsk does not read there, is replaced whole, and a known one loses its credentials.
fn clean_table(item: &mut Item, keys: &[&str]) {
    let Some(table) = item.as_table_like_mut() else {
        *item = toml_edit::value(ENV_PLACEHOLDER);
        return;
    };
    for (key, item) in table.iter_mut() {
        let cleaned = keys
            .contains(&key.get())
            .then(|| {
                item.as_value()
                    .and_then(|value| clean_value(key.get(), value))
            })
            .flatten();
        *item = toml_edit::value(cleaned.unwrap_or_else(|| ENV_PLACEHOLDER.into()));
    }
}

/// The value of `key` without credentials, or `None` when it has another shape than the loader
/// reads there: `allowed_roots` is a list of strings and every other key one string. A list
/// anywhere else may be a command line, with a password as one of its words.
fn clean_value(key: &str, value: &Value) -> Option<Value> {
    if key == "allowed_roots" {
        return value
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<toml_edit::Array>>()
            .map(Value::from);
    }
    let text = value.as_str()?;
    match key {
        "url" | "ssh" => clean_address(key, text).map(Value::from),
        "host" => AgentHost::parse(text.trim()).map(|_| text.into()),
        "id" => EnvId::parse(text.trim()).ok().map(|_| text.into()),
        _ => Some(text.into()),
    }
}

/// An address without its credentials: `url` loses its whole user part, which may be a bare
/// token, and `ssh` only a password, since its user name is where to log in. Both lose a query
/// and a fragment. `None` when the credentials cannot be told apart from the rest.
fn clean_address(key: &str, text: &str) -> Option<String> {
    let text = text.trim();
    // Neither address holds a space, and an option is not one: `sshpass -p secret ssh box`.
    if text.starts_with('-') || text.contains(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = match leading_scheme(text) {
        Some(scheme) => text.split_at(scheme.len() + "://".len()),
        None => ("", text),
    };
    let (address, dropped) = rest.split_at(rest.find(['?', '#']).unwrap_or(rest.len()));
    let (authority, path) = address.split_at(address.find('/').unwrap_or(address.len()));
    // An `@` past the authority may end a password that itself holds a `/`, `?` or `#`, and a
    // `://` there starts another address.
    if path.contains('@') || dropped.contains('@') || address.contains("://") {
        return None;
    }
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) if key == "url" => host.to_string(),
        Some((user, host)) => {
            let user = user.split(':').next().unwrap_or_default();
            format!("{user}@{host}")
        }
        None => authority.to_string(),
    };
    Some(format!("{scheme}{authority}{path}"))
}

/// The scheme `text` starts with, by RFC 3986 and followed by `://`. A `://` further on belongs
/// to something else, such as an address inside a query.
fn leading_scheme(text: &str) -> Option<&str> {
    let (scheme, _) = text.split_once("://")?;
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some(scheme)
}

/// `table` built again from its keys and values alone. TOML allows a comment beside any of
/// them, inside arrays and inline tables too, so nothing of the original formatting is kept.
fn without_comments(table: &Table) -> Table {
    let mut plain = Table::new();
    plain.set_implicit(table.is_implicit());
    plain.set_dotted(table.is_dotted());
    plain.set_position(table.position());
    for (key, item) in table {
        plain.insert(
            key,
            match item {
                Item::None => Item::None,
                Item::Value(value) => Item::Value(value_without_comments(value)),
                Item::Table(table) => Item::Table(without_comments(table)),
                Item::ArrayOfTables(tables) => {
                    Item::ArrayOfTables(tables.iter().map(without_comments).collect())
                }
            },
        );
    }
    plain
}

fn value_without_comments(value: &Value) -> Value {
    match value {
        Value::String(text) => text.value().as_str().into(),
        Value::Integer(number) => (*number.value()).into(),
        Value::Float(number) => (*number.value()).into(),
        Value::Boolean(flag) => (*flag.value()).into(),
        Value::Datetime(time) => (*time.value()).into(),
        Value::Array(values) => values
            .iter()
            .map(value_without_comments)
            .collect::<toml_edit::Array>()
            .into(),
        Value::InlineTable(table) => table
            .iter()
            .map(|(key, value)| (key, value_without_comments(value)))
            .collect::<toml_edit::InlineTable>()
            .into(),
    }
}
