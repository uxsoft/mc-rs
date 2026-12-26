use super::*;
use crate::{panel::Entry, vfs::remote};
use crossterm::event::KeyCode as K;
use std::path::{Component, Path};

pub enum Dialog {
    Input {
        title: String,
        value: String,
        cursor: usize,
        purpose: Purpose,
    },
    Delete {
        sources: Vec<VfsPath>,
        permanent: bool,
    },
    Message {
        title: String,
        text: String,
    },
    Jobs,
    Quit,
}
/// What to do with the submitted text. Sources are captured when the dialog opens.
#[derive(Clone)]
pub enum Purpose {
    Rename(VfsPath),
    Copy(Vec<VfsPath>),
    Move(Vec<VfsPath>),
    Mkdir,
    Search,
    Goto,
    Select,
    Unselect,
}
impl App {
    pub(super) fn input(&mut self, purpose: Purpose, title: &str, value: String) {
        self.dialog = Some(Dialog::Input {
            title: title.into(),
            cursor: value.len(),
            value,
            purpose,
        });
    }
    pub(super) fn dialog_key(&mut self, k: KeyEvent) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        if k.code == K::Esc {
            return;
        }
        match &mut dialog {
            Dialog::Input {
                value,
                cursor,
                purpose,
                ..
            } => {
                if k.code == K::Enter {
                    return self.submit(purpose.clone(), std::mem::take(value));
                }
                edit_input(value, cursor, k);
            }
            Dialog::Delete { sources, permanent } => match k.code {
                K::Tab | K::Left | K::Right => *permanent = !*permanent,
                K::Enter => {
                    let operation = if *permanent {
                        Operation::Delete
                    } else {
                        Operation::Trash
                    };
                    let destination = self.panel().path.clone();
                    return self.enqueue(operation, std::mem::take(sources), destination);
                }
                _ => {}
            },
            Dialog::Message { .. } => {
                if k.code == K::Enter {
                    return;
                }
            }
            Dialog::Jobs => {
                if k.code == K::Enter {
                    return;
                }
                self.jobs_key(k.code);
                if self.dialog.is_some() {
                    return; // A retry was refused with an explanation.
                }
            }
            Dialog::Quit => {
                if k.code == K::Enter {
                    for j in &self.jobs {
                        j.cancel.store(true, Ordering::Relaxed);
                    }
                    self.status = "Cancelling jobs; quit again after they finish".into();
                    return;
                }
            }
        }
        self.dialog = Some(dialog);
    }
    fn jobs_key(&mut self, code: K) {
        let last = self.jobs.len().saturating_sub(1);
        match code {
            K::Up => self.job_cursor = self.job_cursor.saturating_sub(1),
            K::Down => self.job_cursor = (self.job_cursor + 1).min(last),
            K::Home => self.job_cursor = 0,
            K::End => self.job_cursor = last,
            K::Char('c') => {
                if let Some(j) = self.jobs.get(self.job_cursor) {
                    j.cancel.store(true, Ordering::Relaxed);
                }
            }
            K::Char('r') => {
                let retry = self.jobs.get(self.job_cursor).filter(|j| {
                    let p = lock(&j.progress);
                    p.done && p.error.is_some()
                });
                if let Some(job) = retry {
                    let (op, sources, destination) =
                        (job.operation, job.remaining(), job.destination.clone());
                    self.start_job(op, sources, destination, true);
                }
            }
            K::Char('x') => {
                self.jobs.retain(|j| !lock(&j.progress).done || !j.reported);
                self.job_cursor = self.job_cursor.min(self.jobs.len().saturating_sub(1));
            }
            _ => {}
        }
    }
    pub(super) fn submit(&mut self, purpose: Purpose, value: String) {
        match purpose {
            Purpose::Rename(source) => self.submit_rename(source, &value),
            Purpose::Copy(_) | Purpose::Move(_) | Purpose::Goto if remote::is_url(&value) => {
                // Reuse an authenticated mount when the edited label is inside it.
                let existing = self.panels.iter().find_map(|p| {
                    let root = p.path.fs.label(Path::new("/"));
                    if !p.path.fs.is_remote() || !value.starts_with(&root) {
                        return None;
                    }
                    let endpoint = remote::Endpoint::parse(&value).ok()?;
                    Some(VfsPath::new(p.path.fs.clone(), endpoint.path))
                });
                self.resolve_path(value, existing, purpose, self.active);
            }
            Purpose::Copy(sources) => {
                let other = self.panels[1 - self.active].path.clone();
                let path = if value == other.display() {
                    Some(other)
                } else {
                    self.typed_path(&value)
                };
                if let Some(path) = path {
                    self.enqueue(Operation::Copy, sources, path);
                }
            }
            Purpose::Move(sources) => {
                let other = self.panels[1 - self.active].path.clone();
                let path = if value == other.display() {
                    Some(other)
                } else {
                    self.typed_path(&value)
                };
                if let Some(path) = path {
                    self.enqueue(Operation::Move, sources, path);
                }
            }
            Purpose::Goto => {
                if let Some(path) = self.typed_path(&value) {
                    self.resolve_path(value, Some(path), purpose, self.active);
                }
            }
            _ if value.is_empty() => {}
            Purpose::Mkdir => {
                if let Some(path) = self.typed_path(&value) {
                    self.enqueue(Operation::Mkdir, vec![], path);
                }
            }
            Purpose::Search => {
                self.search = Some(Search::start(
                    self.panel().path.clone(),
                    &value,
                    self.context(),
                ));
            }
            Purpose::Select => self.select_matching(&value, true),
            Purpose::Unselect => self.select_matching(&value, false),
        }
    }
    fn select_matching(&mut self, pattern: &str, select: bool) {
        let p = self.panel_mut();
        let matches = |e: &&Entry| !e.directory && wildcard(pattern, &e.name);
        for e in p.entries.iter().filter(matches) {
            if select {
                p.selected.insert(e.path.clone());
            } else {
                p.selected.remove(&e.path);
            }
        }
    }
    fn submit_rename(&mut self, source: VfsPath, value: &str) {
        let name = Path::new(value);
        let mut components = name.components();
        let valid = !value
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
            && matches!(components.next(), Some(Component::Normal(_)))
            && components.next().is_none();
        if !valid {
            self.message(
                "Rename",
                "Enter one filename, without a path, control characters, . or ..",
            );
        } else if source.file_name() != Some(name.as_os_str())
            && let Some(parent) = source.path.parent()
        {
            let destination = VfsPath::new(source.fs.clone(), parent.join(name));
            self.enqueue(Operation::Rename, vec![source], destination);
        }
    }
    /// Resolve typed text against the active panel; reports a bad address itself.
    fn typed_path(&mut self, value: &str) -> Option<VfsPath> {
        let current = &self.panel().path;
        if value == current.display() {
            return Some(current.clone());
        }
        if value.starts_with("file://") {
            let path = url::Url::parse(value)
                .ok()
                .and_then(|u| u.to_file_path().ok());
            if path.is_none() {
                self.message("Directory", "Invalid local file:// URL");
            }
            return path.map(Into::into);
        }
        let path = PathBuf::from(value);
        Some(if path.is_absolute() && !current.fs.is_remote() {
            path.into()
        } else {
            current.join(path)
        })
    }
}
