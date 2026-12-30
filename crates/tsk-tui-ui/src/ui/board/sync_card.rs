//! The sync card: a change that was made while Home was away, and that Home did not take. It shows
//! what was made here beside what Home has, and nothing is decided until a person does: `m` makes
//! the change on what Home has now, `h` leaves it as Home has it, `Esc` leaves it for later.

use super::selector::{CardChoice, CardOption, OptionCard, OptionSelector};
use crate::spool::Link;
use crate::ui::input::BoardIntent;
use uuid::Uuid;

/// One of the sync card's choices, by its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncChoice {
    /// `m`: make the change all the same.
    KeepMine,
    /// `h`: the change goes, with what it said.
    KeepHome,
    /// `c` (and `Esc`): decide later.
    Close,
}

impl CardChoice for SyncChoice {
    fn key(self) -> &'static str {
        match self {
            Self::KeepMine => "m",
            Self::KeepHome => "h",
            Self::Close => "c",
        }
    }

    fn intent(self) -> BoardIntent {
        match self {
            Self::KeepMine => BoardIntent::SyncKeepMine,
            Self::KeepHome => BoardIntent::SyncKeepHome,
            Self::Close => BoardIntent::CloseSyncCard,
        }
    }
}

/// One part of a task that the change says something about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPart {
    pub field: String,
    pub mine: String,
    /// What Home has there, when both sides changed it.
    pub home: Option<String>,
}

/// What the change is about: a task, by its name and title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTask {
    pub name: String,
    pub title: String,
    pub parts: Vec<SyncPart>,
}

/// A change that Home did not take, as the card tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTrouble {
    /// Which of the Homes here it is. Each numbers its own changes, so a number alone names none.
    pub slot: Uuid,
    /// The board there that the change was made for.
    pub link: Link,
    /// Its number, which `tsk sync resolve` takes too.
    pub seq: u64,
    /// What people call Home.
    pub home: String,
    /// Someone else changed the same. Else Home refuses it.
    pub is_conflict: bool,
    pub why: String,
    pub tasks: Vec<SyncTask>,
    /// Whether it can be made on what Home has now, or tried again.
    pub can_keep_mine: bool,
    /// Its task is on the board no more. It is not brought back.
    pub gone: bool,
    /// The changes that wait behind it.
    pub behind: usize,
}

/// The sync card while it is up. It holds what it showed as it opened: a choice is about that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPrompt {
    pub trouble: SyncTrouble,
    pub scroll: usize,
    pub follow: bool,
    pub selector: OptionSelector<SyncChoice>,
}

impl SyncPrompt {
    pub fn new(trouble: SyncTrouble) -> Self {
        Self {
            trouble,
            scroll: 0,
            // What it says comes first, and the options are below it.
            follow: false,
            selector: OptionSelector::default(),
        }
    }
}

impl OptionCard for SyncPrompt {
    type Choice = SyncChoice;

    fn options(&self) -> Vec<CardOption<SyncChoice>> {
        let SyncTrouble {
            home,
            is_conflict,
            can_keep_mine,
            ..
        } = &self.trouble;
        let option = |choice, text: String| CardOption {
            choice,
            text,
            bold: choice == SyncChoice::Close,
        };
        let mut options = Vec::new();
        if *can_keep_mine {
            options.push(match is_conflict {
                true => option(
                    SyncChoice::KeepMine,
                    format!("keep mine · make the change on what {home} has now"),
                ),
                false => option(SyncChoice::KeepMine, "try again".into()),
            });
        }
        options.push(match *is_conflict && *can_keep_mine {
            true => option(
                SyncChoice::KeepHome,
                format!("keep {home} · drop the change and its text"),
            ),
            false => option(
                SyncChoice::KeepHome,
                "drop the change and its text".to_string(),
            ),
        });
        options.push(option(SyncChoice::Close, "close · decide later".into()));
        options
    }

    fn selector(&self) -> &OptionSelector<SyncChoice> {
        &self.selector
    }

    fn selector_mut(&mut self) -> &mut OptionSelector<SyncChoice> {
        &mut self.selector
    }

    fn scroll_follow(&mut self) -> (&mut usize, &mut bool) {
        (&mut self.scroll, &mut self.follow)
    }
}
