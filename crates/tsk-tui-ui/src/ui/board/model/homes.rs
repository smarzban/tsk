//! The Homes whose boards are open in this terminal, for the header's chip and the switcher. A board
//! knows no more of the others than their names and how they are doing. With one Home there is
//! nothing to switch, and none of this shows.

use std::rc::Rc;

use uuid::Uuid;

use super::all::AllView;
use super::filter_pickers::{ListPickerOption, ListPickerState};
use super::state::PickerReturn;
use super::WideStage;
use super::{
    BoardModel, FilterTab, ListPickerKind, ListPickerValue, DIRTY_TASK_SWITCH_REFUSAL,
    TYPED_TEXT_REFUSAL,
};

use crate::ui::terminal_text;

/// How long the board says that a card has to be answered first.
const REFUSAL_TTL: std::time::Duration = std::time::Duration::from_secs(3);

/// What the header and the switcher call the list of all Homes. No Home can have that name.
pub const ALL_HOMES: &str = "all";

/// How the board of a Home is doing here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeStatus {
    Online,
    /// Out of reach. It is the board that is kept here.
    Offline,
    /// Nobody knows yet.
    Opening,
    /// There is no board to show: it was never here, or its Home lets this machine in no more.
    Closed,
}

/// One Home of the switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeEntry {
    /// Which one it is. Its name may be another one's later.
    pub slot: Uuid,
    pub name: String,
    pub status: HomeStatus,
    /// How many changes wait here to be sent there.
    pub waiting: usize,
}

impl HomeEntry {
    /// What is not as usual about it, unless all is.
    fn trouble(&self) -> Option<&'static str> {
        match self.status {
            HomeStatus::Online => None,
            HomeStatus::Offline => Some("offline"),
            HomeStatus::Opening => Some("opening"),
            HomeStatus::Closed => Some("closed"),
        }
    }

    /// How it is doing, for its row in the switcher. That changes at any time, so nobody searches it.
    fn standing(&self) -> String {
        let mut standing = format!(" · {}", self.trouble().unwrap_or("online"));
        if self.waiting > 0 {
            standing.push_str(&format!(" · {} waiting", self.waiting));
        }
        standing
    }
}

/// What somebody chose in the switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeChoice {
    /// The list of all Homes.
    All,
    One(Uuid),
}

/// The Homes to switch between, and the one that is asked for.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct Homes {
    entries: Vec<HomeEntry>,
    pub(super) shown: Uuid,
    /// The one that somebody chose. Whoever has the boards takes it.
    chosen: Option<HomeChoice>,
    /// The one that somebody chose for a new task.
    add_to: Option<Uuid>,
    /// There is no board of the one that shows.
    is_closed: bool,
    /// This board is one of the list of all Homes.
    pub(super) is_on_all: bool,
    /// That list, on the one board that has the cursor.
    pub(super) all: Option<Rc<AllView>>,
    /// What `ctrl+u` does there now, for the palette.
    pub(super) undo: Option<String>,
}

impl Homes {
    pub(super) fn entries(&self) -> &[HomeEntry] {
        &self.entries
    }

    /// What shows, as the switcher has it.
    fn shown(&self) -> ListPickerValue {
        match self.is_on_all {
            true => ListPickerValue::AllHomes,
            false => ListPickerValue::Home(self.shown),
        }
    }
}

