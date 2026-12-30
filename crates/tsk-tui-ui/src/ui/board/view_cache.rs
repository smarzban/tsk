//! Memoized queue view and visible row order for one board.
//!
//! The queue view is a pure function of the snapshot and a handful of session fields; the
//! visible rows add the fold state. Both used to be rebuilt by every caller, several times a
//! frame and on every keypress. The cache keeps the last result with the exact inputs it was
//! built from and hands out a shared copy while those inputs are unchanged. The key compares
//! the inputs themselves rather than counters bumped at each write site, so a new write site
//! cannot leave a stale view behind. Debug builds recompute on every hit and assert equality.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::ops::Deref;
use std::path::PathBuf;
use std::rc::Rc;

use uuid::Uuid;

use crate::ui::queue::{
    BoardFilter, DeskFilter, EnvFilter, GroupBy, ProjectSort, QueueView, SortBy,
};

use super::model::{BoardLocation, ProjectsView};

/// The session inputs a queue view is built from, besides the snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ViewInputs {
    pub snapshot: u64,
    pub this_repo: Option<PathBuf>,
    pub location: BoardLocation,
    pub projects_view: ProjectsView,
    pub drawer_open: bool,
    pub filter: BoardFilter,
    pub desk_filter: DeskFilter,
    pub viewed: EnvFilter,
    pub search_query: String,
    pub group: GroupBy,
    pub sort: SortBy,
    pub project_sort: ProjectSort,
    /// The board is one of the list of all Homes, which leaves notices out.
    pub is_on_all: bool,
}

/// Borrowed form of [`ViewInputs`], built on every lookup without allocating.
#[derive(Debug, Clone, Copy)]
pub(super) struct ViewInputsRef<'a> {
    pub snapshot: u64,
    pub this_repo: Option<&'a PathBuf>,
    pub location: &'a BoardLocation,
    pub projects_view: &'a ProjectsView,
    pub drawer_open: bool,
    pub filter: &'a BoardFilter,
    pub desk_filter: &'a DeskFilter,
    pub viewed: &'a EnvFilter,
    pub search_query: &'a str,
    pub group: GroupBy,
    pub sort: SortBy,
    pub project_sort: ProjectSort,
    /// The board is one of the list of all Homes, which leaves notices out.
    pub is_on_all: bool,
}

impl ViewInputsRef<'_> {
    fn matches(&self, key: &ViewInputs) -> bool {
        self.snapshot == key.snapshot
            && self.this_repo == key.this_repo.as_ref()
            && *self.location == key.location
            && *self.projects_view == key.projects_view
            && self.drawer_open == key.drawer_open
            && *self.filter == key.filter
            && *self.desk_filter == key.desk_filter
            && *self.viewed == key.viewed
            && self.search_query == key.search_query
            && self.group == key.group
            && self.sort == key.sort
            && self.project_sort == key.project_sort
            && self.is_on_all == key.is_on_all
    }

    fn to_owned(self) -> ViewInputs {
        ViewInputs {
            snapshot: self.snapshot,
            this_repo: self.this_repo.cloned(),
            location: self.location.clone(),
            projects_view: self.projects_view.clone(),
            drawer_open: self.drawer_open,
            filter: self.filter.clone(),
            desk_filter: self.desk_filter.clone(),
            viewed: self.viewed.clone(),
            search_query: self.search_query.to_string(),
            group: self.group,
            sort: self.sort,
            project_sort: self.project_sort,
            is_on_all: self.is_on_all,
        }
    }
}

/// The fold state the visible rows add on top of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FoldInputs {
    pub archived_collapsed: bool,
    pub inbox_collapsed: bool,
    pub folded: BTreeSet<Uuid>,
}

/// Selectable row ids in paint order, with each id's first position.
#[derive(Debug, PartialEq, Eq)]
struct VisibleRows {
    ids: Vec<Uuid>,
    positions: HashMap<Uuid, usize>,
}

