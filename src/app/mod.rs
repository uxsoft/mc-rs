//! Application state and the event loop.
//!
//! `focus` alone decides which overlay is active. Keys (`input`), the mouse (`mouse`) and
//! menus all turn into `Action`s (`actions`). Drawing records clickable regions in `hits`.
//! Handlers never touch the terminal; they queue an `Effect` for `run`.
mod actions;
mod dialogs;
mod input;
mod mouse;
mod quick;
mod search;
#[cfg(test)]
mod tests;

pub use crate::util::wildcard;
use crate::{
    archives, external,
    jobs::{self, Job, Operation},
    menu,
    panel::Panel,
    task::Task,
    ui,
    util::lock,
    vfs::{AuthRequest, Context, Secret, VfsPath},
    viewer,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyEvent, KeyEventKind, MouseEventKind};
pub use dialogs::{Dialog, Purpose};
pub use input::edit_input;
pub use mouse::Hit;
use ratatui::layout::Rect;
pub use search::Search;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// A prompt may appear while the user is typing something else. Input that was already on
/// its way must not answer it.
const PROMPT_GUARD: Duration = Duration::from_millis(400);

pub enum Status {
    Info(String),
    Cancelled(String),
    Failure(String),
}
impl From<String> for Status {
    fn from(text: String) -> Self {
        Self::Info(text)
    }
}
impl From<&str> for Status {
    fn from(text: &str) -> Self {
        Self::Info(text.into())
    }
}
pub struct ArchiveTask {
    task: Task<VfsPath>,
    pub entries: Arc<AtomicU64>,
    panel: usize,
}
pub struct PasswordDialog {
    pub request: AuthRequest,
    pub value: Secret,
}
pub struct PathTask {
    task: Task<VfsPath>,
    panel: usize,
    purpose: Purpose,
}
/// What currently receives input, from the topmost overlay down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Password,
    Conflict,
    Connecting,
    Viewer,
    Archive,
    Dialog,
    Menu,
    Search,
    Panels,
}
/// Work that needs the real terminal.
enum Effect {
    Edit(PathBuf),
    Redraw,
    CloseViewer,
}
pub struct App {
    pub connecting: Option<PathTask>,
    pending_connections: VecDeque<(String, usize)>,
    pub password: Option<PasswordDialog>,
    auth_tx: mpsc::Sender<AuthRequest>,
    auth_rx: mpsc::Receiver<AuthRequest>,
    /// A password request waiting until it may be shown.
    held: Option<AuthRequest>,
    /// The prompt last noticed by `poll`, and since when.
    prompt: Option<(String, Instant)>,
    password_count: u64,
    pub viewer: Option<viewer::Viewer>,
    pub startup_keys: VecDeque<KeyEvent>,
    events: VecDeque<Event>,
    effects: Vec<Effect>,
    pub image_picker: ratatui_image::picker::Picker,
    pub panels: [Panel; 2],
    pub active: usize,
    pub dialog: Option<Dialog>,
    pub menu: Option<menu::State>,
    pub jobs: Vec<Job>,
    pub job_cursor: usize,
    pub search: Option<Search>,
    pub archive: Option<ArchiveTask>,
    pub status: Status,
    /// Clickable regions of the current frame. Later entries are on top.
    pub hits: Vec<(Rect, Hit)>,
    pub areas: [Rect; 2],
    pub height: u16,
    pub width: u16,
    pub quit: bool,
    pub quick: String,
    pub quick_found: bool,
    quick_typed: Option<Instant>,
    last_click: Option<(Instant, Hit)>,
    escape: Option<Instant>,
}
impl App {
    pub fn new(left: PathBuf, right: PathBuf) -> Self {
        let (auth_tx, auth_rx) = mpsc::channel();
        let ctx = Context {
            auth: Some(auth_tx.clone()),
            ..Default::default()
        };
        Self {
            connecting: None,
            pending_connections: Default::default(),
            password: None,
            auth_tx,
            auth_rx,
            held: None,
            prompt: None,
            password_count: 0,
            viewer: None,
            startup_keys: Default::default(),
            events: Default::default(),
            effects: vec![],
            image_picker: ratatui_image::picker::Picker::halfblocks(),
            panels: [
                Panel::with_context(left, ctx.clone()),
                Panel::with_context(right, ctx),
            ],
            active: 0,
            dialog: None,
            menu: None,
            jobs: vec![],
            job_cursor: 0,
            search: None,
            archive: None,
            status: "Ready · Alt+? find files · F9 menu".into(),
            hits: vec![],
            areas: Default::default(),
            height: 0,
            width: 0,
            quit: false,
            quick: String::new(),
            quick_found: true,
            quick_typed: None,
            last_click: None,
            escape: None,
        }
    }
    pub fn panel(&self) -> &Panel {
        &self.panels[self.active]
    }
    pub fn panel_mut(&mut self) -> &mut Panel {
        &mut self.panels[self.active]
    }
    pub fn message(&mut self, title: &str, text: impl Into<String>) {
        self.dialog = Some(Dialog::Message {
            title: title.into(),
            text: text.into(),
        });
    }
    /// A context for new work, able to ask for passwords.
    fn context(&self) -> Context {
        Context {
            auth: Some(self.auth_tx.clone()),
            ..Default::default()
        }
    }
    pub fn focus(&self) -> Focus {
        if self.password.is_some() {
            Focus::Password
        } else if self.conflict().is_some() {
            Focus::Conflict
        } else if self.connecting.is_some() {
            Focus::Connecting
        } else if self.viewer.is_some() {
            Focus::Viewer
        } else if self.archive.is_some() {
            Focus::Archive
        } else if self.dialog.is_some() {
            Focus::Dialog
        } else if self.menu.is_some() {
            Focus::Menu
        } else if self.search.is_some() {
            Focus::Search
        } else {
            Focus::Panels
        }
    }
    /// Whether the user is in the middle of something a prompt must not interrupt.
    fn composing(&self) -> bool {
        // These cover any dialog or menu, which therefore gets no input and cannot be closed.
        if self.connecting.is_some() || self.viewer.is_some() || self.archive.is_some() {
            return false;
        }
        self.menu.is_some()
            || !self.quick.is_empty()
            || self
                .dialog
                .as_ref()
                .is_some_and(|d| !matches!(d, Dialog::Jobs))
    }
    fn waiting_conflict(&self) -> Option<usize> {
        self.jobs
            .iter()
            .position(|j| lock(&j.progress).conflict.is_some())
    }
    /// The job whose conflict is on screen.
    pub fn conflict(&self) -> Option<usize> {
        self.waiting_conflict().filter(|_| !self.composing())
    }
    /// A job waits for an answer that is not on screen yet.
    pub fn prompt_held(&self) -> bool {
        self.composing()
            && self.password.is_none()
            && (self.held.is_some() || self.waiting_conflict().is_some())
    }
    fn prompt_id(&self) -> Option<String> {
        match self.focus() {
            Focus::Password => Some(format!("password {}", self.password_count)),
            Focus::Conflict => {
                let job = &self.jobs[self.conflict()?];
                let progress = lock(&job.progress);
                Some(format!("conflict {}", progress.conflict.as_ref()?.path))
            }
            _ => None,
        }
    }
    /// Input is accepted unless it may have been meant for whatever a prompt just covered.
    fn accepts_input(&self) -> bool {
        self.prompt_id().is_none_or(|id| {
            self.prompt
                .as_ref()
                .is_some_and(|(shown, since)| *shown == id && since.elapsed() >= PROMPT_GUARD)
        })
    }
    pub fn run(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        while !self.quit {
            self.poll();
            let prompt = matches!(self.focus(), Focus::Password | Focus::Conflict);
            if let Some(viewer) = &mut self.viewer {
                let modal_changed = viewer.modal_changed(prompt);
                let size = terminal.size()?;
                viewer.resize(size.width, size.height);
                viewer.poll();
                if std::mem::take(&mut viewer.redraw) {
                    viewer::clear_graphics(&self.image_picker)?;
                    terminal.clear()?;
                } else if modal_changed {
                    terminal.clear()?;
                }
            }
            {
                let _colors = viewer::ImageColors::new(
                    self.viewer.as_ref().is_some_and(viewer::Viewer::has_image),
                );
                terminal.draw(|frame| ui::draw(frame, self))?;
            }
            self.events
                .extend(self.startup_keys.drain(..).map(Event::Key));
            // Everything already typed is handled before the next, comparatively slow, frame.
            let mut wait = Duration::from_millis(if self.events.is_empty() { 40 } else { 0 });
            while self.events.len() < 1024 && event::poll(wait)? {
                self.events.push_back(event::read()?);
                wait = Duration::ZERO;
            }
            self.handle_events(terminal)?;
        }
        Ok(())
    }
    fn handle_events(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        let mut changed = false;
        while let Some(event) = self.events.pop_front() {
            match event {
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    self.key(k);
                    changed = true;
                }
                Event::Mouse(m) => {
                    let click = matches!(m.kind, MouseEventKind::Down(_));
                    if click && changed {
                        // The click aims at a frame that is not drawn yet.
                        self.events.push_front(event);
                        break;
                    }
                    self.mouse(m);
                    changed |= click;
                }
                Event::Resize(..) => changed = true,
                _ => {}
            }
            for effect in std::mem::take(&mut self.effects) {
                self.perform(effect, terminal)?;
            }
            if self.quit {
                break;
            }
        }
        Ok(())
    }
    fn perform(&mut self, effect: Effect, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        match effect {
            Effect::Redraw => terminal.clear()?,
            Effect::CloseViewer => {
                viewer::clear_graphics(&self.image_picker)?;
                terminal.clear()?;
            }
            Effect::Edit(path) => {
                if let Err(e) = external::edit(&path, terminal) {
                    self.message("External program", e.to_string());
                }
                self.panel_mut().refresh();
            }
        }
        Ok(())
    }
    /// Collect the results of background work. Never blocks.
    pub fn poll(&mut self) {
        self.expire_quick();
        self.poll_connection();
        self.poll_password();
        self.poll_archive();
        let entry_count = self.panel().entries.len();
        let idle = self.focus() == Focus::Panels && self.quick.is_empty() && !self.busy();
        for p in &mut self.panels {
            if idle {
                p.auto_refresh();
            }
            p.poll();
        }
        if !self.quick.is_empty() && self.panel().entries.len() != entry_count {
            self.quick_match(false);
        }
        self.poll_jobs();
        self.prompt = self.prompt_id().map(|id| match self.prompt.take() {
            Some((shown, since)) if shown == id => (shown, since),
            _ => (id, Instant::now()),
        });
    }
    fn poll_connection(&mut self) {
        if self.connecting.is_none()
            && let Some((value, panel)) = self.pending_connections.pop_front()
        {
            self.connect_url(value, panel);
        }
        let Some(result) = self.connecting.as_mut().and_then(|t| t.task.poll()) else {
            return;
        };
        let task = self.connecting.take().unwrap();
        match (result, task.purpose) {
            (Ok(path), Purpose::Copy(sources)) => self.enqueue(Operation::Copy, sources, path),
            (Ok(path), Purpose::Move(sources)) => self.enqueue(Operation::Move, sources, path),
            (Ok(path), _) => self.panels[task.panel].navigate(path),
            (Err(e), _) => self.message("Connection / directory", e.to_string()),
        }
    }
    fn poll_password(&mut self) {
        if self
            .password
            .as_ref()
            .is_some_and(|p| p.request.cancel.load(Ordering::Relaxed))
        {
            self.password = None;
        }
        let active = |r: &AuthRequest| !r.cancel.load(Ordering::Relaxed);
        self.held = self.held.take().filter(active);
        if self.held.is_none() {
            self.held = self.auth_rx.try_iter().find(active);
        }
        if self.password.is_none()
            && !self.composing()
            && let Some(request) = self.held.take()
        {
            self.password_count += 1;
            self.password = Some(PasswordDialog {
                request,
                value: Secret::new(String::with_capacity(256)),
            });
        }
    }
    fn poll_archive(&mut self) {
        let Some(result) = self.archive.as_mut().and_then(|a| a.task.poll()) else {
            return;
        };
        let task = self.archive.take().unwrap();
        match result {
            Ok(mount) => {
                let mut status = "Archive · read only · F5 extracts to the other panel".to_owned();
                if let Some(notice) = mount.fs.notice() {
                    status = format!("{status} · {notice}");
                }
                self.panels[task.panel].navigate(mount);
                self.status = status.into();
            }
            Err(e) => self.message("Archive", e.to_string()),
        }
    }
    fn poll_jobs(&mut self) {
        let mut finished = false;
        for job in &mut self.jobs {
            let progress = lock(&job.progress);
            if !progress.done || job.reported {
                continue;
            }
            self.status = if progress.cancelled {
                Status::Cancelled(format!(
                    "{}: {} completed · {}",
                    job.title,
                    progress.completed.len(),
                    progress.error.as_deref().unwrap_or("Cancelled")
                ))
            } else if let Some(error) = &progress.error {
                Status::Failure(format!("{}: {error}", job.title))
            } else {
                Status::Info(format!(
                    "{} finished · {}",
                    job.title,
                    progress.notes().unwrap_or_else(|| format!(
                        "{} item(s) processed",
                        progress.completed.len()
                    ))
                ))
            };
            let succeeded = progress.error.is_none();
            drop(progress);
            if succeeded
                && job.operation == Operation::Rename
                && let Some(source) = job.sources.first()
            {
                for panel in &mut self.panels {
                    if panel.current().is_some_and(|e| e.path == *source) {
                        panel.reveal = Some(job.destination.clone());
                    }
                    if panel.selected.remove(source) {
                        panel.selected.insert(job.destination.clone());
                    }
                }
            }
            if succeeded {
                job.release();
            }
            job.resources.clear();
            job.reported = true;
            finished = true;
        }
        if finished {
            for p in &mut self.panels {
                p.refresh();
            }
        }
    }
    fn busy(&self) -> bool {
        self.jobs.iter().any(|j| !lock(&j.progress).done)
    }
}
impl Drop for App {
    /// Tasks, searches and viewers cancel themselves.
    fn drop(&mut self) {
        for j in &self.jobs {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }
}