impl BoardModel {
    /// There are several Homes, each with its board in this terminal, and this one is `shown`.
    pub fn set_homes(&mut self, entries: &[HomeEntry], shown: Uuid) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_homes(entries, shown);
        }
        if self.homes.entries == entries && self.homes.shown == shown {
            return;
        }
        self.homes.entries = entries.to_vec();
        self.homes.shown = shown;
        if self.list_picker_kind() == Some(ListPickerKind::Home) {
            self.refresh_home_picker();
        }
        self.request_repaint();
    }

    /// The Homes changed under the open switcher: the cursor stays on the one it was on.
    fn refresh_home_picker(&mut self) {
        let was_on = self.selected_list_picker_option();
        let was_on = was_on.map(|(_, option)| option.value);
        let options = self.home_options();
        let active = active(&options, &self.homes.shown());
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.active = active;
            picker.options = options;
        }
        let visible = self.visible_list_picker_options();
        let mut visible = visible.iter();
        let still = visible.position(|(_, option)| Some(&option.value) == was_on.as_ref());
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.selected = still.unwrap_or(0);
        }
    }

    /// What the Home that shows is called, where there are several.
    pub fn home_name(&self) -> Option<String> {
        let shown = |entry: &&HomeEntry| entry.slot == self.homes.shown;
        let entry = self.homes.entries.iter().find(shown)?;
        self.has_several_homes().then(|| terminal_text(&entry.name))
    }

    /// The Home whose board this is.
    pub fn own_slot(&self) -> Uuid {
        self.homes.shown
    }

    /// This is only the place of a board that is not open, and `why`, which has the status row from now
    /// on. Nothing begins here.
    pub fn set_home_closed(&mut self, why: &str) {
        self.homes.is_closed = true;
        self.set_store_trouble(Some(why.to_string()));
    }

    /// Whether this is only the place of a board that is not open.
    pub fn is_home_closed(&self) -> bool {
        self.homes.is_closed
    }

    /// Whether there is another Home to go to.
    pub fn has_several_homes(&self) -> bool {
        self.homes.entries.len() > 1
    }

    /// Whether the list of all Homes is what is on the screen, and no page or draft of one of them alone.
    pub(in crate::ui::board) fn is_all_painted(&self) -> bool {
        let is_page = self.form.as_ref().is_some_and(super::BoardForm::is_task)
            && self.focused_surface() == super::FocusedSurface::Task;
        let is_alone = is_page && (self.wide_stage == WideStage::FullTask || !self.frame_wide());
        self.is_on_all() && !is_alone && !self.capture_draft_open()
    }

    /// What the header says of what shows: a Home, or all of them. `None` with only one.
    pub fn home_chip(&self) -> Option<String> {
        if self.is_all_painted() && self.has_several_homes() {
            let entries = self.homes.entries.iter();
            let open = |entry: &&HomeEntry| {
                matches!(entry.status, HomeStatus::Online | HomeStatus::Offline)
            };
            let (open, all) = (entries.filter(open).count(), self.homes.entries.len());
            return Some(match open == all {
                true => ALL_HOMES.to_string(),
                false => format!("{ALL_HOMES} ({open}/{all})"),
            });
        }
        let shown = |entry: &&HomeEntry| entry.slot == self.homes.shown;
        let entry = self.homes.entries.iter().find(shown)?;
        let name = terminal_text(&entry.name);
        self.has_several_homes().then(|| match entry.trouble() {
            None => name,
            Some(trouble) => format!("{name} · {trouble}"),
        })
    }

    /// Take the Home that somebody chose, here or on the project preview.
    pub fn take_chosen_home(&mut self) -> Option<HomeChoice> {
        let right = self.right_seat.as_deref_mut();
        let right = right.and_then(|right| right.homes.chosen.take());
        self.homes.chosen.take().or(right)
    }

    /// Say why this board cannot be left for another one, if so. What is half done here would be out
    /// of sight there, and a card would wait for an answer that nobody is asked for.
    pub fn refuse_home_switch(&mut self) -> bool {
        let why = if self.ui.recovery.is_some() {
            "the last save failed · retry or cancel it first"
        } else if self.typed_card().is_some() {
            TYPED_TEXT_REFUSAL
        } else if self.has_unsaved_work() {
            DIRTY_TASK_SWITCH_REFUSAL
        } else if self.is_asking() {
            // The card has the keys, and none of them takes this down.
            self.set_ephemeral_message("answer the open card first", REFUSAL_TTL);
            return true;
        } else {
            return false;
        };
        // The preview has a status row of its own while it is worked on.
        self.input_target_mut().set_message(why);
        true
    }

    /// Whether a card of this board, or of its project preview, waits for an answer.
    fn is_asking(&self) -> bool {
        let right = self.right_seat.as_deref();
        self.ui.modal.is_some() || right.is_some_and(Self::is_asking)
    }

    /// Open the switcher (`shift+H`, the header's chip, palette **switch Home…**).
    pub(in crate::ui::board) fn open_home_picker(&mut self) {
        let options = self.home_options();
        let active = active(&options, &self.homes.shown());
        self.open_homes(ListPickerKind::Home, options, active);
    }

    fn open_homes(
        &mut self,
        kind: ListPickerKind,
        options: Vec<ListPickerOption>,
        active: Option<usize>,
    ) {
        self.ui.open_picker(
            ListPickerState {
                kind,
                tab: FilterTab::Threads,
                options,
                selected: active.unwrap_or(0),
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active,
                tabs: None,
            },
            // The view that is left stays as it is, a task page included.
            PickerReturn::Beneath,
        );
    }

    /// `Enter` in the switcher.
    pub(in crate::ui::board) fn choose_home(&mut self) {
        let Some((_, option)) = self.selected_list_picker_option() else {
            return;
        };
        let choice = match option.value {
            ListPickerValue::AllHomes => HomeChoice::All,
            ListPickerValue::Home(slot) => HomeChoice::One(slot),
            _ => return,
        };
        let is_other = option.value != self.homes.shown();
        self.ui.close_picker();
        if is_other {
            self.homes.chosen = Some(choice);
        }
    }

    /// Ask which Home a new task is for, below `why` that is asked. Only a board that is open takes one.
    pub fn ask_where_to_add(&mut self) {
        let options = self.home_options().into_iter().filter(|option| {
            let ListPickerValue::Home(slot) = option.value else {
                return false;
            };
            let mut entries = self.homes.entries.iter();
            let entry = entries.find(|entry| entry.slot == slot);
            entry.is_some_and(|entry| {
                matches!(entry.status, HomeStatus::Online | HomeStatus::Offline)
            })
        });
        let options = options.collect();
        self.open_homes(ListPickerKind::AddTo, options, None);
    }

    /// `Enter` there.
    pub(in crate::ui::board) fn choose_where_to_add(&mut self) {
        let Some((_, option)) = self.selected_list_picker_option() else {
            return;
        };
        self.ui.close_picker();
        if let ListPickerValue::Home(slot) = option.value {
            self.homes.add_to = Some(slot);
        }
    }

    /// Take the Home that somebody chose for a new task.
    pub fn take_where_to_add(&mut self) -> Option<Uuid> {
        self.homes.add_to.take()
    }

    /// What the switcher says of the Home in `slot`, behind its name.
    pub(in crate::ui::board) fn home_standing(&self, slot: Uuid) -> String {
        let mut entries = self.homes.entries.iter();
        let entry = entries.find(|entry| entry.slot == slot);
        entry.map(HomeEntry::standing).unwrap_or_default()
    }

    fn home_options(&self) -> Vec<ListPickerOption> {
        let option = |entry: &HomeEntry| ListPickerOption {
            label: terminal_text(&entry.name),
            count: None,
            value: ListPickerValue::Home(entry.slot),
        };
        let all = ListPickerOption {
            label: ALL_HOMES.into(),
            count: None,
            value: ListPickerValue::AllHomes,
        };
        let homes = self.homes.entries.iter().map(option);
        std::iter::once(all).chain(homes).collect()
    }
}

