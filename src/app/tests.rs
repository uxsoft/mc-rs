use super::*;
use crate::menu::Action;
use crossterm::event::{KeyCode as K, KeyModifiers as M, MouseButton};
use ratatui::Terminal;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize},
};

// Windows reserves `?` in filenames; `[` is glob punctuation that is legal there.
#[cfg(windows)]
const PUNCTUATED: &str = "a[literal";
#[cfg(not(windows))]
const PUNCTUATED: &str = "a?literal";

fn fixture() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "Alpha.txt",
        "Alpine.txt",
        "beta.txt",
        PUNCTUATED,
        "Éclair.txt",
    ] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    std::fs::create_dir(dir.path().join("Zoo")).unwrap();
    let mut app = App::new(dir.path().to_owned(), dir.path().to_owned());
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.panels.iter().any(|p| p.is_busy()) {
        app.poll();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    (dir, app)
}
fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(KeyEvent::new(K::Char(c), M::NONE));
    }
}
fn name(app: &App) -> &str {
    &app.panel().current().unwrap().name
}

#[test]
fn delayed_destination_keeps_captured_sources() {
    let (dir, mut app) = fixture();
    type_text(&mut app, "Alpha");
    let original = app.panel().sources();
    app.act(Action::function(5).unwrap());
    let Some(Dialog::Input { purpose, .. }) = app.dialog.take() else {
        panic!("Missing copy dialog")
    };
    let (tx, receiver) = mpsc::channel::<VfsPath>();
    app.connecting = Some(PathTask {
        task: Task::spawn(Context::default(), move |_| Ok(receiver.recv()?)),
        panel: app.active,
        purpose,
    });
    app.panel_mut().cursor = 0;
    tx.send(dir.path().join("delayed-copy").into()).unwrap();
    while app.connecting.is_some() {
        app.poll();
        std::thread::yield_now();
    }
    assert_eq!(app.jobs[0].sources, original);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.jobs[0].progress.lock().unwrap().done {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("delayed-copy")).unwrap(),
        "Alpha.txt"
    );
}

#[test]
fn long_search_results_draw_and_click_one_row_each_after_resize() {
    let (_dir, mut app) = fixture();
    app.search = Some(Search {
        results: Arc::new(Mutex::new(
            (0..30)
                .map(|i| app.panel().path.join(format!("{i}-{}", "long".repeat(40))))
                .collect(),
        )),
        done: Arc::new(AtomicBool::new(true)),
        cancel: Arc::new(AtomicBool::new(false)),
        errors: Arc::new(AtomicUsize::new(0)),
        cursor: 20,
    });
    for (width, height) in [(80, 24), (36, 10)] {
        let mut screen =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        screen.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        let view = ui::search_viewport(
            ratatui::layout::Rect::new(0, 0, width, height),
            app.search.as_ref().unwrap().cursor,
        );
        let selected_row =
            view.results.y + (app.search.as_ref().unwrap().cursor - view.start) as u16;
        assert_eq!(
            screen.backend().buffer()[(view.results.x, selected_row)].symbol(),
            "›"
        );
        app.mouse(event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: view.results.x,
            row: view.results.y,
            modifiers: M::NONE,
        });
        assert_eq!(app.search.as_ref().unwrap().cursor, view.start);
    }
}

#[test]
fn new_jobs_and_retries_share_overlap_rejection_and_status_is_drawn() {
    let (_dir, mut app) = fixture();
    let source = app.panel().path.join("Alpha.txt");
    let destination = app.panel().path.join("target");
    let job = |done, error| Job {
        operation: Operation::Copy,
        sources: vec![source.clone()],
        destination: destination.clone(),
        started: Instant::now(),
        resources: jobs::resources(Operation::Copy, std::slice::from_ref(&source), &destination),
        title: "Copy".into(),
        progress: Arc::new(Mutex::new(jobs::Progress {
            done,
            error,
            ..Default::default()
        })),
        cancel: Arc::new(AtomicBool::new(false)),
        reported: false,
    };
    app.jobs.push(job(false, None));
    app.enqueue(Operation::Copy, vec![source.clone()], destination.clone());
    assert!(matches!(&app.dialog, Some(Dialog::Message { title, .. }) if title == "Paths in use"));
    app.jobs.push(job(true, Some("Disconnected".into())));
    app.job_cursor = 1;
    app.dialog = Some(Dialog::Jobs);
    app.key(KeyEvent::from(K::Char('r')));
    assert_eq!(app.jobs.len(), 2);
    assert!(matches!(&app.dialog, Some(Dialog::Message { title, .. }) if title == "Paths in use"));
    app.dialog = None;
    app.status = Status::Failure("Readable failure".into());
    let mut screen = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    screen.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let text = screen
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(text.contains("Failed: Readable failure"));
    app.jobs[0].progress.lock().unwrap().done = true;
}

