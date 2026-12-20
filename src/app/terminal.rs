use crate::ui::board::BoardModel;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui_core::layout::Rect;
use std::io;

type LiveTerminal =
    ratatui_core::terminal::Terminal<ratatui_crossterm::CrosstermBackend<io::Stdout>>;

static LIVE_TERMINAL_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);

static INSTALL_TERMINAL_PANIC_HOOK: std::sync::Once = std::sync::Once::new();

pub(in crate::app) fn take_live_terminal_for_current_thread() -> bool {
    let mut slot = LIVE_TERMINAL_THREAD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *slot == Some(std::thread::current().id()) {
        *slot = None;
        true
    } else {
        false
    }
}

fn install_terminal_panic_hook() {
    INSTALL_TERMINAL_PANIC_HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Only restore when the TUI thread itself panics so a caught panic on a
            // worker thread (e.g. `dispatch::spawn_launches`) never tears down the screen.
            if take_live_terminal_for_current_thread() {
                restore_terminal_with(
                    crossterm::terminal::disable_raw_mode,
                    || crossterm::execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen),
                    |step, err| eprintln!("Failed to restore terminal ({step}): {err}"),
                );
            }
            prev(info);
        }));
    });
}

pub(in crate::app) fn restore_terminal_with(
    disable_raw: impl FnOnce() -> io::Result<()>,
    leave_alt: impl FnOnce() -> io::Result<()>,
    mut report_err: impl FnMut(&str, &io::Error),
) {
    // Disable raw mode first because it has wider side effects than leaving the alternate
    // screen, and still attempt leaving the alternate screen if disabling raw mode fails.
    if let Err(err) = disable_raw() {
        report_err("disable raw mode", &err);
    }
    if let Err(err) = leave_alt() {
        report_err("leave alternate screen", &err);
    }
}

/// Panic-safe RAII guard replacing `ratatui::run`: restores raw mode and the alternate
/// screen on normal return, partial startup failure, and panic unwind.
pub(in crate::app) struct TerminalSession<T, D, L, R>
where
    D: FnOnce() -> io::Result<()>,
    L: FnOnce() -> io::Result<()>,
    R: FnMut(&str, &io::Error),
{
    pub(in crate::app) terminal: Option<T>,
    pub(in crate::app) raw_enabled: bool,
    pub(in crate::app) alt_entered: bool,
    pub(in crate::app) track_global: bool,
    pub(in crate::app) disable_raw: Option<D>,
    pub(in crate::app) leave_alt: Option<L>,
    pub(in crate::app) report_err: Option<R>,
}

impl<T, D, L, R> TerminalSession<T, D, L, R>
where
    D: FnOnce() -> io::Result<()>,
    L: FnOnce() -> io::Result<()>,
    R: FnMut(&str, &io::Error),
{
    pub(in crate::app) fn enter_with(
        enable_raw: impl FnOnce() -> io::Result<()>,
        enter_alt: impl FnOnce() -> io::Result<()>,
        make_terminal: impl FnOnce() -> io::Result<T>,
        disable_raw: D,
        leave_alt: L,
        report_err: R,
        track_global: bool,
    ) -> io::Result<Self> {
        let mut guard = Self {
            terminal: None,
            raw_enabled: false,
            alt_entered: false,
            track_global,
            disable_raw: Some(disable_raw),
            leave_alt: Some(leave_alt),
            report_err: Some(report_err),
        };
        enable_raw()?;
        guard.raw_enabled = true;
        if track_global {
            let mut slot = LIVE_TERMINAL_THREAD
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(std::thread::current().id());
        }
        enter_alt()?;
        guard.alt_entered = true;
        guard.terminal = Some(make_terminal()?);
        Ok(guard)
    }

    pub(in crate::app) fn terminal_mut(&mut self) -> &mut T {
        self.terminal
            .as_mut()
            .expect("terminal present while TerminalSession is alive")
    }
}

