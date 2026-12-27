//! `L-<hex>`: what a task is called before the board has numbered it.
//!
//! The letters are the start of the task's id, so every machine that has the task gives it the
//! same name, and no shell reads anything into it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use uuid::Uuid;

const PREFIX: &str = "L-";
/// How many letters of the id a handle has at least.
const SHORTEST: usize = 4;

/// How many letters an id has.
const LONGEST: usize = 32;

/// `L-` and the first letters of a task's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle {
    /// The letters, moved to the front of an id whose rest is zero.
    start: u128,
    letters: u8,
}

impl Handle {
    /// Read one as people type it, in any case.
    pub fn parse(word: &str) -> Option<Self> {
        let letters = word
            .strip_prefix("L-")
            .or_else(|| word.strip_prefix("l-"))?;
        let fits = (SHORTEST..=LONGEST).contains(&letters.len())
            && letters.bytes().all(|letter| letter.is_ascii_hexdigit());
        let value = u128::from_str_radix(letters, 16).ok().filter(|_| fits)?;
        Some(Self {
            start: value << (4 * (LONGEST - letters.len())),
            letters: letters.len() as u8,
        })
    }

    /// The first `letters` letters of `id`, four at least.
    fn of(id: Uuid, letters: usize) -> Self {
        let letters = letters.clamp(SHORTEST, LONGEST);
        Self {
            start: id.as_u128() & (u128::MAX << (4 * (LONGEST - letters))),
            letters: letters as u8,
        }
    }

    /// Whether the id of a task starts this way.
    pub fn begins(&self, id: Uuid) -> bool {
        Self::of(id, self.letters.into()) == *self
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = format!("{:032x}", self.start);
        write!(f, "{PREFIX}{}", &all[..usize::from(self.letters)])
    }
}

/// Which task each handle was given to on one machine.
pub type HandleNames = BTreeMap<Handle, Uuid>;

/// What people call a task: its number, or a handle until Home gave it one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TaskName {
    Number(u64),
    Local(Handle),
}

impl TaskName {
    pub fn number(self) -> Option<u64> {
        match self {
            Self::Number(number) => Some(number),
            Self::Local(_) => None,
        }
    }
}

impl From<u64> for TaskName {
    fn from(number: u64) -> Self {
        Self::Number(number)
    }
}

impl PartialEq<u64> for TaskName {
    fn eq(&self, number: &u64) -> bool {
        self.number() == Some(*number)
    }
}

/// `number`, and `handle` beside it while that is `null`: whoever reads numbers finds nothing else
/// in their place. Made to be flattened into what is said of the task.
impl Serialize for TaskName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("number", &self.number())?;
        if let Self::Local(handle) = self {
            map.serialize_entry("handle", &handle.to_string())?;
        }
        map.end()
    }
}

impl fmt::Display for TaskName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(f, "T{number}"),
            Self::Local(handle) => handle.fmt(f),
        }
    }
}

/// Why a word names no task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleError {
    /// Not `L-` and four or more hexadecimal letters.
    NotAHandle,
    /// None of the tasks starts that way.
    Unknown,
    /// Several do.
    Ambiguous,
}

/// The handle of the task `id` among the tasks `ids`: four letters of its id, and more while
/// another task starts the same way.
pub fn local_handle(id: Uuid, ids: impl IntoIterator<Item = Uuid>) -> Handle {
    let others = ids.into_iter().filter(|other| *other != id);
    let shared = others.map(|other| (id.as_u128() ^ other.as_u128()).leading_zeros() / 4);
    Handle::of(id, shared.max().unwrap_or(0) as usize + 1)
}

/// The one task of `ids` that `word` names, in any case. A handle that was unique when it was
/// given may be [`Ambiguous`](HandleError::Ambiguous) later, and never names another task.
pub fn find_by_handle(
    word: &str,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<Uuid, HandleError> {
    let handle = Handle::parse(word).ok_or(HandleError::NotAHandle)?;
    let found: BTreeSet<Uuid> = ids.into_iter().filter(|id| handle.begins(*id)).collect();
    match found.len() {
        0 => Err(HandleError::Unknown),
        1 => Ok(found.into_iter().next().expect("one match")),
        _ => Err(HandleError::Ambiguous),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> Uuid {
        Uuid::parse_str(text).expect("uuid")
    }

    #[test]
    fn a_handle_has_four_letters_and_grows_only_where_two_ids_start_alike() {
        let alone = id("0b1c2d3e-0000-4000-8000-000000000001");
        let first = id("a3f20000-0000-4000-8000-000000000001");
        let near = id("a3f2c000-0000-4000-8000-000000000001");
        let nearer = id("a3f2c0d0-0000-4000-8000-000000000001");
        let ids = [alone, first, near, nearer];
        let of = |id, ids: &[Uuid]| local_handle(id, ids.iter().copied()).to_string();

        assert_eq!(of(first, &[first]), "L-a3f2");
        assert_eq!(of(first, &[]), "L-a3f2", "the task need not be in the set");
        let handles = ids.map(|id| of(id, &ids));
        assert_eq!(handles, ["L-0b1c", "L-a3f20", "L-a3f2c00", "L-a3f2c0d"]);
        let mut turned = ids;
        turned.reverse();
        assert_eq!(ids.map(|id| of(id, &turned)), handles, "in any order");
        for (id, handle) in ids.into_iter().zip(&handles) {
            assert_eq!(find_by_handle(handle, ids), Ok(id), "{handle}");
        }

        // The short one no longer says which. It never turns into another task's name.
        assert_eq!(find_by_handle("L-a3f2", [first]), Ok(first));
        assert_eq!(find_by_handle("L-a3f2", ids), Err(HandleError::Ambiguous));

        // Ids that differ in their last letter only still get a handle each.
        let last = id("a3f20000-0000-4000-8000-000000000002");
        let twins = [first, last];
        assert_eq!(of(last, &twins), format!("L-{}", last.simple()));
        assert_eq!(find_by_handle(&of(last, &twins), twins), Ok(last));
    }

    #[test]
    fn a_word_is_a_handle_only_in_its_own_form() {
        let task = id("a3f20000-0000-4000-8000-000000000001");
        for word in ["L-a3f2", "l-A3F2", "L-a3f20"] {
            assert_eq!(find_by_handle(word, [task]), Ok(task), "{word}");
        }
        assert_eq!(find_by_handle("L-beef", [task]), Err(HandleError::Unknown));
        let long = format!("L-{}0", task.simple());
        for word in ["", "T12", "L-", "L-a3f", "a3f2", "~a3f2", "L-a3fg", &long] {
            let found = find_by_handle(word, [task]);
            assert_eq!(found, Err(HandleError::NotAHandle), "{word}");
        }
    }
}
