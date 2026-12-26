//! Recursive filename search.
use super::*;
use crate::{task::guard, vfs::Kind};
use crossterm::event::{KeyCode as K, KeyModifiers as M};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize},
};

const LIMIT: usize = 100_000;

pub struct Search {
    pub results: Arc<Mutex<Vec<VfsPath>>>,
    pub done: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub errors: Arc<AtomicUsize>,
    pub cursor: usize,
}
impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
impl Search {
    pub(super) fn start(path: VfsPath, query: &str, ctx: Context) -> Self {
        let search = Self {
            results: Arc::default(),
            done: Arc::default(),
            cancel: ctx.cancel.clone(),
            errors: Arc::default(),
            cursor: 0,
        };
        let results = search.results.clone();
        let done = search.done.clone();
        let errors = search.errors.clone();
        let query = query.to_lowercase();
        std::thread::spawn(move || {
            let mut pending = vec![path];
            while let Some(path) = pending.pop() {
                if ctx.check().is_err() || lock(&results).len() >= LIMIT {
                    break;
                }
                let Ok(entries) = guard(|| path.read_dir(&ctx)) else {
                    errors.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                for (path, meta) in entries {
                    let matches = path
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&query));
                    let mut results = lock(&results);
                    if matches && results.len() < LIMIT {
                        results.push(path.clone());
                    }
                    if meta.kind == Kind::Directory {
                        pending.push(path);
                    }
                }
            }
            done.store(true, Ordering::Relaxed);
        });
        search
    }
    pub(super) fn step(&mut self, delta: isize) {
        let last = lock(&self.results).len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }
}
impl App {
    pub(super) fn search_key(&mut self, k: KeyEvent) {
        let area = Rect::new(0, 0, self.width, self.height);
        let Some(search) = &mut self.search else {
            return;
        };
        let rows = ui::search_viewport(area, search.cursor).results.height;
        let rows = isize::from(rows.max(1) as i16);
        match k.code {
            K::Esc => self.search = None,
            K::Up => search.step(-1),
            K::Down => search.step(1),
            K::Home => search.cursor = 0,
            K::End => search.step(isize::MAX),
            K::PageUp => search.step(-rows),
            K::PageDown => search.step(rows),
            K::Char('c') if k.modifiers == M::CONTROL => {
                search.cancel.store(true, Ordering::Relaxed);
            }
            K::Enter => {
                let path = lock(&search.results).get(search.cursor).cloned();
                self.search = None;
                if let Some(path) = path
                    && let Some(parent) = path.parent()
                {
                    self.panel_mut().navigate(parent);
                    self.status = format!("Found: {path}").into();
                    self.panel_mut().reveal = Some(path);
                }
            }
            _ => {}
        }
    }
}
