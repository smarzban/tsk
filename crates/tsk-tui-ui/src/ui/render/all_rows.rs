//! The rows of the list of all Homes. Each is built from the board of its own Home, by the painters that
//! every board has, and only then put among the others.

use std::cell::{Cell, RefCell};

use crate::scope::ProjectNames;
use crate::ui::queue::{project_row_id, GroupBy, HomeRow, QueueSection, SectionKind};
use crate::ui::tier::TierGeometry;

use super::list::{BuiltListRows, DeferredTask, HomeAt, ListRow, RowBuild, RowFlags};
use super::list_build::push_task_rows;
use super::primitives::paint_bounded_line;
use super::projects_index::{
    paint_closed_hint, paint_empty_hint, paint_group_header, paint_index_header, paint_project_row,
    paint_section_header,
};
use super::row::FrameLinks;
use super::style_dim;
use super::types::{AllFrame, BoardSurface, HomeFrame, QueueFrameModel, QueueOverlay};

/// The list as it is being built.
struct Building<'m, 'a> {
    model: &'m QueueFrameModel<'a>,
    all: &'m AllFrame<'a>,
    links: &'m [FrameLinks],
    names: Vec<ProjectNames<'a>>,
    geo: &'m TierGeometry,
    rail: bool,
    deferred: Option<&'m RefCell<Vec<DeferredTask>>>,
    reply_caret: Cell<Option<(usize, u16)>>,
    out: Vec<ListRow>,
    anchor: Option<usize>,
    selected: Option<usize>,
}

pub(super) fn build_all_rows(
    model: &QueueFrameModel<'_>,
    all: &AllFrame<'_>,
    links: &[FrameLinks],
    geo: &TierGeometry,
    rail: bool,
    deferred: Option<&RefCell<Vec<DeferredTask>>>,
) -> BuiltListRows {
    let names = all.homes.iter();
    let names = names.map(|home| ProjectNames::new(home.frame.project_titles));
    let mut building = Building {
        model,
        all,
        links,
        names: names.collect(),
        geo,
        rail,
        deferred,
        reply_caret: Cell::new(None),
        out: vec![ListRow::Blank],
        anchor: None,
        selected: None,
    };
    match model.projects_index {
        true => building.projects(),
        false => building.sections(),
    }
    let caret = building.reply_caret.get();
    (building.out, building.anchor, building.selected, caret)
}

impl<'m, 'a> Building<'m, 'a> {
    fn home(&self, row: HomeRow) -> Option<(usize, &'m HomeFrame<'a>)> {
        let mut homes = self.all.homes.iter().enumerate();
        homes.find(|(_, home)| home.home == row.home)
    }

    fn hint(&mut self, text: &str) {
        let line = paint_bounded_line(text, self.geo.row_width, style_dim());
        self.out.push(ListRow::Hint(line));
    }

    fn blank_before(&mut self) {
        if !matches!(self.out.last(), Some(ListRow::Blank)) {
            self.out.push(ListRow::Blank);
        }
    }

    /// The projects of each Home under its name. Two of the same name are of two Homes there.
    fn projects(&mut self) {
        let width = self.geo.row_width;
        let any_envs = self.all.homes.iter().any(|home| home.frame.env.any());
        let header = paint_index_header(width, any_envs);
        self.out.push(ListRow::IndexHeader(header));
        let all = self.all;
        let with_projects = all.homes.iter().enumerate();
        let mut with_projects = with_projects
            .filter(|(_, home)| !home.frame.projects.is_empty())
            .peekable();
        if with_projects.peek().is_none() {
            self.out.push(ListRow::Blank);
            return match self
                .model
                .nav
                .home
                .as_ref()
                .is_some_and(|home| home.is_closed)
            {
                true => self.out.push(ListRow::Hint(paint_closed_hint(width))),
                false => self.hint("    no projects match"),
            };
        }
        for (at, home) in with_projects {
            self.blank_before();
            let heading = paint_bounded_line(&format!(" {}", home.name), width, style_dim());
            self.out.push(ListRow::HomeHeading(heading));
            for index in 0..home.frame.projects.len() {
                let is_selected = index == home.frame.projects_cursor;
                let names = &self.names[at];
                let (line, caret) = home.scoped(|| {
                    paint_project_row(&home.frame, names, index, is_selected, width, any_envs)
                });
                let id = project_row_id(&home.frame.projects[index].path);
                let home = Some(HomeRow {
                    home: home.home,
                    id,
                });
                self.out.push(ListRow::ProjectRow { home, index, line });
                if is_selected {
                    let row = self.out.len() - 1;
                    self.selected = Some(row);
                    if let Some(column) = caret {
                        self.reply_caret.set(Some((row, column)));
                    }
                }
            }
        }
    }

