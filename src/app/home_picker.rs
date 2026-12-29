//! Asks which Home a quick capture is for, on a machine with several where nothing else says it. The
//! draft opens after that: nothing typed is lost, and no Home hears anything before.

use std::io;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_core::buffer::Buffer;
use ratatui_core::layout::Rect;
use ratatui_core::style::{Modifier, Style};

use crate::app::terminal::{is_redraw_request, TerminalSession};
use crate::homes::HomeName;
use crate::wrap::wrap_text_lines;

const QUESTION: &str = "Which Home is this for?";
const KEYS: &str = "↑↓ choose · Enter opens the draft · Esc discards";

/// Said where the directory is new to every Home: saving tells one of them of it.
pub(super) const IS_TOLD: &str = "The one you choose hears of this directory once you save.";

struct Picker {
    why: Vec<String>,
    homes: Vec<HomeName>,
    at: usize,
}

/// What a key comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    Open,
    Home(HomeName),
    Nothing,
}

impl Picker {
    fn new(why: Vec<String>, homes: Vec<HomeName>) -> Self {
        Self { why, homes, at: 0 }
    }

    fn key(&mut self, key: KeyEvent) -> Answer {
        if key.kind == KeyEventKind::Release {
            return Answer::Open;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Up, KeyModifiers::NONE) => self.at = self.at.saturating_sub(1),
            (KeyCode::Down, KeyModifiers::NONE) => {
                self.at = (self.at + 1).min(self.homes.len().saturating_sub(1));
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                let chosen = self.homes.get(self.at).cloned();
                return chosen.map_or(Answer::Nothing, Answer::Home);
            }
            (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                return Answer::Nothing;
            }
            _ => {}
        }
        Answer::Open
    }

    /// Every row at `width`, and which one is the Home under the cursor.
    fn rows(&self, width: usize) -> (Vec<(String, Style)>, usize) {
        let plain = Style::default();
        let bold = plain.add_modifier(Modifier::BOLD);
        let mut rows = Vec::new();
        let mut add = |text: &str, style| {
            let wrapped = wrap_text_lines(text, width.max(1));
            rows.extend(wrapped.into_iter().map(|row| (row.into_owned(), style)));
            rows.len()
        };
        add(QUESTION, bold);
        for why in &self.why {
            add(why, plain);
        }
        let mut chosen = add("", plain);
        for (at, home) in self.homes.iter().enumerate() {
            let is_chosen = at == self.at;
            let (mark, style) = if is_chosen {
                ("▸", bold)
            } else {
                (" ", plain)
            };
            let end = add(&format!("{mark} {home}"), style);
            if is_chosen {
                chosen = end - 1;
            }
        }
        add("", plain);
        add(KEYS, plain.add_modifier(Modifier::DIM));
        (rows, chosen)
    }

    /// The Home under the cursor is always among what is drawn, however small `area` is.
    fn draw(&self, area: Rect, buffer: &mut Buffer) {
        let (rows, chosen) = self.rows(usize::from(area.width));
        let height = usize::from(area.height);
        let from = (chosen + 1).saturating_sub(height);
        for (y, (text, style)) in (area.y..area.bottom()).zip(rows.iter().skip(from)) {
            buffer.set_stringn(area.x, y, text, usize::from(area.width), *style);
        }
    }
}

/// Ask on this terminal which of `homes` it is, below `why` that is asked. `None` discards.
pub(super) fn pick(why: Vec<String>, homes: Vec<HomeName>) -> io::Result<Option<HomeName>> {
    let mut picker = Picker::new(why, homes);
    let mut session = TerminalSession::enter_live()?;
    let terminal = session.terminal_mut();
    loop {
        terminal.draw(|frame| picker.draw(frame.area(), frame.buffer_mut()))?;
        let event = event::read()?;
        if is_redraw_request(&event) {
            terminal.clear()?;
            continue;
        }
        let Event::Key(key) = event else {
            continue;
        };
        match picker.key(key) {
            Answer::Open => {}
            Answer::Home(home) => return Ok(Some(home)),
            Answer::Nothing => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(homes: &[&str]) -> Picker {
        let homes = homes
            .iter()
            .map(|home| HomeName::parse(home).expect("a name"));
        let why = "no Home here has /w/a-long-name-of-a-repository".to_string();
        Picker::new(vec![why, IS_TOLD.into()], homes.collect())
    }

    fn screen(picker: &Picker, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        picker.draw(area, &mut buffer);
        let row = |y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        (0..height).map(|y| row(y).trim_end().to_string()).collect()
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Answer {
        picker.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn it_opens_the_home_under_the_cursor_and_guesses_none() {
        let mut picker = picker(&["personal", "work"]);
        assert_eq!(press(&mut picker, KeyCode::Char('w')), Answer::Open);
        assert_eq!(press(&mut picker, KeyCode::Up), Answer::Open);
        let work = HomeName::parse("work").expect("a name");
        for _ in 0..3 {
            assert_eq!(press(&mut picker, KeyCode::Down), Answer::Open);
        }
        let mut released = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        released.kind = KeyEventKind::Release;
        assert_eq!(picker.key(released), Answer::Open);
        assert_eq!(press(&mut picker, KeyCode::Enter), Answer::Home(work));
        assert_eq!(press(&mut picker, KeyCode::Esc), Answer::Nothing);
        let quit = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(picker.key(quit), Answer::Nothing);
    }

    #[test]
    fn it_says_why_it_asks_and_wraps() {
        let wide = screen(&picker(&["personal", "work"]), 60, 9);
        assert_eq!(
            wide,
            [
                QUESTION,
                "no Home here has /w/a-long-name-of-a-repository",
                IS_TOLD,
                "",
                "▸ personal",
                "  work",
                "",
                KEYS,
                "",
            ]
        );
        let narrow = screen(&picker(&["personal", "work"]), 24, 16).join("");
        for word in ["repository", "save.", "▸ personal", "work", "discards"] {
            assert!(narrow.contains(word), "{word}: {narrow}");
        }
    }

    #[test]
    fn the_home_under_the_cursor_is_seen_on_the_smallest_screen() {
        let mut picker = picker(&["a", "b", "c", "d", "e"]);
        for home in ["a", "b", "c", "d", "e"] {
            for height in [1, 3, 5] {
                let shown = screen(&picker, 40, height);
                assert!(shown.contains(&format!("▸ {home}")), "{height}: {shown:?}");
            }
            press(&mut picker, KeyCode::Down);
        }
        screen(&picker, 0, 0);
    }
}
