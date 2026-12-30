use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use ratatui_core::buffer::Buffer;
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::text::Line;

use crate::ui::queue::{GroupBy, NavTab, ProjectRow, QueueView};

use super::chrome::*;
use super::header_verbs::*;
use super::overlays::*;
use super::primitives::*;
use super::projects_index::*;
use super::row::*;
use super::task_page::*;
use super::types::*;

#[cfg(test)]
static NO_TITLES: BTreeMap<String, String> = BTreeMap::new();

use super::*;
use crate::ui::tier;
use ratatui_core::backend::TestBackend;
use ratatui_core::terminal::Terminal;

fn plain(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect::<String>()
}

const fn verb(key: &'static str, label: &'static str, shed: u8) -> VerbEntry<'static> {
    VerbEntry { key, label, shed }
}

/// A started row's board bar: open · four status verbs · help.
const STARTED_BAR: &[VerbEntry<'static>] = &[
    verb("enter", "open", 0),
    verb("d", "done", 1),
    verb("n", "next", 1),
    verb("o", "inbox", 1),
    verb("b", "block", 1),
    verb("?", "help", 0),
];

#[test]
fn a_narrow_verb_bar_drops_whole_entries_rightmost_first_and_keeps_essentials() {
    let bar = |budget: usize, width: u16| {
        let (line, hits) = paint_verb_bar(STARTED_BAR, budget, width, true);
        let indices: Vec<usize> = hits.iter().map(|(index, _, _)| *index).collect();
        (plain(&line), indices)
    };
    assert_eq!(
        bar(7, 120).0,
        " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ctrl+b block · ? help"
    );
    // The compact budget sheds `block`, not `? help`.
    assert_eq!(
        bar(5, 120),
        (
            " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ? help".to_string(),
            vec![0, 1, 2, 3, 5]
        )
    );
    // Hits keep the declared index, so a click on `? help` still opens Help.
    assert_eq!(
        bar(7, 40),
        (
            " enter open · ctrl+d done · ? help".to_string(),
            vec![0, 1, 5]
        )
    );
    let (_, hits) = paint_verb_bar(STARTED_BAR, 7, 40, true);
    assert_eq!(hits.last(), Some(&(5, 28, 6)));
}

#[test]
fn commands_sits_before_help_stays_through_sheds_and_drops_first_when_essentials_overflow() {
    const BAR: &[VerbEntry<'static>] = &[
        verb("enter", "open", 0),
        verb("d", "done", 1),
        verb("n", "next", 1),
        verb("o", "inbox", 1),
        verb("b", "block", 1),
        COMMANDS_VERB,
        verb("?", "help", 0),
    ];
    let bar = |budget: usize, width: u16| plain(&paint_verb_bar(BAR, budget, width, true).0);
    assert_eq!(
        bar(7, 120),
        " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ctrl+b block · : commands · ? help"
    );
    // The compact budget and a narrow row shed status verbs, never `: commands`.
    assert_eq!(
        bar(5, 120),
        " enter open · ctrl+d done · ctrl+n next · : commands · ? help"
    );
    assert_eq!(bar(7, 33), " enter open · : commands · ? help");
    // Below the essentials: `: commands` goes before `? help`, then the separators.
    assert_eq!(bar(7, 32), " enter open · ? help");
    assert_eq!(bar(7, 19), "enter open ? help");
    assert_eq!(bar(7, 16), "enter open");
    // A seat shed only to make room for `: commands` comes back once it goes: the armed
    // undo bar on a group header keeps `← fold` at 44 columns.
    const HEADER: &[VerbEntry<'static>] = &[
        verb("u", "undo", 0),
        verb("enter", "open", 0),
        verb("←", "fold", 1),
        verb("+", "add", 1),
        COMMANDS_VERB,
        verb("?", "help", 0),
    ];
    assert_eq!(
        plain(&paint_verb_bar(HEADER, 7, 44, true).0),
        " ctrl+u undo · enter open · ← fold · ? help"
    );
    // A click on `: commands` names its declared entry.
    let (_, hits) = paint_verb_bar(BAR, 7, 33, true);
    let indices: Vec<usize> = hits.iter().map(|(index, _, _)| *index).collect();
    assert_eq!(indices, vec![0, 5, 6]);
}