impl
    TerminalSession<
        LiveTerminal,
        fn() -> io::Result<()>,
        fn() -> io::Result<()>,
        fn(&str, &io::Error),
    >
{
    pub(in crate::app) fn enter_live() -> io::Result<Self> {
        install_terminal_panic_hook();
        Self::enter_with(
            crossterm::terminal::enable_raw_mode,
            || crossterm::execute!(io::stdout(), crossterm::terminal::EnterAlternateScreen),
            || {
                let backend = ratatui_crossterm::CrosstermBackend::new(io::stdout());
                ratatui_core::terminal::Terminal::new(backend)
            },
            crossterm::terminal::disable_raw_mode,
            || crossterm::execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen),
            |step, err| eprintln!("Failed to restore terminal ({step}): {err}"),
            true,
        )
    }
}

impl<T, D, L, R> Drop for TerminalSession<T, D, L, R>
where
    D: FnOnce() -> io::Result<()>,
    L: FnOnce() -> io::Result<()>,
    R: FnMut(&str, &io::Error),
{
    fn drop(&mut self) {
        self.terminal.take();
        if self.track_global && !take_live_terminal_for_current_thread() {
            return;
        }
        let disable_raw = if self.raw_enabled {
            self.disable_raw.take()
        } else {
            None
        };
        let leave_alt = if self.alt_entered {
            self.leave_alt.take()
        } else {
            None
        };
        let Some(mut report_err) = self.report_err.take() else {
            return;
        };
        match (disable_raw, leave_alt) {
            (Some(disable), Some(leave)) => restore_terminal_with(disable, leave, &mut report_err),
            (Some(disable), None) => {
                if let Err(err) = disable() {
                    report_err("disable raw mode", &err);
                }
            }
            (None, Some(leave)) => {
                if let Err(err) = leave() {
                    report_err("leave alternate screen", &err);
                }
            }
            (None, None) => {}
        }
    }
}

/// Whether `event` asks for a full redraw: `ctrl+l`.
pub(in crate::app) fn is_redraw_request(event: &Event) -> bool {
    matches!(
        event,
        Event::Key(key) if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Char('l')
            && key.modifiers == KeyModifiers::CONTROL
    )
}

/// On a [redraw request](is_redraw_request), send every terminal mode again and
/// [forget the frame](forget_frame). Returns whether the event was consumed.
///
/// Ratatui writes only the cells that differ from its last frame, and sets the terminal's
/// modes once at startup. A host terminal that drops the screen or the modes while the pane
/// is hidden leaves scattered text that ignores clicks until both come back.
pub(in crate::app) fn redraw_on_request<B, W>(
    terminal: &mut ratatui_core::terminal::Terminal<B>,
    input: &mut crate::ui::mouse::TerminalInputGuard<W>,
    event: &Event,
) -> io::Result<bool>
where
    B: ratatui_core::backend::Backend<Error = io::Error>,
    W: io::Write,
{
    if !is_redraw_request(event) {
        return Ok(false);
    }
    input.restore()?;
    forget_frame(terminal)?;
    Ok(true)
}

/// Clear the screen and forget the last frame so the next paint writes every cell.
///
/// `Terminal::resize` to the current size does that without `Terminal::clear`'s cursor
/// position query, which errors out of the board when the terminal never answers it.
fn forget_frame<B: ratatui_core::backend::Backend>(
    terminal: &mut ratatui_core::terminal::Terminal<B>,
) -> Result<(), B::Error> {
    let size = terminal.size()?;
    terminal.resize(Rect::new(0, 0, size.width, size.height))
}

pub(in crate::app) fn terminal_area<B: ratatui_core::backend::Backend<Error = io::Error>>(
    terminal: &ratatui_core::terminal::Terminal<B>,
) -> io::Result<Rect> {
    let size = terminal.size()?;
    Ok(Rect::new(0, 0, size.width, size.height))
}

pub(in crate::app) fn sync_frame_presentation(area: Rect, model: &BoardModel) {
    let wide = model.responsive_geometry(area).presentation
        == crate::ui::tier::ResponsivePresentation::WideSplit;
    model.set_frame_wide(wide);
}
