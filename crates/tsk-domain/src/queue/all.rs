//! One list for the boards of several Homes. Each board is queried by itself, on its own tasks and with
//! its own names, and only what came of that is put in one order here. Two Homes may have a task with the
//! very same id and number, so a row is known by its Home as well.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::SystemTime;

use uuid::Uuid;

use super::{
    sort_key, GroupBy, QueueGroup, QueueView, SectionKind, SortBy, StatusCounts,
    ARCHIVED_HEADER_ROW_ID, INBOX_HEADER_ROW_ID,
};
use crate::domain::Task;
use crate::scope::ProjectNames;

/// A row of the list of all Homes: a task or a header, and whose it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HomeRow {
    pub home: Uuid,
    pub id: Uuid,
}

/// The board of one Home, as it was queried.
pub struct HomeQueue<'a> {
    pub home: Uuid,
    pub view: &'a QueueView,
    pub tasks: &'a [Arc<Task>],
    pub names: &'a ProjectNames<'a>,
}

/// A sub-group of one Home. Those of two Homes are never one, whatever they are called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeGroup {
    pub home: Uuid,
    pub group: QueueGroup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllSection {
    pub kind: SectionKind,
    pub rows: Vec<HomeRow>,
    pub count: usize,
    pub empty_hint: bool,
    pub groups: Vec<HomeGroup>,
}

/// The sections of all boards in one list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AllQueue {
    pub sections: Vec<AllSection>,
    pub counts: StatusCounts,
    pub group: GroupBy,
}

/// The order of the sections, which is that of each board.
const SECTIONS: [SectionKind; 6] = [
    SectionKind::NeedsYou,
    SectionKind::InMotion,
    SectionKind::OnDeck,
    SectionKind::Inbox,
    SectionKind::Done,
    SectionKind::Archived,
];

/// Where a row goes among those of other Homes: by the rule that its own board sorts the section by.
/// What is equal by that goes by its Home and then its id, so the list never jumps.
type RowKey = (
    (bool, String),
    Option<Reverse<SystemTime>>,
    Option<SystemTime>,
    SystemTime,
    HomeRow,
);

fn row_key(
    kind: SectionKind,
    sort: SortBy,
    task: &Task,
    names: &ProjectNames<'_>,
    home: Uuid,
) -> RowKey {
    // The drawer keeps its own order.
    let sort = match kind {
        SectionKind::Done | SectionKind::Archived => SortBy::Recent,
        _ => sort,
    };
    let changed = task.status_changed_at();
    let (newest, oldest) = match kind {
        SectionKind::OnDeck => (None, Some(changed)),
        SectionKind::Inbox => (None, None),
        _ => (Some(Reverse(changed)), None),
    };
    let row = HomeRow { home, id: task.id };
    (
        sort_key(task, sort, names),
        newest,
        oldest,
        task.created_at,
        row,
    )
}

/// Put the sections of `boards` in one list, their rows by `sort`.
pub fn merge_boards(boards: &[HomeQueue<'_>], sort: SortBy) -> AllQueue {
    let by_id: Vec<HashMap<Uuid, &Task>> = boards
        .iter()
        .map(|board| board.tasks.iter().map(|task| (task.id, &**task)).collect())
        .collect();
    let mut all = AllQueue {
        group: boards
            .first()
            .map(|board| board.view.group)
            .unwrap_or_default(),
        ..AllQueue::default()
    };
    for board in boards {
        all.counts.in_motion += board.view.counts.in_motion;
        all.counts.done += board.view.counts.done;
        all.counts.need += board.view.counts.need;
    }
    for kind in SECTIONS {
        let mut rows: Vec<RowKey> = Vec::new();
        let mut groups: Vec<(Reverse<Option<SystemTime>>, HomeGroup)> = Vec::new();
        let (mut count, mut is_there) = (0, false);
        for (board, by_id) in boards.iter().zip(&by_id) {
            let sections = board.view.sections.iter();
            for section in sections.filter(|section| section.kind == kind) {
                is_there = true;
                count += section.count;
                let tasks = section.task_ids.iter().filter_map(|id| by_id.get(id));
                rows.extend(tasks.map(|task| row_key(kind, sort, task, board.names, board.home)));
                groups.extend(section.groups.iter().map(|group| {
                    let of_group = group.task_ids.iter().filter_map(|id| by_id.get(id));
                    let hottest = of_group.map(|task| task.status_changed_at()).max();
                    let group = HomeGroup {
                        home: board.home,
                        group: group.clone(),
                    };
                    (Reverse(hottest), group)
                }));
            }
        }
        // A board says that nothing is on deck only while nothing needs you there either. Here that holds
        // for all of them together.
        let needs_you = all
            .sections
            .iter()
            .any(|section| section.kind == SectionKind::NeedsYou);
        if !is_there || count == 0 && needs_you {
            continue;
        }
        rows.sort();
        groups.sort_by(|(hot, a), (other, b)| {
            let by_label = || a.group.label.cmp(&b.group.label);
            hot.cmp(other)
                .then_with(by_label)
                .then_with(|| a.home.cmp(&b.home))
        });
        let groups: Vec<HomeGroup> = groups.into_iter().map(|(_, group)| group).collect();
        let rows = match groups.is_empty() {
            true => rows.into_iter().map(|(.., row)| row).collect(),
            false => groups.iter().flat_map(HomeGroup::rows).collect(),
        };
        all.sections.push(AllSection {
            kind,
            rows,
            count,
            empty_hint: count == 0,
            groups,
        });
    }
    all
}

impl HomeGroup {
    pub fn header(&self) -> HomeRow {
        HomeRow {
            home: self.home,
            id: self.group.header_id,
        }
    }

    fn rows(&self) -> impl Iterator<Item = HomeRow> + '_ {
        let row = |id: &Uuid| HomeRow {
            home: self.home,
            id: *id,
        };
        self.group.task_ids.iter().map(row)
    }
}