/// A shared, read-only list of the selectable rows the current lens paints. Derefs to the id
/// slice; [`Self::contains`] and [`Self::position`] answer by hash instead of scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleIds(Rc<VisibleRows>);

impl VisibleIds {
    pub(super) fn new(ids: Vec<Uuid>) -> Self {
        let mut positions = HashMap::with_capacity(ids.len());
        for (index, id) in ids.iter().enumerate() {
            positions.entry(*id).or_insert(index);
        }
        Self(Rc::new(VisibleRows { ids, positions }))
    }

    /// Whether `id` is one of the rows.
    pub fn contains(&self, id: &Uuid) -> bool {
        self.0.positions.contains_key(id)
    }

    /// The first position of `id`.
    pub fn position(&self, id: Uuid) -> Option<usize> {
        self.0.positions.get(&id).copied()
    }
}

impl Deref for VisibleIds {
    type Target = [Uuid];

    fn deref(&self) -> &[Uuid] {
        &self.0.ids
    }
}

impl PartialEq<Vec<Uuid>> for VisibleIds {
    fn eq(&self, other: &Vec<Uuid>) -> bool {
        self.0.ids == *other
    }
}

impl<const N: usize> PartialEq<[Uuid; N]> for VisibleIds {
    fn eq(&self, other: &[Uuid; N]) -> bool {
        self.0.ids == other
    }
}

impl IntoIterator for VisibleIds {
    type Item = Uuid;
    type IntoIter = std::vec::IntoIter<Uuid>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.ids.clone().into_iter()
    }
}

/// The last view and visible rows a board computed, keyed by the inputs that built them.
#[derive(Debug, Default, Clone)]
pub(super) struct DerivedViewCache {
    view: RefCell<Option<(ViewInputs, Rc<QueueView>)>>,
    rows: RefCell<Option<(ViewInputs, FoldInputs, VisibleIds)>>,
    /// How many times a view was actually built, for tests that count recomputation.
    view_builds: Cell<u64>,
}

impl DerivedViewCache {
    /// The cached view for `inputs`, or the one `build` makes, which is then cached.
    pub(super) fn view(
        &self,
        inputs: ViewInputsRef<'_>,
        build: impl Fn() -> QueueView,
    ) -> Rc<QueueView> {
        if let Some((key, view)) = self.view.borrow().as_ref() {
            if inputs.matches(key) {
                #[cfg(debug_assertions)]
                assert_eq!(
                    **view,
                    build(),
                    "cached queue view diverged from a fresh build for unchanged inputs"
                );
                return Rc::clone(view);
            }
        }
        let view = Rc::new(build());
        self.view_builds.set(self.view_builds.get() + 1);
        *self.view.borrow_mut() = Some((inputs.to_owned(), Rc::clone(&view)));
        view
    }

    /// The cached visible rows for `inputs` and `fold`, or the ones `build` makes.
    pub(super) fn rows(
        &self,
        inputs: ViewInputsRef<'_>,
        archived_collapsed: bool,
        inbox_collapsed: bool,
        folded: &BTreeSet<Uuid>,
        build: impl Fn() -> Vec<Uuid>,
    ) -> VisibleIds {
        if let Some((key, fold, rows)) = self.rows.borrow().as_ref() {
            if inputs.matches(key)
                && fold.archived_collapsed == archived_collapsed
                && fold.inbox_collapsed == inbox_collapsed
                && fold.folded == *folded
            {
                #[cfg(debug_assertions)]
                assert_eq!(
                    rows.0.ids,
                    build(),
                    "cached visible rows diverged from a fresh build for unchanged inputs"
                );
                return rows.clone();
            }
        }
        let rows = VisibleIds::new(build());
        *self.rows.borrow_mut() = Some((
            inputs.to_owned(),
            FoldInputs {
                archived_collapsed,
                inbox_collapsed,
                folded: folded.clone(),
            },
            rows.clone(),
        ));
        rows
    }

    /// How many views this cache has built.
    #[cfg(test)]
    pub(super) fn view_builds(&self) -> u64 {
        self.view_builds.get()
    }
}