#[test]
fn operation_dialogs_keep_original_sources_after_refresh() {
    for key in [5, 6, 8] {
        let (dir, mut app) = fixture();
        type_text(&mut app, "Alpha");
        let original = app.panel().sources();
        app.act(Action::function(key).unwrap());
        std::fs::remove_file(&original[0].path).unwrap();
        app.jobs.push(jobs::start(
            Operation::Mkdir,
            vec![],
            dir.path().join("background").into(),
            Context::default(),
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.jobs[0].progress.lock().unwrap().done {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        app.poll(); // Completion refreshes both panels while the dialog remains open.
        while app.panel().is_busy() {
            app.poll();
            std::thread::yield_now();
        }
        match app.dialog.as_mut().unwrap() {
            Dialog::Delete { sources, permanent } => {
                assert_eq!(*sources, original);
                *permanent = true;
            }
            Dialog::Input { purpose, value, .. } => {
                match purpose {
                    Purpose::Copy(sources) | Purpose::Move(sources) => {
                        assert_eq!(*sources, original)
                    }
                    _ => panic!("Wrong purpose"),
                }
                *value = dir.path().join("destination").display().to_string();
            }
            _ => panic!("Wrong dialog"),
        }
        app.key(KeyEvent::from(K::Enter));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.jobs.last().unwrap().progress.lock().unwrap().done {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        app.poll();
        assert_eq!(app.jobs.last().unwrap().sources, original);
        assert!(matches!(app.status, Status::Failure(_)));
        assert!(dir.path().join("Alpine.txt").exists());
        assert!(!dir.path().join("destination").exists());
    }
}

#[test]
fn typing_matches_names_cycles_wraps_and_edits_unicode() {
    let (_dir, mut app) = fixture();
    type_text(&mut app, "AL");
    assert_eq!(name(&app), "Alpha.txt");
    for expected in ["Alpine.txt", "Alpha.txt"] {
        app.key(KeyEvent::new(K::Char('s'), M::CONTROL));
        assert_eq!(name(&app), expected);
    }
    type_text(&mut app, "x");
    assert!(!app.quick_found);
    assert_eq!(name(&app), "Alpha.txt");
    app.key(KeyEvent::new(K::Backspace, M::NONE));
    assert!(app.quick_found);
    app.key(KeyEvent::new(K::Esc, M::NONE));
    type_text(&mut app, "é");
    assert_eq!(name(&app), "Éclair.txt");
    app.key(KeyEvent::new(K::Backspace, M::NONE));
    assert!(app.quick.is_empty());
    type_text(&mut app, &PUNCTUATED[..2]);
    assert_eq!(name(&app), PUNCTUATED); // Auto navigation treats punctuation literally.
    app.clear_quick();
    type_text(&mut app, "z");
    assert_eq!(name(&app), "Zoo");
}

#[test]
fn timeout_shortcuts_panels_and_escape_keep_their_roles() {
    let (_dir, mut app) = fixture();
    type_text(&mut app, "al");
    app.quick_typed = Some(Instant::now() - Duration::from_secs(2));
    type_text(&mut app, "b");
    assert_eq!(app.quick, "b");
    assert_eq!(name(&app), "beta.txt");
    let path = app.panel().current().unwrap().path.clone();
    app.key(KeyEvent::new(K::Char(' '), M::NONE));
    assert!(app.quick.is_empty());
    assert!(app.panel().selected.contains(&path));
    type_text(&mut app, "al");
    app.key(KeyEvent::new(K::Tab, M::NONE));
    assert_eq!(app.active, 1);
    assert!(app.quick.is_empty());
    type_text(&mut app, "z");
    app.key(KeyEvent::new(K::Esc, M::NONE));
    assert!(app.escape.is_none()); // Next ordinary character must not become Alt+key.
    type_text(&mut app, "b");
    assert_eq!(name(&app), "beta.txt");
    app.key(KeyEvent::new(K::Char('+'), M::SHIFT));
    assert!(matches!(
        app.dialog,
        Some(Dialog::Input {
            purpose: Purpose::Select,
            ..
        })
    ));
    assert!(app.quick.is_empty());
    type_text(&mut app, "b");
    assert!(app.quick.is_empty()); // Dialog text is never intercepted.
    app.dialog = None;
    app.key(KeyEvent::new(K::Esc, M::NONE));
    app.key(KeyEvent::new(K::Char('9'), M::NONE));
    assert!(app.menu.is_some()); // Esc+digit MC function-key alternative remains.
}

#[test]
fn explicit_search_stays_active_and_empty_panels_are_safe() {
    let (_dir, mut app) = fixture();
    app.key(KeyEvent::new(K::Char('s'), M::CONTROL));
    type_text(&mut app, "*txt");
    assert!(app.quick_typed.is_none());
    assert!(app.quick_found);
    app.expire_quick();
    assert!(!app.quick.is_empty());
    app.panels[app.active].entries.clear();
    app.key(KeyEvent::new(K::Char('s'), M::ALT));
    assert!(!app.quick_found);
    app.clear_quick();
    type_text(&mut app, "missing");
    assert!(!app.quick_found);
}

#[test]
fn query_renders_in_existing_border_and_scrolls_to_match() {
    let (_dir, mut app) = fixture();
    type_text(&mut app, "é");
    let mut screen = Terminal::new(ratatui::backend::TestBackend::new(100, 10)).unwrap();
    screen.draw(|f| ui::draw(f, &mut app)).unwrap();
    assert!(app.panel().offset > 0);
    let text: String = screen
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("Find: é"));
    assert!(text.contains("Éclair.txt"));
    type_text(&mut app, "zz");
    screen.draw(|f| ui::draw(f, &mut app)).unwrap();
    let text: String = screen
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("No match"));
}
fn finish_jobs(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.poll();
        let reported = app.jobs.iter().all(|j| j.reported);
        if reported && app.panels.iter().all(|p| !p.is_busy()) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
#[test]
fn f2_renames_only_highlighted_item_and_reveals_new_name() {
    let (dir, mut app) = fixture();
    let other = app.panel().path.join("beta.txt");
    app.panel_mut().selected.insert(other.clone());
    type_text(&mut app, "alp");
    app.key(KeyEvent::new(K::F(2), M::NONE));
    assert!(
        matches!(&app.dialog, Some(Dialog::Input { value, purpose: Purpose::Rename(_), .. }) if value == "Alpha.txt")
    );
    app.key(KeyEvent::new(K::Char('u'), M::CONTROL));
    type_text(&mut app, "renamed é.txt");
    app.key(KeyEvent::new(K::Enter, M::NONE));
    finish_jobs(&mut app);
    assert!(
        app.jobs
            .last()
            .unwrap()
            .progress
            .lock()
            .unwrap()
            .error
            .is_none()
    );
    assert!(!dir.path().join("Alpha.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("renamed é.txt")).unwrap(),
        "Alpha.txt"
    );
    assert_eq!(name(&app), "renamed é.txt");
    assert!(app.panel().selected.contains(&other));
    assert!(dir.path().join("beta.txt").exists());
}
#[test]
fn rename_rejects_paths_existing_names_and_parent_and_supports_directories() {
    let (dir, mut app) = fixture();
    app.key(KeyEvent::new(K::F(2), M::NONE));
    assert!(app.dialog.is_none()); // Parent row cannot be renamed.
    let source = app.panel().path.join("Alpha.txt");
    for invalid in ["", ".", "..", "../escape", "a/b", "a\\b", "a\0b"] {
        app.submit(Purpose::Rename(source.clone()), invalid.into());
        assert!(matches!(app.dialog, Some(Dialog::Message { .. })));
        assert!(app.jobs.is_empty());
        app.dialog = None;
    }
    app.submit(Purpose::Rename(source.clone()), "Alpha.txt".into());
    assert!(app.jobs.is_empty());
    for existing in ["beta.txt", "Zoo"] {
        app.submit(Purpose::Rename(source.clone()), existing.into());
        finish_jobs(&mut app);
        assert!(
            app.jobs
                .last()
                .unwrap()
                .progress
                .lock()
                .unwrap()
                .error
                .is_some()
        );
        assert!(source.local_path().unwrap().exists());
        assert!(!dir.path().join("Zoo/Alpha.txt").exists());
        app.dialog = None;
    }
    let folder = app.panel().path.join("Zoo");
    std::fs::write(dir.path().join("Zoo/child"), "kept").unwrap();
    app.submit(Purpose::Rename(folder), "renamed directory".into());
    finish_jobs(&mut app);
    assert!(
        app.jobs
            .last()
            .unwrap()
            .progress
            .lock()
            .unwrap()
            .error
            .is_none()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("renamed directory/child")).unwrap(),
        "kept"
    );
    type_text(&mut app, "beta");
    app.key(KeyEvent::new(K::F(2), M::NONE));
    app.key(KeyEvent::new(K::Esc, M::NONE));
    assert!(app.dialog.is_none());
    assert!(dir.path().join("beta.txt").exists());
}
#[test]
fn f3_is_read_only_and_preserves_panel_state() {
    let (dir, mut app) = fixture();
    app.panel_mut().cursor = app
        .panel()
        .entries
        .iter()
        .position(|e| !e.directory)
        .unwrap()
        + 1;
    app.panel_mut().toggle();
    let cursor = app.panel().cursor;
    let selected = app.panel().selected.clone();
    let path = app.panel().current().unwrap().path.clone();
    let original = std::fs::read(path.local_path().unwrap()).unwrap();
    app.act(Action::function(3).unwrap());
    assert!(app.viewer.is_some());

    for code in [
        K::F(2),
        K::F(4),
        K::F(5),
        K::F(8),
        K::F(10),
        K::Delete,
        K::Char('x'),
        K::Tab,
    ] {
        app.key(KeyEvent::new(code, M::NONE));
    }
    assert!(app.dialog.is_none());
    assert!(app.jobs.is_empty());
    assert!(!app.quit);
    assert_eq!(app.active, 0);
    // The fixed test backend has no real cursor to query during Terminal::clear.
    // PTY tests verify the actual close/redraw; state restoration precedes that I/O.
    app.key(KeyEvent::new(K::Esc, M::NONE));
    assert!(app.viewer.is_none());
    assert_eq!(app.panel().cursor, cursor);
    assert_eq!(app.panel().selected, selected);
    assert_eq!(std::fs::read(path.local_path().unwrap()).unwrap(), original);
    drop(dir);
}

fn click(app: &mut App, area: Rect) {
    app.mouse(event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: M::NONE,
    });
}
fn draw(app: &mut App) -> String {
    let mut screen = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    screen.draw(|f| ui::draw(f, app)).unwrap();
    let cells = &screen.backend().buffer().content;
    cells.iter().map(|c| c.symbol()).collect()
}
fn elapse_guard(app: &mut App) {
    app.poll();
    let (_, since) = app.prompt.as_mut().expect("no prompt on screen");
    *since -= PROMPT_GUARD;
}
#[test]
fn conflict_prompts_wait_for_typing_to_end_and_ignore_keys_already_on_their_way() {
    let (dir, mut app) = fixture();
    let destination = dir.path().join("Zoo");
    std::fs::write(destination.join("Alpha.txt"), "original").unwrap();
    let source = app.panel().path.join("Alpha.txt");
    app.act(Action::Mkdir);
    app.enqueue(Operation::Copy, vec![source], destination.clone().into());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.prompt_held() {
        app.poll();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(app.focus(), Focus::Dialog);
    assert!(draw(&mut app).contains("needs an answer"));
    type_text(&mut app, "ao"); // Belongs to the directory name.
    assert!(matches!(&app.dialog, Some(Dialog::Input { value, .. }) if value == "ao"));
    app.key(KeyEvent::from(K::Esc));
    assert_eq!(app.focus(), Focus::Conflict);
    type_text(&mut app, "o"); // Not drawn yet.
    app.poll();
    type_text(&mut app, "o"); // Drawn only just now.
    assert_eq!(app.focus(), Focus::Conflict);
    elapse_guard(&mut app);
    assert!(draw(&mut app).contains("Destination exists"));
    let skip = app.hits.iter().find(|(_, h)| *h == Hit::Key(K::Char('s')));
    let skip = skip.unwrap().0;
    click(&mut app, skip);
    finish_jobs(&mut app);
    let kept = std::fs::read_to_string(destination.join("Alpha.txt")).unwrap();
    assert_eq!(kept, "original");
}
#[test]
fn a_stuck_worker_never_holds_the_interface() {
    let (_dir, mut app) = fixture();
    let (release, blocked) = mpsc::channel::<()>();
    app.archive = Some(ArchiveTask {
        task: Task::spawn(Context::default(), move |_| {
            let _ = blocked.recv();
            anyhow::bail!("too late")
        }),
        entries: Arc::default(),
        panel: 0,
    });
    assert_eq!(app.focus(), Focus::Archive);
    app.key(KeyEvent::from(K::Esc));
    assert_eq!(app.focus(), Focus::Panels);
    drop(release);
    app.archive = Some(ArchiveTask {
        task: Task::spawn(Context::default(), |_| panic!("bad header")),
        entries: Arc::default(),
        panel: 0,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.archive.is_some() {
        app.poll();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(
        matches!(&app.dialog, Some(Dialog::Message { text, .. }) if text.contains("bad header"))
    );
}
#[test]
fn successful_jobs_release_their_handles_and_finished_ones_can_be_cleared() {
    let (dir, mut app) = fixture();
    let source = app.panel().path.join("Alpha.txt");
    let missing = app.panel().path.join("missing");
    let zoo: VfsPath = dir.path().join("Zoo").into();
    app.enqueue(Operation::Copy, vec![source], zoo.clone());
    finish_jobs(&mut app);
    assert!(app.jobs[0].sources.is_empty());
    app.enqueue(Operation::Copy, vec![missing.clone()], zoo);
    finish_jobs(&mut app);
    assert_eq!(app.jobs[1].sources, [missing]); // Still needed for a retry.
    app.act(Action::Jobs);
    app.key(KeyEvent::from(K::Char('x')));
    assert!(app.jobs.is_empty());
    assert!(matches!(app.dialog, Some(Dialog::Jobs)));
}
#[test]
fn clicks_follow_the_drawn_frame_and_hovering_does_not_change_the_panel() {
    let (_dir, mut app) = fixture();
    draw(&mut app);
    let row = |app: &App, panel, row| {
        let hit = Hit::Row { panel, row };
        app.hits.iter().find(|(_, h)| *h == hit).unwrap().0
    };
    let area = row(&app, 1, 2);
    app.mouse(event::MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x,
        row: area.y,
        modifiers: M::NONE,
    });
    assert_eq!(app.active, 0);
    click(&mut app, area);
    assert_eq!((app.active, app.panel().cursor), (1, 2));
    app.act(Action::Delete);
    draw(&mut app);
    // Nothing below a popup reacts.
    assert!(!app.hits.iter().any(|(_, h)| matches!(h, Hit::Row { .. })));
    let mode = Hit::DeleteMode { permanent: true };
    let area = app.hits.iter().find(|(_, h)| *h == mode).unwrap().0;
    click(&mut app, area);
    assert!(matches!(
        app.dialog,
        Some(Dialog::Delete {
            permanent: true,
            ..
        })
    ));
}
fn ask_password() -> (AuthRequest, mpsc::Receiver<Option<Secret>>) {
    let (reply, answer) = mpsc::sync_channel(1);
    let request = AuthRequest {
        resource: "locked.zip".into(),
        retry: false,
        confirmation: false,
        cancel: Default::default(),
        reply,
    };
    (request, answer)
}
#[test]
fn a_held_password_request_is_announced_and_shown_later() {
    let (_dir, mut app) = fixture();
    app.act(Action::Mkdir);
    let (request, _answer) = ask_password();
    let cancel = request.cancel.clone();
    app.auth_tx.send(request).unwrap();
    app.poll();
    assert_eq!(app.focus(), Focus::Dialog);
    assert!(app.prompt_held());
    assert!(draw(&mut app).contains("needs an answer"));
    cancel.store(true, Ordering::Relaxed);
    app.poll();
    assert!(!app.prompt_held());
    let (request, _answer) = ask_password();
    app.auth_tx.send(request).unwrap();
    app.poll();
    app.key(KeyEvent::from(K::Esc));
    app.poll();
    assert_eq!(app.focus(), Focus::Password);
}
#[test]
fn a_connection_can_ask_for_its_password_above_an_older_message() {
    let (_dir, mut app) = fixture();
    app.message("Connection / directory", "The first server failed");
    let (release, blocked) = mpsc::channel::<()>();
    app.connecting = Some(PathTask {
        task: Task::spawn(Context::default(), move |_| {
            let _ = blocked.recv();
            anyhow::bail!("done")
        }),
        panel: 1,
        purpose: Purpose::Goto,
    });
    let (request, _answer) = ask_password();
    app.auth_tx.send(request).unwrap();
    app.poll();
    assert_eq!(app.focus(), Focus::Password);
    drop(release);
}
#[test]
fn a_running_job_shows_its_current_file_even_after_skipping_a_link() {
    let (dir, mut app) = fixture();
    let source = app.panel().path.join("Alpha.txt");
    app.enqueue(Operation::Copy, vec![source], dir.path().join("Zoo").into());
    finish_jobs(&mut app);
    app.act(Action::Jobs);
    for done in [false, true] {
        let mut p = lock(&app.jobs[0].progress);
        p.done = done;
        p.unsupported = 1;
        p.current = "tree/current-file".into();
        drop(p);
        let screen = draw(&mut app);
        assert_eq!(screen.contains("tree/current-file"), !done);
        assert_eq!(screen.contains("skipped"), done);
    }
}