#[test]
fn essentials_too_wide_for_their_row_shed_padding_then_trailing_entries_never_a_cut() {
    const EDIT: &[VerbEntry<'static>] = &[
        verb("shift+enter", "save", 0),
        verb("tab", "next", 1),
        verb("esc", "cancel", 0),
    ];
    let bar = |width: u16| plain(&paint_verb_bar(EDIT, 7, width, false).0);
    assert_eq!(bar(30), " shift+enter save · esc cancel");
    // Below the essentials: the padding and ` · ` go first.
    assert_eq!(bar(29), "shift+enter save esc cancel");
    assert_eq!(bar(27), "shift+enter save esc cancel");
    // Then trailing entries go whole; a label is never cut.
    assert_eq!(bar(26), "shift+enter save");
    assert_eq!(bar(15), "");
}

#[test]
fn a_placeholder_drops_trailing_hints_whole() {
    let hints = "title…   !p project · !t thread · !a assignee · !b base · !d due";
    assert_eq!(fit_placeholder(hints, 64), hints);
    // The last hint goes first, whole.
    assert_eq!(
        fit_placeholder(hints, 63),
        "title…   !p project · !t thread · !a assignee · !b base"
    );
    // The 41-column quick-add line leaves 39 cells after its prompt glyph.
    assert_eq!(
        fit_placeholder(hints, 39),
        "title…   !p project · !t thread"
    );
    assert_eq!(fit_placeholder(hints, 19), "title…   !p project");
    assert_eq!(fit_placeholder("thread…", 40), "thread…");
}

#[test]
fn a_card_legend_fits_inside_its_borders_with_a_blank_cell_before_the_right_one() {
    // `  ↑↓ move · enter run · esc close` is 33 cells; a 35-cell card holds it whole,
    // its last two cells a blank and the right border.
    let (line, hits) = modal_legend_line(PALETTE_FOOTER, 35);
    assert_eq!(plain(&line), "  ↑↓ move · enter run · esc close");
    assert_eq!(hits, vec![(0, 2, 7), (1, 12, 9), (2, 24, 9)]);
    // One cell narrower sheds `↑↓ move` whole.
    let (line, hits) = modal_legend_line(PALETTE_FOOTER, 34);
    assert_eq!(plain(&line), "  enter run · esc close");
    assert_eq!(hits, vec![(1, 2, 9), (2, 14, 9)]);
}

