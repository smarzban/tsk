use std::collections::BTreeSet;

use crate::delivery;
use crate::domain::{HumanStatus, TaskScope};
use crate::store::TaskStore;

#[derive(Debug, Clone, Copy)]
pub struct Guide {
    pub catalog_id: &'static str,
    pub title: &'static str,
    pub notes: &'static str,
    pub status: HumanStatus,
    pub steps: &'static [(&'static str, bool)],
}

pub const CATALOG: [Guide; 5] = [
    Guide {
        catalog_id: "guide.welcome",
        title: "Welcome to tsk, start here",
        notes: "Hi. This is your board. Every task you make lives here. Take a minute with this one.\n\
                \n\
                **Three tabs, always**\n\
                - `1` is your desk. It shows anything that needs you or is in motion, from every project, plus the ready and open tasks that belong to no project.\n\
                - `2` is one project. Press `p` to pick it.\n\
                - `3` lists every project. `Enter` on a row opens that project's board. On a terminal 110 columns or wider, moving the cursor previews the project beside the list and `→` makes that preview live.\n\
                \n\
                **Three sections, decided by status**\n\
                - **NEEDS YOU** holds `blocked` and `review` tasks that wait on you. This task is in review, so it sits here until you act on it.\n\
                - **IN MOTION** holds `started` tasks, and blocks and reviews that wait on someone else.\n\
                - **ON DECK** holds picked `ready` tasks first, then the expanded `inbox` of `open` tasks. New tasks land in the inbox.\n\
                - `done` tasks leave the board for the drawer. Press `d` to open it, `d` again to close it.\n\
                \n\
                **Moving around**\n\
                - `j` and `k` or the arrows move the selection. `Enter` opens a task, `Esc` comes back.\n\
                - `/` searches whatever the tab shows. `Enter` pins the filter, `Esc` clears it.\n\
                - Status keys use Ctrl, so a stray letter never changes anything. `ctrl+s` starts, `ctrl+n` picks a task for ready, `ctrl+o` sends it to the inbox, and `ctrl+d` finishes.\n\
                - `ctrl+b` opens a card to block a task, `ctrl+r` one to send it to review. On a task in review, `ctrl+r` takes it back to ready.\n\
                - `ctrl+u` undoes the last change.",
        status: HumanStatus::Review,
        steps: &[
            ("Open this task with Enter", true),
            ("Press Esc, then 1, 2, and 3 to visit each tab", false),
            ("Press ctrl+r and watch this task move to ON DECK", false),
        ],
    },
    Guide {
        catalog_id: "guide.tasks",
        title: "Make a task, open it, check off steps",
        notes: "A task holds a title, notes (the description), and steps. You set its status yourself. Optionally put it on a thread to group related work, and file it under a project (or leave it on your desk).\n\
                \n\
                **Make one**\n\
                - Press `+`, type a title, press `Enter`. It lands in the ON DECK inbox as `open`.\n\
                - Press `ctrl+n` when you pick it for the ready queue.\n\
                - Press `Tab` instead of `Enter` to open the full page first. There you can add notes, steps, a thread, a project, and a due day before you save.\n\
                - Type `!p name` in the title to file it under a project the board already knows, by its title or folder name. A full path to an existing folder, like `!p ~/code/widget`, adds a new one. Bare `!p` keeps it on your desk.\n\
                - Type `!t release` in the title to tag it with the thread `release`. Threads group related work, also across projects. Press `t` on the board to filter by one.\n\
                - Type `!d 2026-11-30` in the title to give it a due day.\n\
                - Typing any `!` token (`!p`, `!t`, `!a`, `!e`, `!b`, or `!w`) opens an inline name list that completes projects, threads, assignees, machines, branches, and tasks as you type.\n\
                \n\
                **Read one**\n\
                - `→` peeks at the notes under the task. `←` or `Esc` closes the peek.\n\
                - `Enter` opens the full page. `Esc` comes back.\n\
                - On a terminal 110 columns or wider there is no peek. `→` slides the task page open beside the board, `→` again gives it more room, and `←` slides it back.\n\
                \n\
                **Change one**\n\
                - On the page, `ctrl+e` edits the title, then `Tab` moves to notes. `shift+Enter` saves.\n\
                - `Enter` on a step checks it. The `+ step` row at the bottom adds one.\n\
                - Steps never finish a task. Check every step below and this task stays `started` until you press `ctrl+d`. You decide when work is done.\n\
                - While a task is started, blocked, or in review, its row shows how many steps are done, such as `steps 1/4`.\n\
                - Live rows with a due day show `due Mar 15` or `overdue Mar 15`, adding the year when different. Done tasks omit it.",
        status: HumanStatus::Started,
        steps: &[
            ("Press Enter on this step to check it", false),
            ("Check this one too", false),
            ("Notice the task is still started", false),
            ("Press + and add a task of your own", false),
        ],
    },
    Guide {
        catalog_id: "guide.cli-agents",
        title: "The command line, and how agents use it",
        notes: "Everything on this board is also a command. Open another terminal and try these.\n\
                \n\
                ```\n\
                tsk add -t \"Try the CLI\"\n\
                tsk list\n\
                tsk status T1 started\n\
                tsk steps T1 add \"First step\"\n\
                tsk edit T1 --notes \"Written from the CLI\"\n\
                ```\n\
                \n\
                Each task you add gets a `T` number, and commands find it by that number. Use the number `tsk list` prints for your new task in place of `T1`.\n\
                \n\
                `tsk list` shows the tasks of the project you are standing in, or your desk outside a repository. Add `--all` for every project, `--open` for the inbox, `--ready` for picked tasks, or `--json` for output another program can read.\n\
                \n\
                `tsk --help` lists every command and status. `tsk help list` explains one command: its flags, examples, and exit codes.\n\
                \n\
                **Let an agent work the board**\n\
                Run `tsk setup` once. It finds your coding agents, such as Claude Code, Codex, Pi, and Grok, and asks which tsk skills to install for each. `tsk setup claude` targets one.\n\
                \n\
                Then ask the agent in plain words. \"Add a task for each failing test.\" \"Mark T12 as review.\" `tsk guide` prints the same instructions if you want to read them yourself.\n\
                \n\
                **Hand a task to an agent**\n\
                - Agent profiles in `config.toml`, beside your tasks (`~/.tsk` on macOS and Linux), say how to launch each agent. Remove the `#` from a starter example to use it.\n\
                - Press `@` on a task to assign it to a profile.\n\
                - In Herdr or Rex, `ctrl+s` on an assigned project task starts it and launches the agent in its own Git worktree.\n\
                - When the agent blocks, press `r` on the task to answer, then `ctrl+s` to send the answer and unblock.\n\
                - When it sends work to review, mark each check with `Enter`. `ctrl+d` approves; `r` then `ctrl+s` sends it back with feedback.\n\
                - When a review waits on another agent profile, press `ctrl+w` on the task page to launch it as an independent reviewer. Sending the review back forwards its findings.\n\
                - Agents can attach links and files to a task or review, and so can you: `tsk artifacts T12 add <url>`. Press `o` or click one on the task page to open it.\n\
                \n\
                **Back up your board**\n\
                Your board is stored on its Home. Run `tsk backup setup` there: with the GitHub CLI (`gh`) logged in, it makes a private `tsk-backup` repository and pushes a copy after every save. For another git host, `tsk backup add <git-url>`. `tsk restore` brings a copy back.",
        status: HumanStatus::Ready,
        steps: &[
            ("Run tsk add -t \"Try the CLI\" in another terminal", false),
            ("Watch it appear in the ON DECK inbox", false),
            ("Run tsk status T<n> started on it", false),
        ],
    },
    Guide {
        catalog_id: "guide.environments",
        title: "One board across your machines, and several Homes",
        notes: "Use one board from your laptop and your servers. The machine that stores the board is its Home.\n\
                \n\
                **Pair another machine**\n\
                - On your Home, run `tsk serve --tailscale-serve` to offer the board on your tailnet.\n\
                - Create a one-time code with `tsk serve pair --name laptop --role owner`. Roles (`read-only`, `worker`, `editor`, `owner`) cap what each device may do.\n\
                - On the other machine (with no board of its own), run `tsk join <address>` and enter the code. Over ssh, use `tsk join --ssh sam@studio`.\n\
                \n\
                **Work offline**\n\
                - A paired machine keeps working when Home is out of reach. New tasks take temporary names like `L-a3f2` until Home numbers them.\n\
                - `tsk sync` sends queued changes and merges independent field edits. If both sides changed the same field, keep yours with `tsk sync resolve 5 --keep-mine`, Home's with `tsk sync resolve 5 --keep-home`, or choose **settle sync conflict…** in the palette.\n\
                \n\
                **Join several Homes**\n\
                - Add another Home with `tsk join <address> --home work`, and list them with `tsk home list`.\n\
                - One board holds them all: `shift+H` switches Homes, and `all` lists every Home's tasks together. Target one from the CLI with `work:T12` or `--home work`, or cover every Home with `tsk list --all-homes` and `tsk sync --all-homes`.\n\
                \n\
                **Run agents on another machine**\n\
                - Pick where a task runs with `e`, `!e devbox`, or `tsk edit T12 --env devbox`.\n\
                - Enable the runner in that machine's `config.toml` and start `tsk runner start`. It uses that machine's own profiles and asks before each action by default.\n\
                - Every remote launch needs your signature: start it on Home when your key is there, or sign with `tsk approve T12` (**approve launch** in the palette).\n\
                \n\
                Every step is at https://gettsk.sh/docs/environments/",
        status: HumanStatus::Ready,
        steps: &[
            ("Read https://gettsk.sh/docs/environments/ when you want a second machine", false),
            ("Pair another machine from this Home, then press e on a task to pick where it runs", false),
            ("On a paired machine, join a second Home and press shift+H to switch between them", false),
        ],
    },
    Guide {
        catalog_id: "guide.wrap-up",
        title: "That's the tour, clear these when you're ready",
        notes: "You know the tabs, the sections, and how a task moves between them. That is most of tsk.\n\
                \n\
                **Clear these starter tasks**\n\
                Any of these works. A cleared starter task never comes back.\n\
                - `ctrl+d` marks it done. Done tasks wait in the drawer. `d` opens and closes it.\n\
                - To clear several at once: `shift+M`, then `Space` or `shift+↑`/`shift+↓` to select them, then one `ctrl+d`.\n\
                - `ctrl+f` archives it. Archived tasks fold into a group at the end of the drawer.\n\
                - `ctrl+x` twice deletes it. `ctrl+u` brings it back if you change your mind.\n\
                \n\
                **When you forget a key**\n\
                Press `?`. Every key of every screen is on one card. The full guide is at https://gettsk.sh/docs\n\
                \n\
                **Say hello**\n\
                - Something broke, or something is missing? Tell us at https://github.com/smarzban/tsk/issues\n\
                - A star at https://github.com/smarzban/tsk helps other people find tsk.\n\
                - Say hi at https://x.com/smarzban",
        status: HumanStatus::Open,
        steps: &[
            ("Press ctrl+d on this task", false),
            ("Press d and find it in the drawer", false),
        ],
    },
];

