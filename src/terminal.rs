//! Ownership of the real terminal: only the UI thread may change its mode.
use anyhow::Result;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{DefaultTerminal, Terminal, backend::CrosstermBackend};
use std::io::stdout;

/// Unlike `ratatui::init`, this does not install another panic hook on every call.
pub fn enter() -> Result<DefaultTerminal> {
    let result = (|| -> Result<DefaultTerminal> {
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        Ok(Terminal::new(CrosstermBackend::new(stdout()))?)
    })();
    if result.is_err() {
        leave();
    }
    result
}
pub fn leave() {
    let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen);
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), crossterm::cursor::Show);
}
/// Call once from the UI thread. Worker panics are reported by `task::guard`; restoring
/// the terminal or printing from their threads would corrupt the running interface.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(ui_thread_hook(leave, previous));
}
type Hook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync>;
fn ui_thread_hook(restore: fn(), previous: Hook) -> Hook {
    let ui = std::thread::current().id();
    Box::new(move |info| {
        if std::thread::current().id() == ui {
            restore();
            previous(info);
        }
    })
}