#[test]
fn a_row_label_flows_dim_after_the_title_at_every_width_and_never_truncates() {
    fn row(title: &str, selected: bool) -> TaskRowPaint<'_> {
        TaskRowPaint {
            glyph: "○",
            identifier: Some("T3"),
            title,
            selected,
            marked: false,
            title_bold: false,
            dim: false,
        }
    }
    let texts = |lines: &[TaskRowLine]| -> Vec<String> {
        lines
            .iter()
            .map(|line| plain(&line.line).trim_end().to_string())
            .collect()
    };
    for width in [40, 60, 80, 120] {
        let geo = tier::resolve(width, 24);
        // A short title carries the label two cells after its last word, dim.
        let short = paint_labelled_task_row_lines(
            &row("Short title", true),
            &geo,
            0,
            false,
            Some("#release · tsk"),
        );
        assert_eq!(
            texts(&short),
            vec!["▸ ○ T3 Short title  #release · tsk"],
            "width {width}"
        );
        let label = short[0].line.spans.last().expect("label span");
        assert_eq!(label.content.as_ref(), "  #release · tsk");
        assert_eq!(label.style, style_dim());

        // A wrapped title keeps every cell, and the label is still painted in full.
        let long_title = "word ".repeat(20);
        let wrapped = paint_task_row_lines(&row(&long_title, true), &geo, 0, false);
        let labelled = paint_labelled_task_row_lines(
            &row(&long_title, true),
            &geo,
            0,
            false,
            Some("#release · herdr-file-viewer"),
        );
        let all = texts(&labelled).join("\n");
        assert!(!all.contains('…'), "width {width}: {all}");
        assert!(
            all.replace('\n', " ").contains("#release ·"),
            "width {width}: {all}"
        );
        for (index, line) in texts(&wrapped).iter().enumerate() {
            assert!(
                texts(&labelled)[index].starts_with(line.as_str()),
                "width {width}: a label never changes how the title wraps"
            );
        }
    }
    // A label that does not fit after the title's last line starts the next line at
    // the title's indent.
    let geo = tier::resolve(40, 24);
    let lines = paint_labelled_task_row_lines(
        &row("A title that fills the row now", false),
        &geo,
        0,
        false,
        Some("#release · atlas"),
    );
    assert_eq!(
        texts(&lines),
        vec![
            "  ○ T3 A title that fills the row now",
            "       #release · atlas"
        ]
    );

    // A label longer than the title room wraps like a title, every cell kept, each
    // line at the title's indent and inside the row.
    // 38 cells: one line at the row width, two at the title room.
    let label = "#release-candidate-x · herdr-viewer-ab";
    let lines =
        paint_labelled_task_row_lines(&row("Short title", false), &geo, 0, false, Some(label));
    let painted = texts(&lines);
    assert_eq!(painted[0], "  ○ T3 Short title");
    let tail: Vec<&str> = painted[1..].iter().map(|line| line.as_str()).collect();
    assert!(tail.len() > 1, "the label itself wraps: {painted:?}");
    for line in &tail {
        assert!(line.starts_with("       ") && !line[7..].starts_with(' '));
        assert!(display_width(line) <= 38, "inside the row: {line:?}");
    }
    assert_eq!(
        tail.iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" "),
        label,
        "the whole label survives"
    );
}

fn paint_to_buffer(line: Line<'static>, width: u16) -> Buffer {
    let backend = TestBackend::new(width, 1);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            ratatui_core::widgets::Widget::render(&line, area, frame.buffer_mut());
        })
        .expect("draw");
    terminal.backend().buffer().clone()
}

#[test]
fn narrow_selector_reserves_desk_and_projects_tabs() {
    let view = QueueView {
        sections: vec![],
        counts: crate::ui::queue::StatusCounts::default(),
        projects: vec![],
        group: GroupBy::None,
    };
    let model = QueueFrameModel {
        all: None,
        tasks: &[],
        project_titles: &NO_TITLES,
        project_title_edit: None,
        title_edit_path: None,
        view: &view,
        selection_id: None,
        marked_ids: BTreeSet::new(),
        nav: NavPaint {
            home: None,
            active: NavTab::ProjectBoard,
            slot2_label: "x".repeat(32),
            slot2_project: true,
            chip: None,
            layout: None,
        },
        surface: BoardSurface::Projects,
        thread_labels: false,
        show_project_meta: false,
        assignee_labels: true,
        messages_hidden: false,
        projects: &[],
        projects_index: false,
        projects_cursor: 0,
        search_query: "",
        search_pinned: false,
        summary: None,
        context: " projects".to_string(),
        has_update_notice: false,
        reserve_context: None,
        status_message: None,
        status_undo_offset: None,
        status_undo_width: None,
        verb_items: &[],
        now: SystemTime::UNIX_EPOCH,
        overlay: QueueOverlay::None,
        detail_open: None,
        row_reply: None,
        list_scroll: 0,
        follow_list: false,
        archived_collapsed: true,
        archived_header_selected: false,
        inbox_collapsed: false,
        inbox_header_selected: false,
        rows_dim: false,
        folded_groups: BTreeSet::new(),
        env: Default::default(),
    };
    let (line, hits) = paint_selector_row(&model, &tier::resolve(40, 24));
    let text = plain(&line);
    assert!(text.contains("desk"));
    assert!(text.contains("projects"));
    assert!(
        text.contains('▾'),
        "project tab must retain its chevron: {text}"
    );
    assert!(display_width(&text) <= 40);
    for (target, x, width) in hits {
        assert!(
            x.saturating_add(width) <= 40,
            "{target:?} overflows selector"
        );
    }
}