/// Seed every guide this state dir has not delivered, then record the whole catalog as
/// delivered. Returns how many notice rows were created.
///
/// The record is read and written under the store's exclusive lock beside the state
/// transition, so this process's stale record cannot overwrite a concurrent process's
/// dismissal or watermark write. Marks only ever accumulate, so a record already naming
/// every catalog id skips the lock entirely.
pub fn seed_on_open(store: &TaskStore) -> Result<usize, String> {
    let delivered = delivery::load(store.path()).guides;
    if CATALOG
        .iter()
        .all(|guide| delivered.contains(guide.catalog_id))
    {
        return Ok(0);
    }
    store.locked_transition_with_delivery(|state, record| {
        let pending: Vec<&Guide> = CATALOG
            .iter()
            .filter(|guide| !record.guides.contains(guide.catalog_id))
            .collect();
        if pending.is_empty() {
            return Ok((0, false, false));
        }
        let present: BTreeSet<String> = state
            .tasks()
            .iter()
            .filter_map(|task| task.notice.as_ref())
            .map(|notice| notice.catalog_id.clone())
            .collect();
        let mut created = 0;
        for guide in pending
            .iter()
            .filter(|guide| !present.contains(guide.catalog_id))
        {
            state
                .create_notice(
                    guide.catalog_id,
                    guide.title,
                    Some(guide.notes.to_string()),
                    guide.status,
                    TaskScope::Global,
                    guide
                        .steps
                        .iter()
                        .map(|(text, done)| (text.to_string(), *done))
                        .collect(),
                )
                .map_err(|error| error.to_string())?;
            created += 1;
        }
        record
            .guides
            .extend(pending.iter().map(|guide| guide.catalog_id.to_string()));
        Ok((created, created > 0, true))
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::domain::{DomainState, ProvenanceOrigin, Task};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_store(label: &str) -> TaskStore {
        let dir: PathBuf = std::env::temp_dir().join(format!(
            "tsk-guides-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        TaskStore::new(dir)
    }

    fn notices(state: &DomainState) -> Vec<&Task> {
        state
            .tasks()
            .iter()
            .filter(|task| task.is_notice())
            .map(|task| &**task)
            .collect()
    }

    #[test]
    fn a_fully_delivered_record_is_read_once_and_skips_the_lock() {
        let store = temp_store("delivered-once");
        let record = delivery::DeliveryDocument {
            guides: catalog_ids(),
            ..Default::default()
        };
        delivery::save(store.path(), &record).expect("record");
        let before = delivery::loads();
        assert_eq!(seed_on_open(&store), Ok(0));
        assert_eq!(
            delivery::loads() - before,
            1,
            "one read decides every guide"
        );
        assert!(!store.state_file().exists(), "nothing was seeded or saved");
    }

    fn catalog_ids() -> BTreeSet<String> {
        CATALOG
            .iter()
            .map(|guide| guide.catalog_id.to_string())
            .collect()
    }

    fn replace_store_with_ordinary_task_only(store: &TaskStore) {
        let mut forgetting = DomainState::new();
        forgetting
            .create(
                "unrelated",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        store.save(&forgetting).expect("save");
    }

    #[test]
    fn first_open_seeds_five_desk_notices_and_a_second_open_adds_none() {
        let store = temp_store("empty");
        assert_eq!(seed_on_open(&store), Ok(CATALOG.len()));
        let state = store.load().expect("load");
        let seeded = notices(&state);
        assert_eq!(
            seeded
                .iter()
                .map(|task| task.board_identifier())
                .collect::<Vec<_>>(),
            (1..=CATALOG.len())
                .map(|n| Some(format!("N{n}")))
                .collect::<Vec<_>>()
        );
        assert!(seeded.iter().all(|task| task.scope == TaskScope::Global));
        assert!(seeded.iter().all(|task| task.number.is_none()));
        let start = seeded[0];
        assert_eq!(start.title, "Welcome to tsk, start here");
        assert_eq!(start.status, HumanStatus::Review);
        assert_eq!(
            start.steps.iter().map(|step| step.done).collect::<Vec<_>>(),
            vec![true, false, false]
        );
        assert!(start
            .notes
            .as_deref()
            .is_some_and(|notes| notes.contains("NEEDS YOU")));
        assert_eq!(delivery::load(store.path()).guides, catalog_ids());

        assert_eq!(seed_on_open(&store), Ok(0));
        assert_eq!(notices(&store.load().expect("reload")).len(), CATALOG.len());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn an_existing_store_with_ordinary_tasks_gains_guides_and_keeps_its_t_numbers() {
        let store = temp_store("existing");
        let mut state = DomainState::new();
        for title in ["first", "second"] {
            state
                .create(
                    title,
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("task");
        }
        store.save(&state).expect("save");

        assert_eq!(seed_on_open(&store), Ok(CATALOG.len()));
        let state = store.load().expect("load");
        let ordinary: Vec<Option<u64>> = state
            .tasks()
            .iter()
            .filter(|task| !task.is_notice())
            .map(|task| task.number)
            .collect();
        assert_eq!(ordinary, vec![Some(1), Some(2)]);
        assert_eq!(state.next_task_number, 3);
        assert_eq!(notices(&state).len(), CATALOG.len());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_dismissed_guide_is_not_seeded_again_even_after_it_leaves_the_store() {
        let store = temp_store("dismiss");
        assert_eq!(seed_on_open(&store), Ok(CATALOG.len()));
        let mut state = store.load().expect("load");
        let ids: Vec<uuid::Uuid> = notices(&state).iter().map(|task| task.id).collect();
        state.complete(ids[0]).expect("complete");
        state.archive_task(ids[1]).expect("archive");
        state.soft_delete(ids[2]).expect("delete");
        store.save(&state).expect("save");
        delivery::record_dismissed_notices(&store, state.tasks()).expect("record");

        replace_store_with_ordinary_task_only(&store);
        assert_eq!(seed_on_open(&store), Ok(0));
        assert!(notices(&store.load().expect("reload")).is_empty());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_lost_delivery_record_is_rebuilt_from_the_store_without_duplicates() {
        let store = temp_store("crash");
        assert_eq!(seed_on_open(&store), Ok(CATALOG.len()));
        fs::remove_file(store.path().join(delivery::DELIVERY_FILE)).expect("simulate crash");

        assert_eq!(seed_on_open(&store), Ok(0));
        let state = store.load().expect("load");
        let ids: BTreeSet<String> = notices(&state)
            .iter()
            .map(|task| task.notice.as_ref().expect("notice").catalog_id.clone())
            .collect();
        assert_eq!(
            notices(&state).len(),
            CATALOG.len(),
            "no catalog id is created twice"
        );
        assert_eq!(ids, catalog_ids());
        assert_eq!(delivery::load(store.path()).guides, catalog_ids());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn a_new_catalog_row_reaches_a_store_that_already_has_the_others() {
        let store = temp_store("partial");
        let mut record = delivery::DeliveryDocument::default();
        record.guides.extend(
            CATALOG
                .iter()
                .skip(1)
                .map(|guide| guide.catalog_id.to_string()),
        );
        delivery::save(store.path(), &record).expect("save record");

        assert_eq!(seed_on_open(&store), Ok(1));
        let state = store.load().expect("load");
        let seeded = notices(&state);
        assert_eq!(seeded.len(), 1);
        assert_eq!(
            seeded[0].notice.as_ref().map(|n| n.catalog_id.as_str()),
            Some(CATALOG[0].catalog_id)
        );
        assert_eq!(delivery::load(store.path()).guides, catalog_ids());
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn the_wrap_up_guide_says_hi_at_the_live_x_account() {
        let store = temp_store("wrap-up-x");
        assert_eq!(seed_on_open(&store), Ok(CATALOG.len()));
        let state = store.load().expect("load");
        let wrap_up = notices(&state)
            .into_iter()
            .find(|task| {
                task.notice
                    .as_ref()
                    .is_some_and(|notice| notice.catalog_id == "guide.wrap-up")
            })
            .expect("wrap-up notice");
        let notes = wrap_up.notes.as_deref().expect("notes");
        assert!(
            notes.ends_with("- Say hi at https://x.com/smarzban"),
            "{notes}"
        );
        let _ = fs::remove_dir_all(store.path());
    }

    #[test]
    fn the_cli_guide_points_at_backups() {
        assert!(CATALOG
            .iter()
            .any(|guide| guide.notes.contains("tsk backup setup")
                && guide.notes.contains("tsk restore")));
    }

    #[test]
    fn a_dedicated_multi_env_guide_covers_pairing_homes_sync_and_runners() {
        let guide = CATALOG
            .iter()
            .find(|guide| guide.catalog_id == "guide.environments")
            .expect("dedicated multi-env guide");
        assert_eq!(guide.status, HumanStatus::Ready);
        let has_serve_start = guide.notes.split('`').skip(1).step_by(2).any(|cmd| {
            cmd == "tsk serve"
                || (cmd.starts_with("tsk serve ")
                    && !cmd.starts_with("tsk serve pair")
                    && !cmd.starts_with("tsk serve devices")
                    && !cmd.starts_with("tsk serve revoke"))
        });
        assert!(has_serve_start, "missing server startup command");
        for phrase in [
            "tsk serve pair ",
            "tsk join ",
            "tsk sync",
            "tsk home ",
            "shift+H",
            "tsk runner ",
            "tsk approve ",
            "https://gettsk.sh/docs/environments/",
        ] {
            assert!(guide.notes.contains(phrase), "missing {phrase}");
        }
    }

    #[test]
    fn the_tasks_guide_covers_inline_completion_and_board_due_badges() {
        let guide = CATALOG
            .iter()
            .find(|guide| guide.catalog_id == "guide.tasks")
            .expect("tasks guide");
        for phrase in ["`!p`", "`!w`", "`due Mar 15`", "`overdue Mar 15`"] {
            assert!(guide.notes.contains(phrase), "missing {phrase}");
        }
    }

    #[test]
    fn catalog_rows_have_unique_ids_and_paintable_text() {
        let ids: BTreeSet<&str> = CATALOG.iter().map(|guide| guide.catalog_id).collect();
        assert_eq!(ids.len(), CATALOG.len());
        for guide in &CATALOG {
            assert!(
                guide.catalog_id.starts_with("guide."),
                "{}",
                guide.catalog_id
            );
            assert!(!guide.notes.ends_with('\n'), "{}", guide.catalog_id);
            assert!(
                guide.steps.iter().all(|(text, _)| !text.trim().is_empty()),
                "{}",
                guide.catalog_id
            );
        }
    }
}
