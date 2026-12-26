use super::*;
use crate::{
    menu::Action,
    vfs::{Kind, remote},
};

const HELP: &str = "\
Tab  Switch panel
↑ ↓ Home End PgUp PgDn  Navigate
Enter  Open directory/archive, or view file
Space / Insert / Ctrl+T  Select and advance; size directories
+ / - / *  Select / unselect / invert
Alt+.  Hidden files    Ctrl+R  Refresh
Alt+?  Recursive filename search
Type  Jump to filename (1.5s pause starts over)
Ctrl+S / Alt+S  Quick search / next match
Ctrl+U  Swap panels    Alt+O  Other panel to current directory
F2 rename   F3 viewer   F4 editor   F5 copy   F6 move
F7 mkdir   F8 delete   F9 menu   F10 quit
Viewer: Esc/q close · arrows/wheel scroll · +/- zoom · n/p PDF pages · s source
Background jobs: c cancel · r retry failed · x clear finished
Esc then digit is an alternative to F1–F10.
Right-click selects; double-click opens.
Shell integration and F2 user menus are omitted.";

impl App {
    pub(super) fn act(&mut self, action: Action) {
        match action {
            Action::Help => self.message("Keyboard help", HELP),
            Action::Rename => {
                if !self.panel().loading
                    && let Some(entry) = self.panel().current().cloned()
                {
                    if entry.path.fs.capabilities().write {
                        self.input(Purpose::Rename(entry.path), "Rename in place", entry.name);
                    } else {
                        self.message("Rename", "This filesystem is read-only.");
                    }
                }
            }
            Action::View => self.view(),
            Action::Edit => self.edit(),
            Action::Copy | Action::Move => {
                let sources = self.panel().sources();
                if !sources.is_empty() {
                    let (purpose, title) = if action == Action::Copy {
                        (Purpose::Copy(sources), "Copy to")
                    } else {
                        (Purpose::Move(sources), "Move to")
                    };
                    let other = self.panels[1 - self.active].path.display();
                    self.input(purpose, title, other);
                }
            }
            Action::Mkdir => self.input(Purpose::Mkdir, "Create directory", String::new()),
            Action::Delete => {
                let sources = self.panel().sources();
                if !sources.is_empty() {
                    self.dialog = Some(Dialog::Delete {
                        sources,
                        permanent: false,
                    });
                }
            }
            Action::Menu => {
                self.clear_quick();
                self.menu = Some(menu::State::default());
            }
            Action::Quit => {
                if self.busy() {
                    self.dialog = Some(Dialog::Quit);
                } else {
                    self.quit = true;
                }
            }
            Action::Open => self.open(),
            Action::Parent => self.panel_mut().parent(),
            Action::SwitchPanel => self.active = 1 - self.active,
            Action::SwapPanels => self.panels.swap(0, 1),
            Action::MirrorPanel => {
                let path = self.panel().path.clone();
                self.panels[1 - self.active].navigate(path);
            }
            Action::OpenInOther => {
                let current = self.panel().current().filter(|e| e.directory);
                let path = current.map_or(&self.panel().path, |e| &e.path).clone();
                self.panels[1 - self.active].navigate(path);
                self.panel_mut().step(1);
            }
            Action::Step(n) => self.panel_mut().step(n),
            Action::Page(n) => {
                let rows = self.visible_rows() as isize;
                self.panel_mut().step(n * rows);
            }
            Action::Top => self.panel_mut().cursor = 0,
            Action::Bottom => self.panel_mut().cursor = self.panel().entries.len(),
            Action::Screen(third) => {
                let row = (self.visible_rows() - 1) * third / 2;
                self.panel_mut().cursor =
                    (self.panel().offset + row).min(self.panel().entries.len());
            }
            Action::Toggle => {
                self.panel_mut().toggle();
                self.panel_mut().step(1);
            }
            Action::Select => self.input(
                Purpose::Select,
                "Select files (wildcard pattern)",
                "*".into(),
            ),
            Action::Unselect => self.input(
                Purpose::Unselect,
                "Unselect files (wildcard pattern)",
                "*".into(),
            ),
            Action::Invert => {
                let p = self.panel_mut();
                for e in p.entries.iter().filter(|e| !e.directory) {
                    if !p.selected.remove(&e.path) {
                        p.selected.insert(e.path.clone());
                    }
                }
            }
            Action::Sort(sort) => {
                let p = self.panel_mut();
                p.sort = sort;
                p.sort_entries();
                p.cursor = 0;
            }
            Action::Hidden => {
                let p = self.panel_mut();
                p.hidden = !p.hidden;
                p.refresh();
            }
            Action::Refresh => self.panel_mut().refresh(),
            Action::Goto => {
                let path = self.panel().path.display();
                self.input(Purpose::Goto, "Go to directory", path);
            }
            Action::Connect(scheme) => {
                let title = if scheme == "ftp://" {
                    "FTP URL (unencrypted): user@host:port/path"
                } else {
                    "Remote URL: user@host:port/path"
                };
                self.input(Purpose::Goto, title, scheme.into());
            }
            Action::Local => match std::env::current_dir() {
                Ok(path) => self.panel_mut().navigate(path.into()),
                Err(e) => self.message("Local directory", e.to_string()),
            },
            Action::Find => self.input(Purpose::Search, "Find filename (substring)", String::new()),
            Action::Jobs => {
                self.job_cursor = self.jobs.len().saturating_sub(1);
                self.dialog = Some(Dialog::Jobs);
            }
        }
    }
    fn visible_rows(&self) -> usize {
        self.areas[self.active].height.saturating_sub(3).max(1) as usize
    }
    fn open(&mut self) {
        if self.panel().loading {
            return;
        }
        let Some(entry) = self.panel().current().cloned() else {
            return self.panel_mut().parent();
        };
        if entry.directory {
            self.panel_mut().navigate(entry.path);
        } else if !entry.unsupported && archives::supported(&entry.path) {
            let entries = Arc::new(AtomicU64::new(0));
            let count = entries.clone();
            self.archive = Some(ArchiveTask {
                task: Task::spawn(self.context(), move |ctx| {
                    archives::open(entry.path, ctx, |n| count.store(n, Ordering::Relaxed))
                }),
                entries,
                panel: self.active,
            });
        } else {
            self.view();
        }
    }
    fn view(&mut self) {
        if self.panel().loading {
            return;
        }
        let Some(entry) = self.panel().current().filter(|e| !e.directory) else {
            return;
        };
        if entry.unsupported {
            return self.message(
                "View file",
                "Links and special files inside archives are listed for information only. They cannot be viewed or copied.",
            );
        }
        self.viewer = Some(viewer::Viewer::open(
            entry.path.clone(),
            self.context(),
            self.image_picker.clone(),
        ));
    }
    fn edit(&mut self) {
        if self.panel().loading {
            return;
        }
        if !self.panel().path.fs.capabilities().write {
            return self.message(
                "Read-only archive",
                "Copy the file to a local directory before editing.",
            );
        }
        let Some(entry) = self.panel().current().filter(|e| !e.directory) else {
            return;
        };
        match entry.path.local_path() {
            Some(local) => self.effects.push(Effect::Edit(local)),
            None => self.message(
                "Editor",
                "Copy this file to a local directory before editing.",
            ),
        }
    }
    pub(super) fn enqueue(&mut self, op: Operation, sources: Vec<VfsPath>, destination: VfsPath) {
        self.start_job(op, sources, destination, false);
    }
    /// The one way to start a job, whether new or retried.
    pub(super) fn start_job(
        &mut self,
        op: Operation,
        sources: Vec<VfsPath>,
        destination: VfsPath,
        reconnect: bool,
    ) {
        let read_only = |p: &VfsPath| !p.fs.capabilities().write;
        if op != Operation::Copy && sources.iter().any(read_only) {
            return self.message(
                "Read-only archive",
                "Archive entries can be viewed and copied out. Modification is unavailable.",
            );
        }
        let writes = matches!(
            op,
            Operation::Copy | Operation::Move | Operation::Rename | Operation::Mkdir
        );
        if writes && read_only(&destination) {
            return self.message(
                "Read-only destination",
                "Leave the archive in the destination panel first.",
            );
        }
        if op == Operation::Trash && sources.iter().any(|s| !s.fs.capabilities().trash) {
            return self.message("Trash unavailable", "This filesystem has no trash. Use F8 and explicitly choose Permanently delete to remove remote files.");
        }
        if sources.is_empty() && op != Operation::Mkdir {
            return;
        }
        let resources = jobs::resources(op, &sources, &destination);
        if self
            .jobs
            .iter()
            .any(|job| !lock(&job.progress).done && jobs::overlaps(&resources, &job.resources))
        {
            return self.message("Paths in use", "A running job uses these paths. Wait or cancel it in Background jobs; unrelated jobs can run together.");
        }
        self.jobs.push(jobs::start_inner(
            op,
            sources,
            destination,
            self.context(),
            reconnect,
        ));
        self.job_cursor = self.jobs.len() - 1;
        self.status = "Working in background · F9 → Background jobs".into();
    }
    pub fn connect_url(&mut self, value: String, panel: usize) {
        if self.connecting.is_some() {
            self.pending_connections.push_back((value, panel));
        } else {
            self.resolve_path(value, None, Purpose::Goto, panel);
        }
    }
    pub(super) fn resolve_path(
        &mut self,
        value: String,
        existing: Option<VfsPath>,
        purpose: Purpose,
        panel: usize,
    ) {
        let check_directory = matches!(purpose, Purpose::Goto);
        let task = Task::spawn(self.context(), move |ctx| {
            let path = match existing {
                Some(path) => path,
                None => remote::connect_path(&value, ctx)?,
            };
            if check_directory {
                anyhow::ensure!(
                    path.metadata(true, ctx)?.kind == Kind::Directory,
                    "Not an accessible directory"
                );
            }
            ctx.check()?;
            Ok(path)
        });
        self.connecting = Some(PathTask {
            task,
            panel,
            purpose,
        });
    }
}