fn selector_model(active: NavTab) -> QueueFrameModel<'static> {
    static VIEW: std::sync::OnceLock<QueueView> = std::sync::OnceLock::new();
    let view = VIEW.get_or_init(|| QueueView {
        sections: vec![],
        counts: crate::ui::queue::StatusCounts::default(),
        projects: vec![],
        group: GroupBy::None,
    });
    QueueFrameModel {
        all: None,
        tasks: &[],
        project_titles: &NO_TITLES,
        project_title_edit: None,
        title_edit_path: None,
        view,
        selection_id: None,
        marked_ids: BTreeSet::new(),
        nav: NavPaint {
            home: None,
            active,
            slot2_label: "tsk".to_string(),
            slot2_project: true,
            chip: None,
            layout: None,
        },
        surface: BoardSurface::Desk,
        thread_labels: false,
        show_project_meta: false,
        assignee_labels: true,
        messages_hidden: false,
        projects: &[],
        projects_index: false,
        projects_cursor: 0,
        search_query: "",
        search_pinned: false,
        summary: None,
        context: " desk".to_string(),
        has_update_notice: false,
        reserve_context: None,
        status_message: None,
        status_undo_offset: None,
        status_undo_width: None,
        verb_items: &[],
        now: SystemTime::UNIX_EPOCH,
        overlay: QueueOverlay::None,
        detail_open: None,
        row_reply: None,
        list_scroll: 0,
        follow_list: false,
        archived_collapsed: true,
        archived_header_selected: false,
        inbox_collapsed: false,
        inbox_header_selected: false,
        rows_dim: false,
        folded_groups: BTreeSet::new(),
        env: Default::default(),
    }
}

#[test]
fn active_tab_underlines_the_word_not_its_padding() {
    let (line, _) = paint_selector_row(&selector_model(NavTab::Desk), &tier::resolve(78, 24));
    let text = plain(&line);
    assert!(
        text.contains(" desk "),
        "padding around the word stays for hits: {text:?}"
    );
    let underlined: String = line
        .spans
        .iter()
        .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(underlined, "desk");
    for span in &line.spans {
        if span.content.as_ref().chars().all(|ch| ch == ' ') {
            assert!(
                !span.style.add_modifier.contains(Modifier::UNDERLINED),
                "padding must not be underlined: {span:?}"
            );
        }
    }
}

#[test]
fn active_project_tab_underlines_the_name_not_the_chevron() {
    let (line, _) = paint_selector_row(
        &selector_model(NavTab::ProjectBoard),
        &tier::resolve(78, 24),
    );
    let text = plain(&line);
    assert!(
        text.contains('▾'),
        "project tab keeps its chevron: {text:?}"
    );
    let underlined: String = line
        .spans
        .iter()
        .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(underlined, "tsk");
    for span in &line.spans {
        if span.content.contains('▾') || span.content.contains('▸') {
            assert!(
                !span.style.add_modifier.contains(Modifier::UNDERLINED),
                "chevron must not be underlined: {span:?}"
            );
        }
        if span.content.as_ref().chars().all(|ch| ch == ' ') {
            assert!(
                !span.style.add_modifier.contains(Modifier::UNDERLINED),
                "space around the chevron must not be underlined: {span:?}"
            );
        }
    }
}

