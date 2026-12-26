//! `L-<hex>`: what a task is called before the board has numbered it.
//!
//! The letters are the start of the task's id, so every machine that has the task gives it the
//! same name, and no shell reads anything into it.

use std::collections::BTreeSet;

use uuid::Uuid;

const PREFIX: &str = "L-";
/// How many letters of the id a handle has at least.
const SHORTEST: usize = 4;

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
pub fn local_handle(id: Uuid, ids: impl IntoIterator<Item = Uuid>) -> String {
    let own = id.simple().to_string();
    let shared = ids
        .into_iter()
        .filter(|other| *other != id)
        .map(|other| {
            let other = other.simple().to_string();
            let same = own.bytes().zip(other.bytes());
            same.take_while(|(a, b)| a == b).count()
        })
        .max()
        .unwrap_or(0);
    format!("{PREFIX}{}", &own[..SHORTEST.max(shared + 1)])
}

/// The one task of `ids` that `word` names, in any case. A handle that was unique when it was
/// given may be [`Ambiguous`](HandleError::Ambiguous) later, and never names another task.
pub fn find_by_handle(
    word: &str,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<Uuid, HandleError> {
    let word = word.to_ascii_lowercase();
    let letters = word
        .strip_prefix("l-")
        .filter(|letters| (SHORTEST..=32).contains(&letters.len()))
        .filter(|letters| letters.bytes().all(|letter| letter.is_ascii_hexdigit()))
        .ok_or(HandleError::NotAHandle)?;
    let found: BTreeSet<Uuid> = ids
        .into_iter()
        .filter(|id| id.simple().to_string().starts_with(letters))
        .collect();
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
        let of = |id, ids: &[Uuid]| local_handle(id, ids.iter().copied());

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
