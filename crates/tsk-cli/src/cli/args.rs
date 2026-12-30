//! Shared argument cursor, `--state-dir` parsing, and unknown-flag hints for CLI parsers.

use std::path::PathBuf;

use crate::cli::home::words::{split_home, HomeWords};
use crate::cli::parser::{parse_after, parse_task_address, TaskAddress};

/// Cursor over a command's argv slice (`args[2..]`).
pub(crate) struct ArgCursor<'a> {
    args: &'a [String],
    index: usize,
    /// What was read of Homes so far.
    pub(crate) homes: HomeWords,
}

impl<'a> ArgCursor<'a> {
    /// Validate `args[1] == verb` and return a cursor starting at `args[2]`.
    pub(crate) fn for_verb(args: &'a [String], verb: &str) -> Result<Self, String> {
        if args.get(1).map(String::as_str) != Some(verb) {
            return Err(format!("expected {verb} command"));
        }
        Ok(Self::from_index(args, 2))
    }

    /// Return a cursor starting at `start` without checking `args[1]`.
    pub(crate) fn from_index(args: &'a [String], start: usize) -> Self {
        Self {
            args,
            index: start,
            homes: HomeWords::default(),
        }
    }

    /// Peek the current argument without advancing.
    pub(crate) fn peek(&self) -> Option<&'a str> {
        self.args.get(self.index).map(String::as_str)
    }

    /// Read the value following the current flag (`args[index + 1]`), refusing missing or
    /// `-`-prefixed values, and consume both the flag and its value.
    pub(crate) fn next_value(&mut self, name: &str) -> Result<String, String> {
        let value = match self.args.get(self.index + 1) {
            Some(value) if !value.starts_with('-') => value.clone(),
            _ => return Err(format!("missing value for {name}")),
        };
        self.index += 2;
        Ok(value)
    }

    /// Read the value following the current flag, allowing `-` (for stdin paths like `--file -`).
    pub(crate) fn next_value_allow_dash(&mut self, name: &str) -> Result<String, String> {
        let value = match self.args.get(self.index + 1) {
            Some(value) if value == "-" || !value.starts_with('-') => value.clone(),
            _ => return Err(format!("missing value for {name}")),
        };
        self.index += 2;
        Ok(value)
    }

    /// Consume the current argument if it is `name` or `name=<value>`, returning its value.
    /// Does not reject an empty inline value (`name=`), matching existing flag behavior.
    pub(crate) fn take_value_flag(&mut self, name: &str) -> Result<Option<String>, String> {
        let Some(arg) = self.peek() else {
            return Ok(None);
        };
        if let Some(inline) = arg
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
        {
            self.index += 1;
            return Ok(Some(inline.to_owned()));
        }
        if arg == name {
            return self.next_value(name).map(Some);
        }
        Ok(None)
    }

    /// Consume the current argument if it is `short`, `long`, or `long=<value>`.
    pub(crate) fn take_short_or_long_value(
        &mut self,
        short: &str,
        long: &str,
    ) -> Result<Option<String>, String> {
        let Some(arg) = self.peek() else {
            return Ok(None);
        };
        if let Some(inline) = arg
            .strip_prefix(long)
            .and_then(|rest| rest.strip_prefix('='))
        {
            self.index += 1;
            return Ok(Some(inline.to_owned()));
        }
        if arg == short || arg == long {
            return self.next_value(arg).map(Some);
        }
        Ok(None)
    }

    /// Consume `--state-dir <dir>` or `--state-dir=<dir>` if present at the cursor.
    pub(crate) fn take_state_dir(&mut self) -> Result<Option<PathBuf>, String> {
        self.take_value_flag("--state-dir")
            .map(|value| value.map(PathBuf::from))
    }

    /// Consume `--home <name>` or `--home=<name>` if present at the cursor, and note it.
    pub(crate) fn take_home(&mut self) -> Result<bool, String> {
        let Some(name) = self.take_value_flag("--home")? else {
            return Ok(false);
        };
        if name.is_empty() {
            return Err("missing value for --home".into());
        }
        if self.homes.flag.replace(name).is_some() {
            return Err("--home given more than once".into());
        }
        Ok(true)
    }

    /// The task that `word` names, with the Home it is said to be of noted: `T12` or `work:T12`.
    pub(crate) fn task(&mut self, word: &str) -> Result<TaskAddress, String> {
        let Some((home, rest)) = split_home(word) else {
            return parse_task_address(word);
        };
        let task = parse_task_address(rest).map_err(|_| format!("invalid task id {word}"))?;
        self.homes.of_task(home);
        Ok(task)
    }

    /// [`parse_after`], with the Home that the task is said to be of noted.
    pub(crate) fn after(&mut self, word: &str) -> Result<TaskAddress, String> {
        let Some((home, rest)) = split_home(word) else {
            return parse_after(word);
        };
        let whole = |_| parse_after(word).expect_err("it has a Home before it");
        let task = parse_after(rest).map_err(whole)?;
        self.homes.of_after(home);
        Ok(task)
    }

    /// Note the Home of the task in `word`, the value of `--on`, where it is one.
    pub(crate) fn note_on(&mut self, word: &str) {
        if let Some((home, _)) = split_home(word).filter(|(_, rest)| parse_after(rest).is_ok()) {
            self.homes.of_on(home);
        }
    }

    /// Advance past the current argument by one.
    pub(crate) fn advance(&mut self) {
        self.index += 1;
    }
}