#[test]
fn index_status_path_is_escaped_and_rows_carry_only_the_basename() {
    let unsafe_path = "/tmp/\u{1b}]52;clipboard\u{7}/repo".to_string();
    let projects = vec![
        ProjectRow {
            path: unsafe_path.clone(),
            needs_you: 0,
            in_motion: 0,
            on_deck: 1,
            done: 0,
            threads: Vec::new(),
            current: false,
        },
        ProjectRow {
            path: "/other/repo".into(),
            needs_you: 0,
            in_motion: 0,
            on_deck: 1,
            done: 0,
            threads: Vec::new(),
            current: false,
        },
    ];
    let view = QueueView {
        sections: vec![],
        counts: crate::ui::queue::StatusCounts::default(),
        projects: projects.clone(),
        group: GroupBy::None,
    };
    let model = QueueFrameModel {
        all: None,
        tasks: &[],
        project_titles: &NO_TITLES,
        project_title_edit: None,
        title_edit_path: None,
        view: &view,
        selection_id: None,
        marked_ids: BTreeSet::new(),
        nav: NavPaint {
            home: None,
            active: NavTab::Projects,
            slot2_label: "select project".into(),
            slot2_project: false,
            chip: None,
            layout: None,
        },
        surface: BoardSurface::Projects,
        thread_labels: false,
        show_project_meta: false,
        assignee_labels: true,
        messages_hidden: false,
        projects: &projects,
        projects_index: true,
        projects_cursor: 0,
        search_query: "",
        search_pinned: false,
        summary: None,
        context: " projects".to_string(),
        has_update_notice: false,
        reserve_context: None,
        status_message: None,
        status_undo_offset: None,
        status_undo_width: None,
        verb_items: &[],
        now: SystemTime::UNIX_EPOCH,
        overlay: QueueOverlay::None,
        detail_open: None,
        row_reply: None,
        list_scroll: 0,
        follow_list: false,
        archived_collapsed: true,
        archived_header_selected: false,
        inbox_collapsed: false,
        inbox_header_selected: false,
        rows_dim: false,
        folded_groups: BTreeSet::new(),
        env: Default::default(),
    };
    // The status row paints the selected path, escaped.
    let idle = idle_context(&model);
    let (line, _) = paint_status_line(None, None, None, &idle, 200, None);
    let text = plain(&line);
    assert!(text.contains("\\u{001b}]52;clipboard\\u{0007}"), "{text}");
    assert!(!text.contains('\u{1b}'));

    let mut update_model = model.clone();
    update_model.context = "v0.8.0 available, run tsk update".into();
    update_model.has_update_notice = true;
    assert_eq!(
        idle_context(&update_model),
        "v0.8.0 available, run tsk update"
    );

    // Rows never paint the path, and the basename stays clean at every width.
    for width in [40, 60, 79, 100, 120, 200] {
        let names = crate::scope::ProjectNames::untitled();
        let text = plain(&paint_project_row(&model, &names, 0, false, width, model.env.any()).0);
        assert!(!text.contains("clipboard"), "{width}: {text}");
        assert!(!text.contains('\u{1b}'), "{width}: {text}");
        assert!(text.contains("repo"), "{width}: {text}");
    }
}

#[test]
fn steps_start_two_rows_after_the_notes_block() {
    let layout = page_content_layout(1, 3, 0, 16);
    assert_eq!(layout.steps_start, 3);

    let layout = page_content_layout(5, 3, 0, 16);
    assert_eq!(layout.steps_start, 7);
}

#[test]
fn the_paper_trail_follows_the_steps_after_one_blank_row() {
    let layout = page_content_layout(1, 3, 0, 16);
    assert_eq!((layout.trail_start, layout.total_rows), (8, 8));
    let layout = page_content_layout(1, 3, 4, 16);
    assert_eq!((layout.trail_start, layout.total_rows), (8, 13));
}

#[test]
fn the_live_gutter_is_dim_and_the_title_beside_it_is_not() {
    let geo = tier::resolve(40, 24);
    let row = TaskRowPaint {
        glyph: "■",
        identifier: Some("T12"),
        title: "A title long enough to wrap onto continuation lines at forty columns",
        selected: false,
        marked: false,
        title_bold: false,
        dim: false,
    };
    let lines = paint_task_row_lines(&row, &geo, 0, true);
    assert!(lines.len() > 1);
    for line in &lines[1..] {
        let line = &line.line;
        assert!(plain(line).starts_with("    │   "), "{:?}", plain(line));
        let gutter = line.spans.iter().find(|span| span.content == "│").unwrap();
        assert!(gutter.style.add_modifier.contains(Modifier::DIM));
        let title = line.spans.last().unwrap();
        assert!(
            !title.style.add_modifier.contains(Modifier::DIM),
            "{title:?}"
        );
    }
}

