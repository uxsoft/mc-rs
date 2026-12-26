//! Keyboard dispatch.
use super::*;
use crate::{
    jobs::Decision,
    menu::{Action, MENUS},
};
use crossterm::event::{KeyCode as K, KeyModifiers as M};

impl App {
    pub fn key(&mut self, k: KeyEvent) {
        if k.code == K::Char('l') && k.modifiers == M::CONTROL {
            return self.effects.push(Effect::Redraw);
        }
        if !self.accepts_input() {
            return;
        }
        match self.focus() {
            Focus::Password => self.password_key(k),
            Focus::Conflict => self.conflict_key(k),
            Focus::Connecting => {
                if k.code == K::Esc {
                    self.connecting = None;
                }
            }
            Focus::Viewer => {
                if self.viewer.as_mut().is_some_and(|v| v.key(k)) {
                    self.viewer = None;
                    self.effects.push(Effect::CloseViewer);
                    self.escape = None;
                }
            }
            Focus::Archive => {
                if k.code == K::Esc {
                    self.archive = None;
                }
            }
            Focus::Dialog => self.dialog_key(k),
            Focus::Menu => self.menu_key(k.code),
            Focus::Search => self.search_key(k),
            Focus::Panels => self.panel_key(k),
        }
    }
    fn password_key(&mut self, k: KeyEvent) {
        let Some(password) = &mut self.password else {
            return;
        };
        match k.code {
            K::Enter | K::Esc => {
                if let Some(PasswordDialog { request, value }) = self.password.take() {
                    let _ = request.reply.send((k.code == K::Enter).then_some(value));
                }
            }
            K::Backspace => {
                password.value.pop();
            }
            K::Char(c)
                if !k.modifiers.intersects(M::CONTROL | M::ALT)
                    && password.value.len() + c.len_utf8() <= 256 =>
            {
                password.value.push(c);
            }
            _ => {}
        }
    }
    fn conflict_key(&mut self, k: KeyEvent) {
        let decision = match k.code {
            K::Char('o') => Decision::Overwrite,
            K::Char('a') => Decision::OverwriteAll,
            K::Char('s') | K::Enter => Decision::Skip,
            K::Char('n') => Decision::SkipAll,
            K::Esc => Decision::Cancel,
            _ => return,
        };
        if let Some(job) = self.conflict()
            && let Some(conflict) = lock(&self.jobs[job].progress).conflict.take()
        {
            let _ = conflict.reply.send(decision);
        }
    }
    pub(super) fn menu_key(&mut self, code: K) {
        let Some(state) = &mut self.menu else {
            return;
        };
        let items = MENUS[state.category].items;
        match code {
            K::Esc | K::F(9) => self.menu = None,
            K::Left | K::BackTab => {
                *state = menu::State::open((state.category + MENUS.len() - 1) % MENUS.len());
            }
            K::Right | K::Tab => *state = menu::State::open((state.category + 1) % MENUS.len()),
            K::Up => state.cursor = (state.cursor + items.len() - 1) % items.len(),
            K::Down => state.cursor = (state.cursor + 1) % items.len(),
            K::Home => state.cursor = 0,
            K::End => state.cursor = items.len() - 1,
            K::Enter => {
                let action = items[state.cursor].action;
                self.menu = None;
                self.act(action);
            }
            _ => {}
        }
    }
    fn panel_key(&mut self, mut k: KeyEvent) {
        // Esc followed by a key stands for Alt, or for a function key with a digit.
        if let Some(time) = self.escape.take()
            && time.elapsed() < Duration::from_secs(2)
        {
            if let K::Char(c @ '0'..='9') = k.code {
                k.code = K::F(if c == '0' { 10 } else { c as u8 - b'0' });
            } else {
                k.modifiers |= M::ALT;
            }
        }
        self.expire_quick();
        if k.code == K::Esc {
            if self.quick.is_empty() {
                self.escape = Some(Instant::now());
            }
            return self.clear_quick();
        }
        if !self.quick_key(k)
            && let Some(action) = panel_action(k)
        {
            self.act(action);
        }
    }
}
fn panel_action(k: KeyEvent) -> Option<Action> {
    Some(match (k.code, k.modifiers) {
        (K::F(n), _) => Action::function(n)?,
        (K::Tab | K::BackTab | K::Left | K::Right, _) => Action::SwitchPanel,
        (K::Up, _) | (K::Char('p'), M::CONTROL) => Action::Step(-1),
        (K::Down, _) | (K::Char('n'), M::CONTROL) => Action::Step(1),
        (K::Home, _) | (K::Char('<'), M::ALT) => Action::Top,
        (K::End, _) | (K::Char('>'), M::ALT) => Action::Bottom,
        (K::PageUp, M::CONTROL) => Action::Parent,
        (K::PageDown, M::CONTROL) | (K::Enter, _) => Action::Open,
        (K::PageUp, _) | (K::Char('v'), M::ALT) => Action::Page(-1),
        (K::PageDown, _) | (K::Char('v'), M::CONTROL) => Action::Page(1),
        (K::Char(' '), M::NONE | M::SHIFT) | (K::Insert, _) | (K::Char('t'), M::CONTROL) => {
            Action::Toggle
        }
        (K::Char('+'), _) => Action::Select,
        (K::Char('-' | '\\'), M::NONE) => Action::Unselect,
        (K::Char('*'), _) => Action::Invert,
        (K::Char('.'), M::ALT) => Action::Hidden,
        (K::Char('?'), m) if m.contains(M::ALT) => Action::Find,
        (K::Char('r'), M::CONTROL) => Action::Refresh,
        (K::Char('u'), M::CONTROL) => Action::SwapPanels,
        (K::Char('c'), M::ALT) => Action::Goto,
        (K::Char('i'), M::ALT) => Action::MirrorPanel,
        (K::Char('o'), M::ALT) => Action::OpenInOther,
        (K::Char('g'), M::ALT) => Action::Screen(0),
        (K::Char('r'), M::ALT) => Action::Screen(1),
        (K::Char('j'), M::ALT) => Action::Screen(2),
        _ => return None,
    })
}

/// UTF-8 safe editing with the conventional MC/Emacs input bindings.
pub fn edit_input(value: &mut String, cursor: &mut usize, key: KeyEvent) {
    let before = value[..*cursor]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0);
    let after = value[*cursor..]
        .chars()
        .next()
        .map(|c| *cursor + c.len_utf8())
        .unwrap_or(*cursor);
    match (key.code, key.modifiers) {
        (K::Home, _) | (K::Char('a'), M::CONTROL) => *cursor = 0,
        (K::End, _) | (K::Char('e'), M::CONTROL) => *cursor = value.len(),
        (K::Left, _) | (K::Char('b'), M::CONTROL) => *cursor = before,
        (K::Right, _) | (K::Char('f'), M::CONTROL) => *cursor = after,
        (K::Backspace, _) | (K::Char('h'), M::CONTROL) => {
            value.replace_range(before..*cursor, "");
            *cursor = before;
        }
        (K::Delete, _) | (K::Char('d'), M::CONTROL) => {
            value.replace_range(*cursor..after, "");
        }
        (K::Char('k'), M::CONTROL) => value.truncate(*cursor),
        (K::Char('u'), M::CONTROL) => {
            value.clear();
            *cursor = 0;
        }
        (K::Char(c), m) if !m.intersects(M::CONTROL | M::ALT) => {
            value.insert(*cursor, c);
            *cursor += c.len_utf8();
        }
        _ => {}
    }
}