    fn sections(&mut self) {
        let (model, all) = (self.model, self.all);
        let width = self.geo.row_width;
        if all.queue.sections.is_empty() && !model.search_query.trim().is_empty() {
            let query = model.search_query.trim();
            return self.hint(&format!("    no tasks match \"{query}\""));
        }
        for (at, section) in all.queue.sections.iter().enumerate() {
            let is_grouped = !section.groups.is_empty();
            let groups_by = |group| is_grouped && all.queue.group == group;
            let kind = section.kind;
            match kind {
                SectionKind::Archived => {
                    self.out.push(ListRow::Blank);
                    let (is_selected, folded) =
                        (model.archived_header_selected, model.archived_collapsed);
                    let line = paint_group_header(
                        "archived",
                        section.count,
                        width,
                        is_selected,
                        folded,
                        true,
                    );
                    self.header(ListRow::ArchivedHeader { line }, is_selected);
                    self.out.push(ListRow::Blank);
                    if folded {
                        continue;
                    }
                }
                SectionKind::Inbox => {
                    self.blank_before();
                    let (is_selected, folded) =
                        (model.inbox_header_selected, model.inbox_collapsed);
                    let line = paint_group_header(
                        "inbox",
                        section.count,
                        width,
                        is_selected,
                        folded,
                        false,
                    );
                    self.header(ListRow::InboxHeader { line }, is_selected);
                    if folded {
                        continue;
                    }
                }
                SectionKind::NeedsYou
                | SectionKind::InMotion
                | SectionKind::OnDeck
                | SectionKind::Done => {
                    self.blank_before();
                    let head = QueueSection {
                        kind,
                        project_label: None,
                        task_ids: Vec::new(),
                        count: section.count,
                        empty_hint: section.empty_hint,
                        groups: Vec::new(),
                    };
                    let line = paint_section_header(&head, width, model.surface);
                    self.out.push(ListRow::Header(kind, at, line));
                    self.out.push(ListRow::Blank);
                }
            }
            if section.empty_hint {
                let is_closed = model.nav.home.as_ref().is_some_and(|home| home.is_closed);
                self.out.push(ListRow::Hint(match is_closed {
                    true => paint_closed_hint(width),
                    false => paint_empty_hint(width),
                }));
                continue;
            }
            // What the section says already is no word of its rows.
            let is_deck = matches!(kind, SectionKind::OnDeck | SectionKind::Inbox);
            let is_archived = kind == SectionKind::Archived;
            let flags = RowFlags {
                thread_label: is_archived || model.thread_labels && !groups_by(GroupBy::Thread),
                dim: is_archived,
                project_label: model.show_project_meta
                    && !groups_by(GroupBy::Project)
                    && !(is_deck && model.surface == BoardSurface::Desk),
                in_group: is_grouped,
            };
            if !is_grouped {
                for row in &section.rows {
                    self.task(*row, flags);
                }
                continue;
            }
            for group in &section.groups {
                let header = group.header();
                let Some((_, home)) = self.home(header) else {
                    continue;
                };
                let folded = home.frame.folded_groups.contains(&header.id);
                let is_selected = home.frame.selection_id == Some(header.id);
                let label = format!("{} · {}", group.group.label, home.name);
                let count = group.group.task_ids.len();
                let line = paint_group_header(&label, count, width, is_selected, folded, true);
                let row = ListRow::GroupHeader {
                    home: Some(header.home),
                    id: header.id,
                    line,
                };
                self.header(row, is_selected);
                if !folded {
                    let home = header.home;
                    for id in &group.group.task_ids {
                        self.task(HomeRow { home, id: *id }, flags);
                    }
                }
            }
        }
    }

    fn header(&mut self, row: ListRow, is_selected: bool) {
        self.out.push(row);
        if is_selected {
            self.selected = Some(self.out.len() - 1);
        }
    }

    fn task(&mut self, row: HomeRow, flags: RowFlags) {
        let Some((at, home)) = self.home(row) else {
            return;
        };
        let frame = &home.frame;
        // The task column has it already beside a rail.
        let is_peeked = matches!(self.model.overlay, QueueOverlay::None) && !self.rail;
        let build = RowBuild {
            model: frame,
            geo: self.geo,
            rail: self.rail,
            names: &self.names[at],
            detail_target: frame.detail_open.filter(|_| is_peeked),
            reply_caret: &self.reply_caret,
            deferred: self.deferred,
            links: &self.links[at],
            home: Some(HomeAt::of(home, at)),
        };
        let (out, selected, anchor) = (&mut self.out, &mut self.selected, &mut self.anchor);
        home.scoped(|| push_task_rows(&build, row.id, out, selected, anchor, flags));
    }
}