impl AllSection {
    /// Whose row the one header of this section is: a board has to have the section, or its cursor could not
    /// rest there.
    fn header_home(&self) -> Option<Uuid> {
        self.rows.first().map(|row| row.home)
    }
}

impl AllQueue {
    /// The rows the cursor may rest on, in order. `folded` says whether a Home has the sub-group folded.
    pub fn visible_rows(
        &self,
        archived_collapsed: bool,
        inbox_collapsed: bool,
        folded: impl Fn(HomeRow) -> bool,
    ) -> Vec<HomeRow> {
        let mut out = Vec::new();
        for section in &self.sections {
            let header = match section.kind {
                SectionKind::Archived => Some((ARCHIVED_HEADER_ROW_ID, archived_collapsed)),
                SectionKind::Inbox => Some((INBOX_HEADER_ROW_ID, inbox_collapsed)),
                _ => None,
            };
            if let (Some((id, is_collapsed)), Some(home)) = (header, section.header_home()) {
                out.push(HomeRow { home, id });
                if is_collapsed {
                    continue;
                }
            }
            if section.groups.is_empty() {
                out.extend(section.rows.iter().copied());
            }
            for group in &section.groups {
                out.push(group.header());
                if !folded(group.header()) {
                    out.extend(group.rows());
                }
            }
        }
        out
    }
}

/// The row to go to from `from`, which was one of `before` and is none of `now`: the one that was nearest
/// to it. A task goes before a header, as the cursor was on a task.
pub fn nearest_row(from: HomeRow, before: &[HomeRow], now: &[HomeRow]) -> Option<HomeRow> {
    let left: BTreeSet<HomeRow> = now.iter().copied().collect();
    let at = before.iter().position(|row| *row == from);
    let near = |accepts: &dyn Fn(&HomeRow) -> bool| {
        let at = at?;
        let far = at.max(before.len().saturating_sub(at + 1));
        (1..=far).find_map(|by| {
            let up = at.checked_sub(by).and_then(|at| before.get(at));
            let mut both = [up, before.get(at + by)].into_iter().flatten();
            both.find(|row| left.contains(row) && accepts(row)).copied()
        })
    };
    let is_task = |row: &HomeRow| !super::is_fold_header_id(row.id);
    near(&is_task)
        .or_else(|| near(&|_| true))
        .or_else(|| first_row(now))
}

/// The first task of `rows`, else the first header.
pub fn first_row(rows: &[HomeRow]) -> Option<HomeRow> {
    let is_task = |row: &&HomeRow| !super::is_fold_header_id(row.id);
    rows.iter().find(is_task).or(rows.first()).copied()
}