fn active(options: &[ListPickerOption], shown: &ListPickerValue) -> Option<usize> {
    let is_shown = |option: &ListPickerOption| option.value == *shown;
    options.iter().position(is_shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::DomainState;
    use crate::ui::board::apply_intent;
    use crate::ui::input::BoardIntent;

    fn entry(slot: u128, name: &str, status: HomeStatus, waiting: usize) -> HomeEntry {
        HomeEntry {
            slot: Uuid::from_u128(slot),
            name: name.into(),
            status,
            waiting,
        }
    }

    fn board(entries: &[HomeEntry]) -> (DomainState, BoardModel) {
        let domain = DomainState::new();
        let mut model = BoardModel::from_domain(&domain, None);
        model.set_homes(entries, Uuid::from_u128(1));
        (domain, model)
    }

    fn act(domain: &mut DomainState, model: &mut BoardModel, intent: BoardIntent) {
        apply_intent(domain, model, intent, None).expect("applied");
    }

    /// The rows of the open switcher, as they are painted.
    fn rows(model: &BoardModel) -> Vec<String> {
        let options = model.visible_list_picker_options().into_iter();
        let row = |option: ListPickerOption| match option.value {
            ListPickerValue::Home(slot) => option.label + &model.home_standing(slot),
            ListPickerValue::AllHomes => option.label,
            other => panic!("{other:?} is no Home"),
        };
        options.map(|(_, option)| row(option)).collect()
    }

    fn typed(domain: &mut DomainState, model: &mut BoardModel, text: &str) {
        for letter in text.chars() {
            act(domain, model, BoardIntent::ListPickerQueryInsert(letter));
        }
    }

    /// How a Home is doing changes at any time. A search is for names, so the row under the cursor is
    /// the same Home whatever happens to any of them.
    #[test]
    fn a_search_finds_names_and_the_cursor_stays_on_its_home() {
        let mut entries = [
            entry(1, "work", HomeStatus::Online, 0),
            entry(2, "offshore", HomeStatus::Offline, 2),
            entry(3, "office", HomeStatus::Opening, 0),
        ];
        let (mut domain, mut model) = board(&entries);
        act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
        for word in ["online", "waiting", "\u{b7}"] {
            typed(&mut domain, &mut model, word);
            assert_eq!(rows(&model), Vec::<String>::new(), "{word}");
            for _ in word.chars() {
                act(
                    &mut domain,
                    &mut model,
                    BoardIntent::ListPickerQueryBackspace,
                );
            }
        }
        typed(&mut domain, &mut model, "off");
        act(&mut domain, &mut model, BoardIntent::ListPickerNext);
        for (work, offshore, office) in [
            (HomeStatus::Offline, HomeStatus::Online, HomeStatus::Closed),
            (HomeStatus::Closed, HomeStatus::Offline, HomeStatus::Offline),
            (HomeStatus::Online, HomeStatus::Online, HomeStatus::Online),
        ] {
            (entries[0].status, entries[1].status, entries[2].status) = (work, offshore, office);
            model.set_homes(&entries, Uuid::from_u128(1));
            assert_eq!(rows(&model).len(), 2, "{:?}", rows(&model));
        }
        // Even when they change places.
        entries.swap(1, 2);
        model.set_homes(&entries, Uuid::from_u128(1));
        assert_eq!(model.list_picker_selected(), 0);
        act(&mut domain, &mut model, BoardIntent::ConfirmListPicker);
        assert_eq!(
            model.take_chosen_home(),
            Some(HomeChoice::One(Uuid::from_u128(3)))
        );
    }

    #[test]
    fn a_list_that_became_shorter_under_the_cursor_is_still_walked() {
        let entries = [
            entry(1, "work", HomeStatus::Online, 0),
            entry(2, "personal", HomeStatus::Online, 0),
            entry(3, "club", HomeStatus::Online, 0),
        ];
        for up in [true, false] {
            let (mut domain, mut model) = board(&entries);
            act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
            // Past the list of all Homes, which is the first row.
            act(&mut domain, &mut model, BoardIntent::ListPickerPrev);
            act(&mut domain, &mut model, BoardIntent::ListPickerPrev);
            assert_eq!(model.list_picker_selected(), 3);
            // The one under the cursor is gone.
            model.set_homes(&entries[..2], Uuid::from_u128(1));
            assert!(model.list_picker_selected() < 3);
            // And whatever else may leave the cursor behind the end.
            model.ui.picker_state_mut().expect("open").selected = 7;
            act(
                &mut domain,
                &mut model,
                match up {
                    true => BoardIntent::ListPickerPrev,
                    false => BoardIntent::ListPickerNext,
                },
            );
            assert!(model.list_picker_selected() < 3);
            assert!(model.selected_list_picker_option().is_some());
            // With nothing to walk nothing happens.
            typed(&mut domain, &mut model, "nobody");
            act(&mut domain, &mut model, BoardIntent::ListPickerPrev);
        }
    }

    #[test]
    fn with_one_home_nothing_offers_another() {
        for entries in [&[][..], &[entry(1, "work", HomeStatus::Offline, 2)]] {
            let (mut domain, mut model) = board(entries);
            assert_eq!(model.home_chip(), None);
            act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
            assert!(!model.list_picker_open());
            let commands = model.available_commands();
            assert!(commands.iter().all(|it| !it.label.contains("Home")));
        }
    }

    #[test]
    fn the_switcher_says_how_each_home_is_and_follows_it() {
        let mut entries = [
            entry(1, "work", HomeStatus::Online, 0),
            entry(2, "personal", HomeStatus::Opening, 0),
            entry(3, "club", HomeStatus::Closed, 1),
        ];
        let (mut domain, mut model) = board(&entries);
        assert_eq!(model.home_chip().as_deref(), Some("work"));
        act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
        assert_eq!(
            rows(&model),
            [
                "all",
                "work · online",
                "personal · opening",
                "club · closed · 1 waiting"
            ]
        );
        assert_eq!(model.list_picker_active(), Some(1));
        act(&mut domain, &mut model, BoardIntent::ListPickerNext);

        // It changes under the cursor, which stays.
        entries[0].status = HomeStatus::Offline;
        entries[1].status = HomeStatus::Online;
        model.set_homes(&entries, Uuid::from_u128(1));
        assert_eq!(rows(&model)[1..3], ["work · offline", "personal · online"]);
        assert_eq!(model.home_chip().as_deref(), Some("work · offline"));
        act(&mut domain, &mut model, BoardIntent::ConfirmListPicker);
        assert!(!model.list_picker_open());
        assert_eq!(
            model.take_chosen_home(),
            Some(HomeChoice::One(Uuid::from_u128(2)))
        );
        assert_eq!(model.take_chosen_home(), None);

        // The one that shows is no other one.
        act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
        act(&mut domain, &mut model, BoardIntent::ConfirmListPicker);
        assert_eq!(model.take_chosen_home(), None);
    }

    #[test]
    fn a_board_that_is_not_open_takes_no_draft() {
        let entries = [
            entry(1, "work", HomeStatus::Closed, 0),
            entry(2, "personal", HomeStatus::Online, 0),
        ];
        let (mut domain, mut model) = board(&entries);
        model.set_home_closed("opening the board on work");
        act(&mut domain, &mut model, BoardIntent::OpenCapture);
        assert!(!model.quick_add_open());
        assert_eq!(model.message(), Some("opening the board on work"));
        // No refusal hides what is known later.
        model.set_home_closed("work cannot be reached");
        assert_eq!(model.message(), Some("work cannot be reached"));
        act(&mut domain, &mut model, BoardIntent::OpenHomePicker);
        assert!(model.list_picker_open(), "the way out stays");
    }
}
