//! Type-ahead navigation within a panel.
use super::*;
use crossterm::event::{KeyCode as K, KeyModifiers as M};

impl App {
    pub(super) fn clear_quick(&mut self) {
        self.quick.clear();
        self.quick_typed = None;
        self.quick_found = true;
    }
    pub(super) fn expire_quick(&mut self) {
        if self
            .quick_typed
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500))
        {
            self.clear_quick();
        }
    }
    /// Returns true only when quick navigation consumes the key. Action keys
    /// clear the query and continue through the normal MC shortcut dispatch.
    pub(super) fn quick_key(&mut self, k: KeyEvent) -> bool {
        self.expire_quick();
        if k.code == K::Char('s') && matches!(k.modifiers, M::CONTROL | M::ALT) {
            if self.quick.is_empty() {
                self.quick.push('\0'); // Explicit MC search stays active until dismissed.
                self.quick_typed = None;
                self.quick_found = true;
            } else {
                if !self.quick.starts_with('\0') {
                    self.quick.insert(0, '\0');
                }
                self.quick_typed = None;
                self.quick_match(true);
            }
            return true;
        }
        let explicit = self.quick.starts_with('\0');
        match k.code {
            K::Char(c)
                if matches!(k.modifiers, M::NONE | M::SHIFT)
                    && !c.is_control()
                    && (explicit || !matches!(c, ' ' | '+' | '-' | '*' | '\\')) =>
            {
                self.quick.push(c);
                if !explicit {
                    self.quick_typed = Some(Instant::now());
                }
                self.quick_match(false);
                true
            }
            K::Backspace if !self.quick.is_empty() && k.modifiers.is_empty() => {
                if self.quick != "\0" {
                    self.quick.pop();
                }
                if !explicit {
                    self.quick_typed = Some(Instant::now());
                }
                self.quick_match(false);
                true
            }
            _ => {
                self.clear_quick();
                false
            }
        }
    }
    pub(super) fn quick_match(&mut self, next: bool) {
        let query = self.quick.trim_start_matches('\0').to_lowercase();
        if query.is_empty() {
            self.quick_found = true;
            return;
        }
        let explicit = self.quick.starts_with('\0');
        let pattern = format!("{query}*");
        let p = self.panel();
        let len = p.entries.len();
        // Cursor includes the parent row, so its value is the next entry index.
        let start = if next {
            p.cursor
        } else {
            p.cursor.saturating_sub(1)
        };
        let found = (0..len).map(|step| (start + step) % len).find(|&i| {
            let name = p.entries[i].name.to_lowercase();
            if explicit {
                wildcard(&pattern, &name)
            } else {
                name.starts_with(&query)
            }
        });
        self.quick_found = found.is_some();
        if let Some(i) = found {
            self.panel_mut().cursor = i + 1;
        }
    }
}
