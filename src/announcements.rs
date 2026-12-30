use toml_edit::{DocumentMut, Item, Table};

use crate::delivery;
use crate::domain::{HumanStatus, TaskScope};
use crate::store::TaskStore;

pub const CATALOG_TOML: &str = include_str!("announcements/catalog.toml");
pub const CATALOG_ID_PREFIX: &str = "announce.";
pub const TITLE: &str = "What's new in tsk";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub id: u64,
    pub title: String,
    pub notes: String,
}

/// The bundled catalog, parsed on first use.
pub fn catalog() -> Result<&'static [Announcement], String> {
    static CATALOG: std::sync::OnceLock<Result<Vec<Announcement>, String>> =
        std::sync::OnceLock::new();
    CATALOG
        .get_or_init(|| parse_catalog(CATALOG_TOML))
        .as_deref()
        .map_err(Clone::clone)
}

/// Parse a catalog: `[[announcement]]` tables with exactly `id`, `title`, and `notes`.
/// Ids are positive and strictly increasing in file order, titles carry no link.
pub fn parse_catalog(toml: &str) -> Result<Vec<Announcement>, String> {
    let document: DocumentMut = toml.parse().map_err(|error| format!("catalog: {error}"))?;
    // A comment-only file is a valid empty catalog: a release with nothing to announce.
    if document.is_empty() {
        return Ok(Vec::new());
    }
    if document.len() != 1 {
        return Err("catalog: only [[announcement]] tables are allowed".to_string());
    }
    let tables = document
        .get("announcement")
        .and_then(Item::as_array_of_tables)
        .ok_or("catalog: expected [[announcement]] tables")?;
    let mut entries: Vec<Announcement> = Vec::new();
    for table in tables.iter() {
        let entry = parse_entry(table)?;
        if entries.last().is_some_and(|last| last.id >= entry.id) {
            return Err(format!("catalog: id {} must increase", entry.id));
        }
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err(
            "catalog: an empty announcement array is a mistake, delete the key".to_string(),
        );
    }
    Ok(entries)
}

fn parse_entry(table: &Table) -> Result<Announcement, String> {
    if table.len() != 3 {
        return Err("catalog: each announcement has exactly id, title, notes".to_string());
    }
    let id = table
        .get("id")
        .and_then(Item::as_integer)
        .filter(|id| *id > 0)
        .ok_or("catalog: id must be a positive integer")?;
    let text = |key: &str| {
        table
            .get(key)
            .and_then(Item::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("catalog: announcement {id} needs a non-empty {key}"))
    };
    let title = text("title")?;
    if title.contains("http") {
        return Err(format!(
            "catalog: announcement {id} title carries a link; links go in notes"
        ));
    }
    Ok(Announcement {
        id: id as u64,
        title,
        notes: text("notes")?,
    })
}

/// Whether this state dir has never held notices: an empty delivery record and no state
/// file. Freshness is the directory's history, not its current task count: an existing
/// store with zero live rows (or only soft-deleted ones) is an upgrade, and must still
/// receive bundled announcements.
/// Call before [`crate::guides::seed_on_open`] so a same-open guide write is not
/// mistaken for an upgrade from a guides-only binary.
pub fn is_fresh_install(store: &TaskStore) -> bool {
    let record = delivery::load(store.path());
    if record.announcement_watermark > 0 || !record.guides.is_empty() {
        return false;
    }
    !store.state_file().exists()
}

/// Seed the bundled catalog. Returns how many notice rows were created (0 or 1).
///
/// `fresh_install` must be computed with [`is_fresh_install`] before guide seeding.
pub fn seed_on_open(store: &TaskStore, fresh_install: bool) -> Result<usize, String> {
    seed(store, catalog()?, fresh_install)
}

fn seed(store: &TaskStore, catalog: &[Announcement], fresh_install: bool) -> Result<usize, String> {
    let Some(bundled) = catalog.last().map(|entry| entry.id) else {
        return Ok(0);
    };
    // The watermark never lowers, so a record already at or past the bundled id skips
    // the lock entirely; anything else re-derives its work from the record under it.
    if delivery::load(store.path()).announcement_watermark >= bundled {
        return Ok(0);
    }
    // The record is read and written under the store's exclusive lock beside the state
    // transition, so this process's stale record cannot overwrite a concurrent process's
    // dismissal or watermark write.
    store.locked_transition_with_delivery(|state, record| {
        if record.announcement_watermark >= bundled {
            return Ok((0, false, false));
        }
        let seen = highest_seen_announce_id(state, record.announcement_watermark);
        // Fresh installs and stores already showing this announcement take the bundled
        // watermark without a row; missed entries become one What's new notice.
        if fresh_install || seen >= bundled {
            record.announcement_watermark = bundled;
            return Ok((0, false, true));
        }
        let missed = catalog.iter().filter(|entry| entry.id > seen);
        state
            .create_notice(
                format!("{CATALOG_ID_PREFIX}{bundled}"),
                TITLE,
                Some(combined_notes(missed)),
                HumanStatus::Review,
                TaskScope::Global,
                Vec::new(),
            )
            .map_err(|error| error.to_string())?;
        record.announcement_watermark = bundled;
        Ok((1, true, true))
    })
}

