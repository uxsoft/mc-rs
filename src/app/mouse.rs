//! Mouse dispatch over the regions recorded by the last frame.
use super::*;
use crate::menu::Action;
use crossterm::event::{KeyCode as K, KeyModifiers as M, MouseButton, MouseEvent};

/// What a region of the screen does. Popups discard everything recorded below them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    /// Same as pressing this key.
    Key(K),
    Action(Action),
    MenuTab(usize),
    MenuItem(usize),
    Panel(usize),
    Row {
        panel: usize,
        row: usize,
    },
    SearchResult(usize),
    Job(usize),
    DeleteMode {
        permanent: bool,
    },
}
impl App {
    fn hit(&self, m: &MouseEvent) -> Option<Hit> {
        let position = (m.column, m.row).into();
        self.hits
            .iter()
            .rev()
            .find(|(area, _)| area.contains(position))
            .map(|(_, hit)| *hit)
    }
    pub(super) fn mouse(&mut self, m: MouseEvent) {
        if !self.accepts_input() {
            return;
        }
        let focus = self.focus();
        if focus == Focus::Viewer {
            if let Some(viewer) = &mut self.viewer {
                viewer.mouse(m.kind);
            }
            return;
        }
        let hit = self.hit(&m);
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll(focus, hit, -1),
            MouseEventKind::ScrollDown => self.scroll(focus, hit, 1),
            MouseEventKind::Moved => match (hit, &mut self.menu) {
                (Some(Hit::MenuTab(tab)), Some(state)) if state.category != tab => {
                    *state = menu::State::open(tab);
                }
                (Some(Hit::MenuItem(item)), Some(state)) => state.cursor = item,
                _ => {}
            },
            MouseEventKind::Down(button) => {
                self.clear_quick();
                self.click(focus, hit, button);
            }
            _ => {}
        }
    }
    fn scroll(&mut self, focus: Focus, hit: Option<Hit>, direction: isize) {
        let key = if direction < 0 { K::Up } else { K::Down };
        match focus {
            Focus::Menu => self.menu_key(key),
            Focus::Dialog if matches!(self.dialog, Some(Dialog::Jobs)) => {
                self.key(KeyEvent::new(key, M::NONE));
            }
            Focus::Search => {
                if let Some(search) = &mut self.search {
                    search.step(direction * 3);
                }
            }
            Focus::Panels => {
                self.clear_quick();
                if let Some(Hit::Panel(panel) | Hit::Row { panel, .. }) = hit {
                    self.active = panel;
                    self.panel_mut().step(direction * 3);
                }
            }
            _ => {}
        }
    }
    fn click(&mut self, focus: Focus, hit: Option<Hit>, button: MouseButton) {
        let Some(hit) = hit else {
            if focus == Focus::Menu {
                self.menu = None;
            }
            return;
        };
        let left = button == MouseButton::Left;
        match hit {
            Hit::Row { panel, row } => {
                self.active = panel;
                self.panel_mut().cursor = row;
                if button == MouseButton::Right {
                    self.panel_mut().toggle();
                } else if left && self.double_click(hit) {
                    self.act(Action::Open);
                }
            }
            Hit::Panel(panel) => self.active = panel,
            _ if !left => {}
            Hit::Key(code) => self.key(KeyEvent::new(code, M::NONE)),
            Hit::Action(action) => self.act(action),
            Hit::MenuTab(tab) => {
                let open = self.menu.as_ref().is_some_and(|m| m.category == tab);
                self.menu = (!open).then(|| menu::State::open(tab));
            }
            Hit::MenuItem(item) => {
                if let Some(state) = &mut self.menu {
                    state.cursor = item;
                    self.menu_key(K::Enter);
                }
            }
            Hit::SearchResult(row) => {
                if let Some(search) = &mut self.search {
                    search.cursor = row;
                }
                if self.double_click(hit) {
                    self.search_key(KeyEvent::new(K::Enter, M::NONE));
                }
            }
            Hit::Job(job) => self.job_cursor = job,
            Hit::DeleteMode { permanent: choice } => {
                if let Some(Dialog::Delete { permanent, .. }) = &mut self.dialog {
                    *permanent = choice;
                }
            }
        }
    }
    fn double_click(&mut self, hit: Hit) -> bool {
        let double = self
            .last_click
            .is_some_and(|(time, last)| last == hit && time.elapsed() < Duration::from_millis(400));
        self.last_click = (!double).then(|| (Instant::now(), hit));
        double
    }
}