/// Whether `arg` spells `name` or `name=<value>`.
pub(crate) fn is_flag(arg: &str, name: &str) -> bool {
    arg == name
        || arg
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('='))
}

/// Extract `--state-dir` from `args[2..]` (stopping at `--`) without rejecting unknown flags,
/// falling back to `default_state_dir`.
pub(crate) fn scan_state_dir(args: &[String]) -> PathBuf {
    let mut words = args.iter().skip(2).take_while(|word| *word != "--");
    let mut state_dir = None;
    while let Some(word) = words.next() {
        if let Some(dir) = word.strip_prefix("--state-dir=") {
            state_dir = Some(PathBuf::from(dir));
        } else if word == "--state-dir" {
            state_dir = words.next().map(PathBuf::from);
        }
    }
    state_dir.unwrap_or_else(crate::store::default_state_dir)
}

/// Split `--state-dir` and `--help` out of `args[2..]`, preserving all other args in order.
pub(crate) fn split_common_flags(
    args: &[String],
) -> Result<(Vec<String>, Option<PathBuf>, bool), String> {
    let mut cursor = ArgCursor::from_index(args, 2);
    let mut rest = Vec::new();
    let mut state_dir = None;
    let mut help = false;
    while let Some(arg) = cursor.peek() {
        if arg == "--help" {
            help = true;
            cursor.advance();
        } else if let Some(dir) = cursor.take_state_dir()? {
            state_dir = Some(dir);
        } else {
            rest.push(arg.to_owned());
            cursor.advance();
        }
    }
    Ok((rest, state_dir, help))
}

/// Tracks single-valued flags so a repeated flag refuses cleanly.
#[derive(Default)]
pub(crate) struct OnceFlags {
    seen: Vec<&'static str>,
}

impl OnceFlags {
    pub(crate) fn record(&mut self, name: &'static str) -> Result<(), String> {
        if self.seen.contains(&name) {
            return Err(format!("{name} given more than once"));
        }
        self.seen.push(name);
        Ok(())
    }
}

/// The flag an `unknown <verb> argument <flag>` refusal names, without any `=<value>`.
pub(crate) fn unknown_flag(reason: &str) -> Option<&str> {
    let (_, rest) = reason.split_once("argument ")?;
    if !reason.starts_with("unknown ") || !rest.starts_with('-') {
        return None;
    }
    Some(rest.split_once('=').map_or(rest, |(flag, _)| flag))
}

/// A one-line correction for a flag the command does not take: the usual mistakes first,
/// then the nearest flag the command's usage names, within two edits.
pub(crate) fn flag_hint(verb: &str, flag: &str, usage: &[&str]) -> Option<String> {
    let known: Vec<&str> = usage
        .iter()
        .flat_map(|line| line.split_whitespace())
        .map(|token| token.trim_matches(|c: char| matches!(c, '[' | ']' | '|' | '.' | ',')))
        .filter(|token| token.starts_with('-') && token.len() > 1)
        .collect();
    let has = |name: &str| known.contains(&name);
    let notes = || {
        if has("-n") {
            "use -n or --notes for the notes"
        } else {
            "use --notes for the notes, or --append-notes to add to them"
        }
    };
    let fixed = match flag {
        "--description" | "--desc" | "--body" | "--note" | "--details" | "--detail"
            if has("--notes") || has("-n") =>
        {
            Some(notes().to_string())
        }
        "--state" | "--status" | "--set-status" | "-s" if verb != "list" => {
            Some("set a status with tsk status <task> <status>".into())
        }
        "--name" | "--summary" if has("--title") || has("-t") => {
            Some("use -t or --title for the title".into())
        }
        "-m" | "--message" | "--msg" | "--comment" | "--text" => match verb {
            "reply" => Some("the reply text is an argument: tsk reply <task> <text>".into()),
            "status" => {
                Some("say why with --why (blocked), or what was done with --done (review)".into())
            }
            "steps" => Some("the step text is an argument: tsk steps <task> add <text>".into()),
            "add" | "edit" => Some(notes().to_string()),
            _ => None,
        },
        _ => None,
    };
    fixed.or_else(|| {
        known
            .iter()
            .filter(|name| name.starts_with("--"))
            .map(|name| (edit_distance(flag, name), *name))
            .filter(|(distance, _)| *distance <= 2)
            .min()
            .map(|(_, name)| format!("did you mean {name}?"))
    })
}

/// Levenshtein distance over characters.
fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (i, a) in left.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, b) in right.iter().enumerate() {
            let substitute = previous + usize::from(a != *b);
            previous = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(previous + 1);
        }
    }
    row[right.len()]
}