#[cfg(test)]
mod tests {
    use super::super::{query_board_in, BoardFilter, BoardLens, DeskFilter, EnvFilter};
    use super::*;
    use crate::domain::{DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
    use crate::placement::Placement;
    use std::collections::BTreeMap;

    const PERSONAL: Uuid = Uuid::from_u128(1);
    const WORK: Uuid = Uuid::from_u128(2);

    fn state(titles: &[(&str, HumanStatus)]) -> DomainState {
        let mut state = DomainState::new();
        for (title, status) in titles {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create(*title, None, TaskScope::Global, origin, None);
            let id = made.expect("task");
            if *status != HumanStatus::Open {
                state.change_status(&[id], *status, false).expect("status");
            }
        }
        state
    }

    fn view(state: &DomainState, drawer: bool, query: &str) -> QueueView {
        let (filter, desk) = (BoardFilter::default(), DeskFilter::default());
        let (placement, envs) = (Placement::default(), EnvFilter::All);
        let none = BTreeSet::new();
        let lens = BoardLens::Desk;
        query_board_in(
            state.tasks(),
            &none,
            None,
            lens,
            drawer,
            &filter,
            &desk,
            query,
            &placement,
            &envs,
        )
    }

    fn merged(
        boards: &[(Uuid, &DomainState)],
        sort: SortBy,
        drawer: bool,
        query: &str,
    ) -> AllQueue {
        let titles = BTreeMap::new();
        let names = ProjectNames::new(&titles);
        let views: Vec<QueueView> = boards
            .iter()
            .map(|(_, it)| view(it, drawer, query))
            .collect();
        let boards: Vec<HomeQueue<'_>> = boards
            .iter()
            .zip(&views)
            .map(|((home, state), view)| HomeQueue {
                home: *home,
                view,
                tasks: state.tasks(),
                names: &names,
            })
            .collect();
        merge_boards(&boards, sort)
    }

    fn kinds(all: &AllQueue) -> Vec<(SectionKind, usize)> {
        all.sections.iter().map(|it| (it.kind, it.count)).collect()
    }

    /// The very same task in two Homes is two rows, always in the same order.
    #[test]
    fn the_same_task_of_two_homes_is_two_rows_in_one_order() {
        let same = state(&[("one", HumanStatus::Started), ("two", HumanStatus::Open)]);
        for sort in SortBy::ALL {
            let all = merged(&[(PERSONAL, &same), (WORK, &same)], sort, false, "");
            let other_way = merged(&[(WORK, &same), (PERSONAL, &same)], sort, false, "");
            assert_eq!(all, other_way);
            assert_eq!(
                kinds(&all),
                [
                    (SectionKind::InMotion, 2),
                    (SectionKind::OnDeck, 2),
                    (SectionKind::Inbox, 2)
                ]
            );
            for section in all.sections.iter().filter(|it| !it.rows.is_empty()) {
                let homes: Vec<Uuid> = section.rows.iter().map(|row| row.home).collect();
                assert_eq!(homes, [PERSONAL, WORK], "{:?}", section.kind);
                assert_eq!(section.rows[0].id, section.rows[1].id);
            }
        }
    }

    /// Each section keeps the order that a board has it in, whoever the rows are of.
    #[test]
    fn rows_of_two_homes_go_by_the_rule_of_their_section() {
        let first = state(&[("b", HumanStatus::Started), ("d", HumanStatus::Open)]);
        let second = state(&[("a", HumanStatus::Started), ("c", HumanStatus::Open)]);
        let title = |row: &HomeRow| {
            let state = if row.home == PERSONAL {
                &first
            } else {
                &second
            };
            state.get(row.id).expect("task").title.clone()
        };
        let of = |all: &AllQueue, kind| -> Vec<String> {
            let mut sections = all.sections.iter();
            let section = sections.find(|it| it.kind == kind).expect("section");
            section.rows.iter().map(title).collect()
        };
        let boards = [(PERSONAL, &first), (WORK, &second)];
        let recent = merged(&boards, SortBy::Recent, false, "");
        // The newest change first in motion, the oldest capture first in the inbox.
        assert_eq!(of(&recent, SectionKind::InMotion), ["a", "b"]);
        assert_eq!(of(&recent, SectionKind::Inbox), ["d", "c"]);
        let by_title = merged(&boards, SortBy::Title, false, "");
        assert_eq!(of(&by_title, SectionKind::Inbox), ["c", "d"]);
    }

    /// Nothing is on deck only when that is so in every Home, and nothing needs anybody.
    #[test]
    fn an_empty_board_says_so_only_when_all_of_them_are() {
        let (empty, busy) = (state(&[]), state(&[("one", HumanStatus::Ready)]));
        let blocked = state(&[("one", HumanStatus::Blocked)]);
        let hints = |boards: &[(Uuid, &DomainState)]| {
            let all = merged(boards, SortBy::Recent, false, "");
            all.sections.iter().any(|section| section.empty_hint)
        };
        assert!(hints(&[(PERSONAL, &empty), (WORK, &empty)]));
        assert!(!hints(&[(PERSONAL, &empty), (WORK, &busy)]));
        assert!(!hints(&[(PERSONAL, &empty), (WORK, &blocked)]));
        let nothing = merged(
            &[(PERSONAL, &busy), (WORK, &busy)],
            SortBy::Recent,
            false,
            "no such",
        );
        assert_eq!(nothing.sections, []);
    }

    #[test]
    fn the_nearest_row_may_be_of_another_home_and_is_a_task_if_there_is_one() {
        let row = |home, id: u128| HomeRow {
            home,
            id: Uuid::from_u128(id),
        };
        let inbox = HomeRow {
            home: PERSONAL,
            id: INBOX_HEADER_ROW_ID,
        };
        let before = [row(PERSONAL, 7), row(WORK, 7), inbox, row(PERSONAL, 8)];
        // The same id in the other Home is another row.
        assert_eq!(
            nearest_row(before[1], &before, &[before[0], before[3]]),
            Some(before[0])
        );
        assert_eq!(
            nearest_row(before[0], &before, &[before[1], inbox]),
            Some(before[1])
        );
        assert_eq!(
            nearest_row(before[3], &before, &[inbox, before[0]]),
            Some(before[0])
        );
        assert_eq!(nearest_row(before[3], &before, &[inbox]), Some(inbox));
        assert_eq!(nearest_row(before[3], &before, &[]), None);
    }
}