#[test]
fn task_titles_use_full_width_with_two_cells_at_right_edge() {
    let geo = tier::resolve(80, 24);
    let room = geo.row_width as usize - 8 - 2;
    let title = "X".repeat(room + 1);
    for selected in [false, true] {
        let row = TaskRowPaint {
            glyph: "○",
            identifier: Some("T28"),
            title: &title,
            selected,
            marked: false,
            title_bold: false,
            dim: false,
        };
        let lines = paint_task_row_lines(&row, &geo, 0, false);
        assert_eq!(lines.len(), 2);
        assert_eq!(plain(&lines[0].line).matches('X').count(), room);
        assert!(!plain(&lines[0].line).contains("public-launch"));
        assert!(lines
            .iter()
            .all(|line| line.line.width() <= geo.row_width as usize - 2));
    }
}

#[test]
fn rendered_lines_are_display_width_bounded_for_standard_and_compact_budgets() {
    for (width, height) in [(80, 24), (120, 30), (77, 24), (48, 18), (40, 10), (1, 1)] {
        let geo = tier::resolve(width, height);
        for title in [
            "".to_string(),
            "ok".into(),
            "a title with spaces".into(),
            "很长的标题需要换行处理".repeat(3),
            "x".repeat(200),
            "safe\u{1b}]52;clipboard\u{7}payload".into(),
        ] {
            for selected in [false, true] {
                let row = TaskRowPaint {
                    glyph: "◓",
                    identifier: None,
                    title: &title,
                    selected,
                    marked: false,
                    title_bold: selected,
                    dim: false,
                };
                for line in paint_task_row_lines(&row, &geo, 0, false) {
                    assert!(
                        line.line.width() <= geo.row_width as usize,
                        "{width}x{height} overflow"
                    );
                }
                assert!(
                    paint_bounded_line(&title, geo.row_width, style_bold()).width()
                        <= geo.row_width as usize
                );
            }
        }
    }
}

#[test]
fn task_identifier_is_dimmed_without_underline() {
    let geo = tier::resolve(80, 24);
    let line = paint_task_row(
        &TaskRowPaint {
            glyph: "○",
            identifier: Some("T30"),
            title: "copy this",
            selected: false,
            marked: false,
            title_bold: false,
            dim: false,
        },
        &geo,
    );
    let identifier = line
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "T30")
        .expect("identifier span");
    assert!(identifier.style.add_modifier.contains(Modifier::DIM));
    assert!(!identifier.style.add_modifier.contains(Modifier::UNDERLINED));

    let selected = paint_task_row(
        &TaskRowPaint {
            glyph: "○",
            identifier: Some("T30"),
            title: "copy this",
            selected: true,
            marked: false,
            title_bold: false,
            dim: false,
        },
        &geo,
    );
    let identifier = selected
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "T30")
        .expect("selected identifier span");
    assert!(identifier.style.add_modifier.contains(Modifier::DIM));
    assert!(!identifier.style.add_modifier.contains(Modifier::REVERSED));
    assert!(!identifier.style.add_modifier.contains(Modifier::UNDERLINED));
}