fn highest_seen_announce_id(state: &crate::domain::DomainState, watermark: u64) -> u64 {
    state
        .tasks()
        .iter()
        .filter_map(|task| task.notice.as_ref())
        .filter_map(|notice| notice.catalog_id.strip_prefix(CATALOG_ID_PREFIX))
        .filter_map(|id| id.parse::<u64>().ok())
        .fold(watermark, u64::max)
}

fn combined_notes<'a>(missed: impl DoubleEndedIterator<Item = &'a Announcement>) -> String {
    missed
        .rev()
        .map(|entry| format!("## {}\n\n{}", entry.title, entry.notes))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::domain::{DomainState, ProvenanceOrigin, Task};
    use crate::guides;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_store(label: &str) -> TaskStore {
        let dir: PathBuf = std::env::temp_dir().join(format!(
            "tsk-announcements-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        TaskStore::new(dir)
    }

    fn announcement(id: u64) -> Announcement {
        Announcement {
            id,
            title: format!("Release {id}"),
            notes: format!("Notes for release {id}.\n\nChangelog: https://example.test/v{id}"),
        }
    }

    fn announced(state: &DomainState) -> Vec<&Task> {
        state
            .tasks()
            .iter()
            .filter(|task| {
                task.notice
                    .as_ref()
                    .is_some_and(|notice| notice.catalog_id.starts_with(CATALOG_ID_PREFIX))
            })
            .map(|task| &**task)
            .collect()
    }

    fn set_watermark(store: &TaskStore, watermark: u64) {
        let mut record = delivery::load(store.path());
        record.announcement_watermark = watermark;
        delivery::save(store.path(), &record).expect("save record");
    }

    #[test]
    fn the_bundled_catalog_parses_and_ends_with_a_changelog_link() {
        let entries = catalog().expect("bundled catalog");
        for entry in entries {
            assert!(
                entry
                    .notes
                    .contains("Changelog: https://github.com/smarzban/tsk/"),
                "{}",
                entry.id
            );
            assert!(!entry.notes.ends_with('\n'));
        }
    }

    /// The bundled catalog as the release with entry `id` ships it.
    fn bundled_up_to(id: u64) -> &'static [Announcement] {
        let catalog = catalog().expect("bundled catalog");
        let at = catalog.iter().position(|entry| entry.id == id);
        &catalog[..=at.expect("a bundled entry")]
    }

    #[test]
    fn the_multi_machine_release_reaches_a_board_that_had_the_one_before() {
        let store = temp_store("multi-machine");
        store.save(&DomainState::new()).expect("write store");
        set_watermark(&store, 8);
        assert!(!is_fresh_install(&store));
        let release = bundled_up_to(9);
        assert_eq!(seed(&store, release, false), Ok(1));

        let state = store.load().expect("load");
        let rows = announced(&state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, TITLE);
        assert_eq!(rows[0].status, HumanStatus::Review);
        assert_eq!(rows[0].notice.as_ref().unwrap().catalog_id, "announce.9");
        let entry = release.last().expect("entry 9");
        assert_eq!(
            rows[0].notes.as_deref(),
            Some(format!("## {}\n\n{}", entry.title, entry.notes).as_str()),
            "entry 9 alone: this board has seen the ones before"
        );
        assert_eq!(delivery::load(store.path()).announcement_watermark, 9);

        assert_eq!(seed(&store, release, false), Ok(0));
        assert_eq!(announced(&store.load().expect("reload")).len(), 1);
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn the_multi_machine_release_is_no_news_to_a_fresh_install() {
        let store = temp_store("multi-machine-fresh");
        assert_eq!(seed(&store, bundled_up_to(9), true), Ok(0));
        assert!(!store.state_file().exists(), "no row was saved");
        assert_eq!(delivery::load(store.path()).announcement_watermark, 9);
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn the_multi_machine_notice_names_each_part_of_the_release() {
        let entry = bundled_up_to(9).last().expect("entry 9");
        for part in [
            "`tsk serve --tailscale-serve`",
            "`tsk serve pair --name laptop --role owner`",
            "`tsk join <address>`",
            "`tsk join --ssh sam@studio`",
            "`read-only`",
            "`worker`",
            "`editor`",
            "`owner`",
            "`L-a3f2`",
            "`tsk sync`",
            "`tsk sync resolve`",
            "**settle sync conflict…**",
            "`tsk join <address> --home work`",
            "`tsk home list`",
            "`work:T12`",
            "`tsk list --all-homes`",
            "`tsk sync --all-homes`",
            "`shift+H`",
            "`!e devbox`",
            "`--env devbox`",
            "`tsk runner start`",
            "`tsk approve T12`",
            "**approve launch**",
            "`tsk.json.v8`",
            "`tsk setup`",
            "`tsk update`",
        ] {
            assert!(entry.notes.contains(part), "{part}");
        }
        assert!(entry
            .notes
            .ends_with("Changelog: https://github.com/smarzban/tsk/blob/main/CHANGELOG.md"));
    }

    #[test]
    fn a_fresh_install_takes_the_bundled_watermark_and_no_announcement_row() {
        let store = temp_store("fresh");
        assert!(is_fresh_install(&store));
        assert_eq!(guides::seed_on_open(&store), Ok(4));
        assert_eq!(
            seed(&store, &[announcement(1), announcement(2)], true),
            Ok(0)
        );
        let state = store.load().expect("load");
        assert_eq!(state.tasks().iter().filter(|t| t.is_notice()).count(), 4);
        assert!(announced(&state).is_empty());
        let record = delivery::load(store.path());
        assert_eq!(record.announcement_watermark, 2);
        assert_eq!(record.guides.len(), 4, "the guide marks survive");
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn an_existing_store_with_no_tasks_is_an_upgrade_and_still_gets_the_announcement() {
        let store = temp_store("empty-store");
        // A store file with zero tasks is a real installation that happens to be empty:
        // taking the fresh-install watermark here would silence every later upgrade.
        store.save(&DomainState::new()).expect("write empty store");
        assert!(
            !is_fresh_install(&store),
            "an existing file is an upgrade, not a fresh install"
        );

        let catalog = [announcement(1), announcement(2)];
        assert_eq!(seed(&store, &catalog, false), Ok(1));
        assert_eq!(announced(&store.load().expect("load")).len(), 1);
        assert_eq!(delivery::load(store.path()).announcement_watermark, 2);
        assert_eq!(seed(&store, &catalog, false), Ok(0));
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_store_with_only_soft_deleted_tasks_is_an_upgrade_and_still_gets_the_announcement() {
        let store = temp_store("trashed-only");
        let mut state = DomainState::new();
        let id = state
            .create(
                "deleted long ago",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        state.soft_delete(id).expect("soft delete");
        store.save(&state).expect("write store");
        assert!(
            !is_fresh_install(&store),
            "soft-deleted-only rows are an upgrade, not a fresh install"
        );
        assert_eq!(
            seed(&store, &[announcement(1), announcement(2)], false),
            Ok(1)
        );
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn upgrading_from_guides_only_seeds_whats_new_for_bundled_entries() {
        let store = temp_store("guides-upgrade");
        assert_eq!(guides::seed_on_open(&store), Ok(4));
        assert_eq!(delivery::load(store.path()).announcement_watermark, 0);
        assert!(
            !is_fresh_install(&store),
            "guides already delivered means this is an upgrade"
        );
        let catalog = [announcement(1), announcement(2)];
        assert_eq!(seed(&store, &catalog, false), Ok(1));
        let state = store.load().expect("load");
        let rows = announced(&state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].notice.as_ref().unwrap().catalog_id, "announce.2");
        assert!(rows[0]
            .notes
            .as_deref()
            .is_some_and(|notes| notes.contains("Release 2") && notes.contains("Release 1")));
        assert_eq!(delivery::load(store.path()).announcement_watermark, 2);
        assert_eq!(seed(&store, &catalog, false), Ok(0));
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn two_missed_entries_become_one_notice_newest_first_and_a_second_open_adds_none() {
        let store = temp_store("missed");
        set_watermark(&store, 1);
        let catalog = [announcement(1), announcement(2), announcement(3)];
        assert_eq!(seed(&store, &catalog, false), Ok(1));
        let state = store.load().expect("load");
        let rows = announced(&state);
        assert_eq!(rows.len(), 1);
        let row = rows[0];
        assert_eq!(row.title, TITLE);
        assert_eq!(row.status, HumanStatus::Review);
        assert_eq!(row.scope, TaskScope::Global);
        assert_eq!(row.board_identifier(), Some("N1".to_string()));
        assert_eq!(row.notice.as_ref().unwrap().catalog_id, "announce.3");
        assert_eq!(
            row.notes.as_deref(),
            Some(
                "## Release 3\n\nNotes for release 3.\n\nChangelog: https://example.test/v3\n\n\
                 ## Release 2\n\nNotes for release 2.\n\nChangelog: https://example.test/v2"
            )
        );
        assert_eq!(delivery::load(store.path()).announcement_watermark, 3);

        assert_eq!(seed(&store, &catalog, false), Ok(0));
        assert_eq!(announced(&store.load().expect("reload")).len(), 1);
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_gap_in_ids_still_combines_everything_above_the_watermark() {
        let store = temp_store("gap");
        set_watermark(&store, 1);
        assert_eq!(
            seed(
                &store,
                &[announcement(1), announcement(3), announcement(5)],
                false
            ),
            Ok(1)
        );
        let state = store.load().expect("load");
        let notes = announced(&state)[0].notes.clone().unwrap();
        assert!(notes.starts_with("## Release 5\n"));
        assert!(notes.contains("## Release 3\n"));
        assert!(!notes.contains("Release 1"));
        assert_eq!(delivery::load(store.path()).announcement_watermark, 5);
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_dismissed_notice_never_comes_back_even_after_it_leaves_the_store() {
        let store = temp_store("dismiss");
        set_watermark(&store, 1);
        let catalog = [announcement(1), announcement(2)];
        assert_eq!(seed(&store, &catalog, false), Ok(1));
        let mut state = store.load().expect("load");
        let id = announced(&state)[0].id;
        state.complete(id).expect("complete");
        store.save(&state).expect("save");
        delivery::record_dismissed_notices(&store, state.tasks()).expect("record");
        assert!(delivery::load(store.path()).guides.contains("announce.2"));

        store.save(&DomainState::new()).expect("forget the row");
        assert_eq!(seed(&store, &catalog, false), Ok(0));
        assert!(announced(&store.load().expect("reload")).is_empty());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_lost_record_is_rebuilt_from_the_store_and_only_newer_entries_are_delivered() {
        let store = temp_store("lost");
        set_watermark(&store, 1);
        assert_eq!(
            seed(&store, &[announcement(1), announcement(2)], false),
            Ok(1)
        );
        fs::remove_file(store.path().join(delivery::DELIVERY_FILE)).expect("lose record");

        assert_eq!(
            seed(&store, &[announcement(1), announcement(2)], false),
            Ok(0)
        );
        assert_eq!(delivery::load(store.path()).announcement_watermark, 2);
        assert_eq!(announced(&store.load().expect("load")).len(), 1);

        fs::remove_file(store.path().join(delivery::DELIVERY_FILE)).expect("lose again");
        let newer = [announcement(1), announcement(2), announcement(3)];
        assert_eq!(seed(&store, &newer, false), Ok(1));
        let state = store.load().expect("reload");
        let rows = announced(&state);
        assert_eq!(rows.len(), 2);
        let notes = rows[1].notes.clone().unwrap();
        assert!(notes.contains("Release 3") && !notes.contains("Release 2"));
        assert_eq!(delivery::load(store.path()).announcement_watermark, 3);
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_bad_catalog_fails_to_parse() {
        let good = "[[announcement]]\nid = 1\ntitle = \"a\"\nnotes = \"b\"\n";
        assert_eq!(parse_catalog(good).map(|c| c.len()), Ok(1));
        assert_eq!(
            parse_catalog("# nothing to announce\n").map(|c| c.len()),
            Ok(0)
        );
        let bad = [
            ("not toml", "[[announcement]\n"),
            ("no entries", "announcement = []\n"),
            (
                "missing id",
                "[[announcement]]\ntitle = \"a\"\nnotes = \"b\"\n",
            ),
            (
                "zero id",
                "[[announcement]]\nid = 0\ntitle = \"a\"\nnotes = \"b\"\n",
            ),
            (
                "string id",
                "[[announcement]]\nid = \"1\"\ntitle = \"a\"\nnotes = \"b\"\n",
            ),
            (
                "empty notes",
                "[[announcement]]\nid = 1\ntitle = \"a\"\nnotes = \"  \"\n",
            ),
            (
                "unknown key",
                "[[announcement]]\nid = 1\ntitle = \"a\"\nnotes = \"b\"\nversion = \"x\"\n",
            ),
            (
                "link in title",
                "[[announcement]]\nid = 1\ntitle = \"see https://x\"\nnotes = \"b\"\n",
            ),
            (
                "ids out of order",
                "[[announcement]]\nid = 2\ntitle = \"a\"\nnotes = \"b\"\n\
                 [[announcement]]\nid = 1\ntitle = \"c\"\nnotes = \"d\"\n",
            ),
            (
                "duplicate id",
                "[[announcement]]\nid = 1\ntitle = \"a\"\nnotes = \"b\"\n\
                 [[announcement]]\nid = 1\ntitle = \"c\"\nnotes = \"d\"\n",
            ),
            (
                "stray top-level key",
                "title = \"x\"\n[[announcement]]\nid = 1\ntitle = \"a\"\nnotes = \"b\"\n",
            ),
        ];
        for (label, toml) in bad {
            assert!(parse_catalog(toml).is_err(), "{label} should fail");
        }
    }
}