#[test]
fn frame_escape_scan_finds_no_sgr_color_codes_only_bold_dim_underline_reverse() {
    // Scanner accepts mono SGR and rejects color SGR.
    assert_no_color_sgr("plain text");
    assert_no_color_sgr("\u{1b}[1mbold\u{1b}[0m \u{1b}[2mdim\u{1b}[0m");
    assert_no_color_sgr("\u{1b}[4munder\u{1b}[0m \u{1b}[7mrev\u{1b}[0m");
    assert_no_color_sgr("\u{1b}[1;2;4;7mcombo\u{1b}[22;24;27m");
    // Backend cleanup resets default fg, bg, and underline color after mono styles.
    assert_no_color_sgr("\u{1b}[1mbold\u{1b}[22m\u{1b}[2mdim\u{1b}[39m\u{1b}[49m\u{1b}[59m");

    let color_samples = [
        "\u{1b}[31mred\u{1b}[0m",
        "\u{1b}[42mgreen-bg\u{1b}[0m",
        "\u{1b}[38;5;196m256\u{1b}[0m",
        "\u{1b}[48;2;1;2;3mrgb-bg\u{1b}[0m",
        "\u{1b}[91mbright\u{1b}[0m",
        "\u{1b}[3mitalic-not-mono\u{1b}[0m",
    ];
    for sample in color_samples {
        assert!(
            find_color_sgr(sample).is_some(),
            "scanner must reject color/non-mono SGR in {sample:?}"
        );
    }

    // Painted rows use only mono modifiers and leave colors reset.
    let geo = tier::resolve(80, 24);
    let variants = [
        TaskRowPaint {
            glyph: "○",
            identifier: None,
            title: "plain row",
            selected: false,
            marked: false,
            title_bold: false,
            dim: false,
        },
        TaskRowPaint {
            glyph: "▲",
            identifier: None,
            title: "bold title",
            selected: false,
            marked: false,
            title_bold: true,
            dim: false,
        },
        TaskRowPaint {
            glyph: "◓",
            identifier: None,
            title: "selected row",
            selected: true,
            marked: false,
            title_bold: false,
            dim: false,
        },
    ];

    for row in variants {
        let line = paint_task_row(&row, &geo);
        for span in &line.spans {
            assert!(
                span.style.fg.is_none(),
                "span fg must be unset, got {:?}",
                span.style.fg
            );
            assert!(
                span.style.bg.is_none(),
                "span bg must be unset, got {:?}",
                span.style.bg
            );
            let extra = span.style.add_modifier.difference(MONO_MODIFIERS);
            assert!(extra.is_empty(), "span has non-mono modifiers {extra:?}");
        }

        let buffer = paint_to_buffer(line, geo.row_width);
        assert_buffer_mono(&buffer);

        // Bounded lines with each mono style also stay color-free.
        for style in [
            style_plain(),
            style_bold(),
            style_dim(),
            style_underline(),
            style_reverse(),
            style_reverse_dim(),
            style_reverse_bold(),
        ] {
            let bounded = paint_bounded_line("chrome · label", geo.row_width, style);
            let buf = paint_to_buffer(bounded, geo.row_width);
            assert_buffer_mono(&buf);
        }
    }

    // strip_color must erase an incoming colored style.
    let cleaned = strip_color(
        Style::default()
            .fg(Color::Red)
            .bg(Color::Blue)
            .add_modifier(Modifier::BOLD | Modifier::ITALIC),
    );
    assert!(cleaned.fg.is_none());
    assert!(cleaned.bg.is_none());
    assert_eq!(cleaned.add_modifier, Modifier::BOLD);
}

/// Whose board it is, and what is left out of it, are both told at any width.
#[test]
fn the_home_and_the_filter_each_keep_a_place_in_the_header() {
    let mut model = selector_model(NavTab::Desk);
    model.nav.home = Some(HomePaint {
        label: "personal-office1".into(),
        is_closed: false,
    });
    model.nav.chip = Some(NavChipPaint {
        label: "#thread-of-the-year @assignee".into(),
        kind: NavChipKind::ThreadFilter,
        optional: false,
    });
    for width in [40, 60, 100, 140] {
        let row = paint_selector_row(&model, &tier::resolve(width, 24));
        let wraps = selector_chip_wraps(&model, width);
        let rows: Vec<_> = match wraps {
            true => paint_selector_chip(&model, width),
            false => vec![row],
        };
        for target in [QueueHitTarget::NavHome, QueueHitTarget::NavChip] {
            let hits = rows.iter().flat_map(|(_, hits)| hits);
            let hit = hits.filter(|(hit, ..)| *hit == target).count();
            assert!(hit > 0, "{width}: no {target:?}");
        }
        let text: String = rows.iter().map(|(line, _)| line.to_string()).collect();
        for word in ["personal-office1", "#thread-of-the-year", "@assignee"] {
            assert!(text.contains(word), "{width}: {word} not in {text}");
        }
        for (line, _) in &rows {
            assert!(line.width() <= usize::from(width), "{width}: {line}");
        }
    }
}
