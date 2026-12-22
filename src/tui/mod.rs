mod app;
mod browse;
mod draw;
mod worker;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use ratatui::DefaultTerminal;

use crate::config::{FolderPair, RetentionPolicy};
use crate::lock::signal_daemon_reload;
use crate::logutil::{ensure_data_dirs, set_echo_stdio};
use crate::paths::config_path;
use crate::service::{install_daemon, uninstall_daemon};
use crate::rsync::TransferProgress;
use crate::stats::MeasureProgress;

use app::{
    apply_global_field, apply_pair_field, global_field_value, new_pair_id, pair_field_value, App,
    BrowseState, ConfirmDelete, Screen, GLOBAL_FIELDS, PAIR_FIELDS,
};
use browse::{previous_snapshot, visible_entries, BrowseFilter};
use worker::{spawn_worker, WorkRequest};

#[derive(Debug, Clone)]
pub enum WorkEvent {
    BackupProgress(TransferProgress),
    MeasureProgress(MeasureProgress),
    Status(String),
    JobStarted { pair_id: String, kind: String },
    JobFinished {
        pair_id: String,
        ok: bool,
        message: String,
    },
    QueueUpdated {
        running: Option<worker::QueueItem>,
        waiting: Vec<worker::QueueItem>,
        finished: Vec<worker::QueueItem>,
    },
    QueueDone { message: String },
}

#[derive(Debug, Clone)]
enum BrowseRequest {
    Scan {
        generation: u64,
        dest: PathBuf,
        snapshot: String,
        previous: Option<String>,
        rel: PathBuf,
    },
    Cancel,
}

#[derive(Debug, Clone)]
enum BrowseEvent {
    Listed {
        generation: u64,
        entries: Vec<browse::BrowseEntry>,
    },
    Sized {
        generation: u64,
        name: String,
        full_bytes: u64,
        new_bytes: u64,
        kind: browse::EntryKind,
    },
    Progress {
        generation: u64,
        files: u64,
    },
    Done {
        generation: u64,
    },
    Failed {
        generation: u64,
        message: String,
    },
}

pub fn run() -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("TUI requires a terminal; use macsync --daemon for the scheduler".into());
    }
    ensure_data_dirs().map_err(|e| e.to_string())?;
    set_echo_stdio(false);

    let mut app = App::load()?;
    let (req_tx, req_rx) = mpsc::channel();
    let (evt_tx, evt_rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let _worker = spawn_worker(req_rx, evt_tx, cancel.clone());
    let (browse_tx, browse_rx) = mpsc::channel();
    let (browse_evt_tx, browse_evt_rx) = mpsc::channel();
    let browse_cancel = Arc::new(AtomicBool::new(false));
    let _browse = spawn_browse(browse_rx, browse_evt_tx, browse_cancel.clone());

    let mut terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture).map_err(|e| e.to_string())?;
    let result = event_loop(
        &mut terminal,
        &mut app,
        &req_tx,
        &evt_rx,
        &cancel,
        &browse_tx,
        &browse_evt_rx,
        &browse_cancel,
    );
    execute!(io::stdout(), DisableMouseCapture).ok();
    ratatui::restore();
    set_echo_stdio(true);
    result
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    req_tx: &mpsc::Sender<WorkRequest>,
    evt_rx: &mpsc::Receiver<WorkEvent>,
    cancel: &Arc<AtomicBool>,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_evt_rx: &mpsc::Receiver<BrowseEvent>,
    browse_cancel: &Arc<AtomicBool>,
) -> Result<(), String> {
    loop {
        while let Ok(ev) = evt_rx.try_recv() {
            app.apply_event(ev);
        }
        while let Ok(ev) = browse_evt_rx.try_recv() {
            apply_browse_event(app, ev);
        }
        if app.last_refresh.elapsed() >= Duration::from_secs(1) {
            app.refresh_cheap();
        }
        if app.job_running {
            app.refresh_job_log();
        }
        terminal
            .draw(|f| draw::draw(f, app))
            .map_err(|e| e.to_string())?;

        if event::poll(Duration::from_millis(80)).map_err(|e| e.to_string())? {
            match event::read().map_err(|e| e.to_string())? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(app, key, req_tx, cancel, browse_tx, browse_cancel)? {
                        break;
                    }
                }
                Event::Paste(text) => {
                    if app.editing {
                        app.edit_buffer.push_str(&text);
                    }
                }
                Event::Mouse(mouse) => handle_mouse(app, mouse),
                Event::Resize(_, _) => {}
                _ => {}
            }
        }
    }
    Ok(())
}

fn handle_key(
    app: &mut App,
    key: KeyEvent,
    req_tx: &mpsc::Sender<WorkRequest>,
    cancel: &Arc<AtomicBool>,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_cancel: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let code = key.code;
    if app.confirm_delete.is_some() {
        return handle_confirm_delete(app, code, req_tx);
    }
    if app.confirm_uninstall {
        return handle_confirm_uninstall(app, code);
    }
    if app.restore_cmd.is_some() {
        if matches!(code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
            app.restore_cmd = None;
        }
        return Ok(false);
    }
    if app.help {
        app.help = false;
        return Ok(false);
    }
    if matches!(app.screen, Screen::Config | Screen::Global) {
        return handle_config_key(app, key);
    }
    if app.editing {
        return handle_edit_key(app, code);
    }

    if handle_job_view_key(app, code) {
        return Ok(false);
    }

    match code {
        KeyCode::Char('q') | KeyCode::Esc if app.screen == Screen::Home => return Ok(true),
        KeyCode::Char('?') => app.help = true,
        KeyCode::Char('r') => app.refresh_cheap(),
        KeyCode::Char('x') => {
            cancel.store(true, Ordering::SeqCst);
            let _ = req_tx.send(WorkRequest::Cancel);
            app.flash("Cancel requested");
        }
        _ => match app.screen {
            Screen::Home => handle_home(app, code, req_tx),
            Screen::Project => handle_project(app, code, req_tx, browse_tx, browse_cancel),
            Screen::Daemon => handle_daemon(app, code),
            Screen::Help => {
                if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
                    app.screen = app.prev_screen;
                }
            }
            Screen::Browse => handle_browse(app, code, browse_tx, browse_cancel),
            Screen::Config | Screen::Global => {}
        },
    }
    Ok(false)
}

fn handle_job_view_key(app: &mut App, code: KeyCode) -> bool {
    if !app.tui_job_view() {
        return false;
    }
    match code {
        // `j` is vim-down on Home, Project, and Browse, so the job view uses `J`.
        KeyCode::Char('J') => {
            app.toggle_job_modal();
            true
        }
        KeyCode::Esc if app.job_modal_open() => {
            app.minimize_job_modal();
            true
        }
        _ => false,
    }
}

fn handle_home(app: &mut App, code: KeyCode, req_tx: &mpsc::Sender<WorkRequest>) {
    match code {
        KeyCode::Down | KeyCode::Char('j') => {
            if app.selected + 1 < app.rows.len() {
                app.selected += 1;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected = app.selected.saturating_sub(1);
        }
        KeyCode::Enter => {
            if app.rows.is_empty() {
                app.flash("No projects yet. Press a to add the first one.");
            } else {
                app.screen = Screen::Project;
                app.snap_selected = 0;
                app.snap_table = ratatui::widgets::TableState::default();
                app.refresh_project_detail();
            }
        }
        KeyCode::Char('b') => start_backup(app, req_tx, false),
        KeyCode::Char('B') => start_backup(app, req_tx, true),
        KeyCode::Char('d') => app.screen = Screen::Daemon,
        KeyCode::Char('g') => open_global(app),
        KeyCode::Char('a') => add_pair(app),
        KeyCode::Char('c') => {
            if app.selected_pair().is_some() {
                open_config(app);
            } else {
                app.flash("No project to edit. Press a to add one.");
            }
        }
        _ => {}
    }
}

fn handle_project(
    app: &mut App,
    code: KeyCode,
    req_tx: &mpsc::Sender<WorkRequest>,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_cancel: &Arc<AtomicBool>,
) {
    match code {
        KeyCode::Esc | KeyCode::Char('q') => app.screen = Screen::Home,
        KeyCode::Down | KeyCode::Char('j') => {
            if app.snap_selected + 1 < app.snaps.len() {
                app.snap_selected += 1;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.snap_selected = app.snap_selected.saturating_sub(1);
        }
        KeyCode::Char('b') => start_backup(app, req_tx, false),
        KeyCode::Char('i') => {
            if app.job_running {
                app.flash("A job is already running");
                return;
            }
            if let Some(pair_id) = app.selected_pair().map(|p| p.id.clone()) {
                app.job_running = true;
                app.job_modal_maximized = true;
                let _ = req_tx.send(WorkRequest::Integrity { pair_id });
            }
        }
        KeyCode::Char('m') => {
            if app.job_running {
                app.flash("A job is already running");
                return;
            }
            if let Some(row) = app.rows.get(app.selected) {
                if row.inprogress {
                    app.flash("Cannot measure while an incomplete snapshot is present");
                    return;
                }
                app.job_running = true;
                app.job_kind = "measure".into();
                app.job_pair = row.id.clone();
                app.job_modal_maximized = true;
                app.measure_progress = None;
                let _ = req_tx.send(WorkRequest::Measure {
                    pair_id: row.id.clone(),
                });
            }
        }
        KeyCode::Char('M') => {
            if app.job_running {
                app.flash("A job is already running");
                return;
            }
            if let Some(row) = app.rows.get(app.selected) {
                if crate::config::source_is_remote(&row.source) {
                    app.flash("Source size is only available for a local folder");
                    return;
                }
                app.job_running = true;
                app.job_kind = "measure".into();
                app.job_pair = row.id.clone();
                app.job_modal_maximized = true;
                app.measure_progress = None;
                let _ = req_tx.send(WorkRequest::MeasureSource {
                    pair_id: row.id.clone(),
                });
            }
        }
        KeyCode::Char('c') => open_config(app),
        KeyCode::Enter => open_browse(app, browse_tx, browse_cancel),
        KeyCode::Char('e') => {
            if let Some(cmd) = app.restore_command() {
                let _ = copy_clipboard(&cmd);
                app.restore_cmd = Some(cmd);
            } else {
                app.flash("Select a snapshot first");
            }
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            if let Err(e) = app.begin_delete_confirm() {
                app.flash(e);
            }
        }
        _ => {}
    }
}

fn handle_confirm_delete(
    app: &mut App,
    code: KeyCode,
    req_tx: &mpsc::Sender<WorkRequest>,
) -> Result<bool, String> {
    match code {
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('q') => {
            app.confirm_delete = None;
        }
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            let Some(ConfirmDelete {
                pair_id, snapshot, ..
            }) = app.confirm_delete.take()
            else {
                return Ok(false);
            };
            if app.job_running {
                app.flash("A job is already running");
                return Ok(false);
            }
            app.job_running = true;
            app.job_kind = "delete".into();
            app.job_pair = pair_id.clone();
            app.job_modal_maximized = true;
            let _ = req_tx.send(WorkRequest::DeleteSnapshot { pair_id, snapshot });
        }
        _ => {}
    }
    Ok(false)
}

fn open_config(app: &mut App) {
    app.screen = Screen::Config;
    app.edit_field = 0;
    begin_edit(app);
}

fn open_global(app: &mut App) {
    app.screen = Screen::Global;
    app.edit_field = 0;
    begin_edit(app);
}

fn current_fields(app: &App) -> &'static [&'static str] {
    if app.screen == Screen::Global {
        GLOBAL_FIELDS
    } else {
        PAIR_FIELDS
    }
}

fn current_field_value(app: &App) -> String {
    let fields = current_fields(app);
    let field = fields.get(app.edit_field).copied().unwrap_or("");
    if app.screen == Screen::Global {
        global_field_value(&app.cfg, field)
    } else if let Some(pair) = app.selected_pair() {
        pair_field_value(pair, field)
    } else {
        String::new()
    }
}

fn begin_edit(app: &mut App) {
    app.editing = true;
    app.edit_buffer = current_field_value(app);
}

fn commit_edit(app: &mut App) -> Result<(), String> {
    if !app.editing {
        return Ok(());
    }
    let fields = current_fields(app);
    let Some(field) = fields.get(app.edit_field).copied() else {
        return Ok(());
    };
    let value = app.edit_buffer.clone();
    if app.screen == Screen::Global {
        apply_global_field(&mut app.cfg, field, &value)?;
    } else if let Some(id) = app.selected_pair().map(|p| p.id.clone()) {
        if let Some(pair) = app.cfg.pair_by_id_mut(&id) {
            apply_pair_field(pair, field, &value)?;
        }
    }
    Ok(())
}

fn move_edit_field(app: &mut App, delta: isize) {
    if let Err(e) = commit_edit(app) {
        app.flash(e);
        return;
    }
    let len = current_fields(app).len();
    if len == 0 {
        return;
    }
    let next = app.edit_field as isize + delta;
    if next >= 0 && (next as usize) < len {
        app.edit_field = next as usize;
    }
    begin_edit(app);
}

fn handle_config_key(app: &mut App, key: KeyEvent) -> Result<bool, String> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => {
            if let Err(e) = commit_edit(app) {
                app.flash(e);
                return Ok(false);
            }
            app.editing = false;
            app.edit_buffer.clear();
            app.screen = if app.screen == Screen::Global {
                Screen::Home
            } else {
                Screen::Project
            };
        }
        KeyCode::Char('s') | KeyCode::Char('S') if ctrl => save_from_form(app),
        KeyCode::F(2) => save_from_form(app),
        KeyCode::Char('t') | KeyCode::Char('T') if ctrl && app.screen == Screen::Global => {
            test_notify_from_form(app);
        }
        KeyCode::Char('x') if ctrl && app.screen == Screen::Config => {
            let _ = commit_edit(app);
            remove_selected_pair(app);
        }
        KeyCode::Down | KeyCode::Tab => move_edit_field(app, 1),
        KeyCode::Up | KeyCode::BackTab => move_edit_field(app, -1),
        KeyCode::Enter => move_edit_field(app, 1),
        KeyCode::Char(' ') => {
            let field = current_fields(app)
                .get(app.edit_field)
                .copied()
                .unwrap_or("");
            if field == "enabled" || field == "read_only" {
                let next = if app.edit_buffer.trim() == "true" {
                    "false"
                } else {
                    "true"
                };
                app.edit_buffer = next.into();
                let _ = commit_edit(app);
                begin_edit(app);
            } else {
                app.edit_buffer.push(' ');
            }
        }
        KeyCode::Backspace => {
            app.edit_buffer.pop();
        }
        KeyCode::Char(c) if !ctrl => app.edit_buffer.push(c),
        _ => {}
    }
    Ok(false)
}

fn handle_daemon(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Esc | KeyCode::Char('q') => app.screen = Screen::Home,
        KeyCode::Char('R') => match signal_daemon_reload() {
            Ok(()) => {
                app.config_dirty_reload = false;
                app.flash("Sent reload to daemon");
            }
            Err(e) => app.flash(e),
        },
        KeyCode::Char('i') => match install_daemon() {
            Ok(msg) => {
                app.refresh_cheap();
                app.flash(msg);
            }
            Err(e) => app.flash(e),
        },
        KeyCode::Char('u') => {
            if app.service_installed {
                app.confirm_uninstall = true;
            } else {
                app.flash("Daemon service is not installed");
            }
        }
        _ => {}
    }
}

fn handle_confirm_uninstall(app: &mut App, code: KeyCode) -> Result<bool, String> {
    match code {
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('q') => {
            app.confirm_uninstall = false;
        }
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            app.confirm_uninstall = false;
            match uninstall_daemon() {
                Ok(msg) => {
                    app.refresh_cheap();
                    app.flash(msg);
                }
                Err(e) => app.flash(e),
            }
        }
        _ => {}
    }
    Ok(false)
}

fn handle_edit_key(app: &mut App, code: KeyCode) -> Result<bool, String> {
    match code {
        KeyCode::Esc => {
            app.editing = false;
            app.edit_buffer.clear();
        }
        KeyCode::Enter => {
            if let Err(e) = commit_edit(app) {
                app.flash(e);
            } else {
                app.editing = false;
                app.edit_buffer.clear();
            }
        }
        KeyCode::Backspace => {
            app.edit_buffer.pop();
        }
        KeyCode::Char(c) => app.edit_buffer.push(c),
        _ => {}
    }
    Ok(false)
}

fn handle_mouse(app: &mut App, mouse: crossterm::event::MouseEvent) {
    if app.confirm_delete.is_some() || app.confirm_uninstall || app.restore_cmd.is_some() {
        return;
    }
    match mouse.kind {
        MouseEventKind::ScrollDown => match app.screen {
            Screen::Home => {
                if app.selected + 1 < app.rows.len() {
                    app.selected += 1;
                }
            }
            Screen::Project => {
                if app.snap_selected + 1 < app.snaps.len() {
                    app.snap_selected += 1;
                }
            }
            Screen::Browse => {
                if let Some(browse) = app.browse.as_mut() {
                    let visible = visible_entries(&browse.entries, browse.filter);
                    if browse.selected + 1 < visible.len() {
                        browse.selected += 1;
                    }
                }
            }
            _ => {}
        },
        MouseEventKind::ScrollUp => match app.screen {
            Screen::Home => app.selected = app.selected.saturating_sub(1),
            Screen::Project => app.snap_selected = app.snap_selected.saturating_sub(1),
            Screen::Browse => {
                if let Some(browse) = app.browse.as_mut() {
                    browse.selected = browse.selected.saturating_sub(1);
                }
            }
            _ => {}
        },
        MouseEventKind::Down(MouseButton::Left) => {
            // Header is row 0, table header row 2 inside the bordered body.
            let row = mouse.row;
            if app.screen == Screen::Home && row >= app.home_click_row {
                let idx = (row - app.home_click_row) as usize;
                if idx < app.rows.len() {
                    if app.selected == idx {
                        app.screen = Screen::Project;
                        app.snap_selected = 0;
                        app.snap_table = ratatui::widgets::TableState::default();
                        app.refresh_project_detail();
                    } else {
                        app.selected = idx;
                    }
                }
            } else if app.screen == Screen::Project && row >= app.snap_click_row {
                let idx = app.snap_table.offset() + (row - app.snap_click_row) as usize;
                if idx < app.snaps.len() {
                    if app.snap_selected == idx {
                        // Second click opens the snapshot browser; keyboard Enter does the same.
                    } else {
                        app.snap_selected = idx;
                    }
                }
            } else if app.screen == Screen::Browse {
                if let Some(browse) = app.browse.as_mut() {
                    if row >= browse.click_row {
                        let vis = browse.table.offset() + (row - browse.click_row) as usize;
                        let visible = visible_entries(&browse.entries, browse.filter);
                        if vis < visible.len() {
                            browse.selected = vis;
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn open_browse(
    app: &mut App,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_cancel: &Arc<AtomicBool>,
) {
    let Some(pair) = app.selected_pair().cloned() else {
        return;
    };
    let Some(snap) = app.snaps.get(app.snap_selected) else {
        app.flash("Select a snapshot first");
        return;
    };
    let names: Vec<String> = app.snaps.iter().map(|s| s.name.clone()).collect();
    let previous = previous_snapshot(&names, app.snap_selected);
    app.browse = Some(BrowseState {
        snapshot: snap.name.clone(),
        previous,
        dest: PathBuf::from(pair.destination),
        rel: PathBuf::new(),
        entries: Vec::new(),
        selected: 0,
        filter: BrowseFilter::All,
        loading: true,
        sizing: false,
        files_seen: 0,
        generation: 1,
        table: ratatui::widgets::TableState::default(),
        click_row: 0,
        error: None,
    });
    app.screen = Screen::Browse;
    request_browse_scan(app, browse_tx, browse_cancel);
}

fn request_browse_scan(
    app: &mut App,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_cancel: &Arc<AtomicBool>,
) {
    let Some(browse) = app.browse.as_mut() else {
        return;
    };
    browse_cancel.store(true, Ordering::SeqCst);
    browse.generation = browse.generation.saturating_add(1);
    browse.loading = true;
    browse.sizing = false;
    browse.files_seen = 0;
    browse.entries.clear();
    browse.selected = 0;
    browse.error = None;
    let _ = browse_tx.send(BrowseRequest::Cancel);
    browse_cancel.store(false, Ordering::SeqCst);
    let _ = browse_tx.send(BrowseRequest::Scan {
        generation: browse.generation,
        dest: browse.dest.clone(),
        snapshot: browse.snapshot.clone(),
        previous: browse.previous.clone(),
        rel: browse.rel.clone(),
    });
}

fn apply_browse_event(app: &mut App, ev: BrowseEvent) {
    let Some(browse) = app.browse.as_mut() else {
        return;
    };
    match ev {
        BrowseEvent::Listed {
            generation,
            entries,
        } if generation == browse.generation => {
            browse.entries = entries;
            browse.loading = false;
            browse.sizing = browse.entries.iter().any(|e| e.is_dir);
            browse.selected = 0;
        }
        BrowseEvent::Sized {
            generation,
            name,
            full_bytes,
            new_bytes,
            kind,
        } if generation == browse.generation => {
            if let Some(entry) = browse.entries.iter_mut().find(|e| e.name == name) {
                entry.full_bytes = Some(full_bytes);
                entry.new_bytes = Some(new_bytes);
                entry.kind = kind;
            }
        }
        BrowseEvent::Progress { generation, files } if generation == browse.generation => {
            browse.files_seen = files;
        }
        BrowseEvent::Done { generation } if generation == browse.generation => {
            browse.sizing = false;
            browse.loading = false;
        }
        BrowseEvent::Failed {
            generation,
            message,
        } if generation == browse.generation => {
            browse.loading = false;
            browse.sizing = false;
            browse.error = Some(message);
        }
        _ => {}
    }
}

fn handle_browse(
    app: &mut App,
    code: KeyCode,
    browse_tx: &mpsc::Sender<BrowseRequest>,
    browse_cancel: &Arc<AtomicBool>,
) {
    match code {
        KeyCode::Esc | KeyCode::Char('q') => {
            browse_cancel.store(true, Ordering::SeqCst);
            let _ = browse_tx.send(BrowseRequest::Cancel);
            app.browse = None;
            app.screen = Screen::Project;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some(browse) = app.browse.as_mut() {
                let visible = visible_entries(&browse.entries, browse.filter);
                if browse.selected + 1 < visible.len() {
                    browse.selected += 1;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(browse) = app.browse.as_mut() {
                browse.selected = browse.selected.saturating_sub(1);
            }
        }
        KeyCode::Char('f') => {
            if let Some(browse) = app.browse.as_mut() {
                browse.filter = match browse.filter {
                    BrowseFilter::All => BrowseFilter::Modified,
                    BrowseFilter::Modified => BrowseFilter::All,
                };
                browse.selected = 0;
            }
        }
        KeyCode::Enter | KeyCode::Right => {
            let next = app.browse.as_ref().and_then(|browse| {
                let visible = visible_entries(&browse.entries, browse.filter);
                let idx = *visible.get(browse.selected)?;
                let entry = browse.entries.get(idx)?;
                if entry.is_dir {
                    Some(browse.rel.join(&entry.name))
                } else {
                    None
                }
            });
            if let Some(rel) = next {
                if let Some(browse) = app.browse.as_mut() {
                    browse.rel = rel;
                }
                request_browse_scan(app, browse_tx, browse_cancel);
            }
        }
        KeyCode::Backspace | KeyCode::Left => {
            let go_up = app
                .browse
                .as_ref()
                .map(|b| !b.rel.as_os_str().is_empty())
                .unwrap_or(false);
            if go_up {
                if let Some(browse) = app.browse.as_mut() {
                    browse.rel.pop();
                }
                request_browse_scan(app, browse_tx, browse_cancel);
            } else {
                browse_cancel.store(true, Ordering::SeqCst);
                app.browse = None;
                app.screen = Screen::Project;
            }
        }
        _ => {}
    }
}

fn spawn_browse(
    req_rx: mpsc::Receiver<BrowseRequest>,
    evt_tx: mpsc::Sender<BrowseEvent>,
    cancel: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(req) = req_rx.recv() {
            match req {
                BrowseRequest::Cancel => {
                    cancel.store(true, Ordering::SeqCst);
                }
                BrowseRequest::Scan {
                    generation,
                    dest,
                    snapshot,
                    previous,
                    rel,
                } => {
                    cancel.store(false, Ordering::SeqCst);
                    let snap_root = dest.join(&snapshot);
                    let prev_root = previous.as_ref().map(|p| dest.join(p));
                    match browse::list_level(&snap_root, prev_root.as_deref(), &rel) {
                        Ok(entries) => {
                            let dirs: Vec<String> = entries
                                .iter()
                                .filter(|e| e.is_dir)
                                .map(|e| e.name.clone())
                                .collect();
                            let _ = evt_tx.send(BrowseEvent::Listed {
                                generation,
                                entries,
                            });
                            for name in dirs {
                                if cancel.load(Ordering::SeqCst) {
                                    break;
                                }
                                let child = if rel.as_os_str().is_empty() {
                                    PathBuf::from(&name)
                                } else {
                                    rel.join(&name)
                                };
                                let evt = evt_tx.clone();
                                match browse::size_folder(
                                    &snap_root,
                                    prev_root.as_deref(),
                                    &child,
                                    &cancel,
                                    |files| {
                                        let _ = evt.send(BrowseEvent::Progress {
                                            generation,
                                            files,
                                        });
                                    },
                                ) {
                                    Ok((full_bytes, new_bytes, kind)) => {
                                        let _ = evt_tx.send(BrowseEvent::Sized {
                                            generation,
                                            name,
                                            full_bytes,
                                            new_bytes,
                                            kind,
                                        });
                                    }
                                    Err(_) => break,
                                }
                            }
                            let _ = evt_tx.send(BrowseEvent::Done { generation });
                        }
                        Err(message) => {
                            let _ = evt_tx.send(BrowseEvent::Failed {
                                generation,
                                message,
                            });
                        }
                    }
                }
            }
        }
    })
}

fn start_backup(app: &mut App, req_tx: &mpsc::Sender<WorkRequest>, all: bool) {
    if app.job_running {
        app.flash("A job is already running");
        return;
    }
    let ids: Vec<String> = if all {
        app.cfg
            .pair
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id.clone())
            .collect()
    } else if let Some(pair) = app.selected_pair() {
        vec![pair.id.clone()]
    } else {
        Vec::new()
    };
    if ids.is_empty() {
        app.flash("No pair to back up");
        return;
    }
    app.job_running = true;
    app.job_modal_maximized = true;
    app.queue_finished.clear();
    let _ = req_tx.send(WorkRequest::Backup { pair_ids: ids });
}

fn test_notify_from_form(app: &mut App) {
    if let Err(e) = commit_edit(app) {
        app.flash(e);
        return;
    }
    if !app.cfg.notify.enabled() {
        app.flash("Set notify.topic first");
        begin_edit(app);
        return;
    }
    let (title, body) = crate::notify::test_message();
    match crate::notify::publish(&app.cfg.notify, &title, &body, "white_check_mark") {
        Ok(()) => app.flash("Test notification sent"),
        Err(e) => app.flash(format!("ntfy: {e}")),
    }
    begin_edit(app);
}

fn save_from_form(app: &mut App) {
    if let Err(e) = commit_edit(app) {
        app.flash(e);
        return;
    }
    save_config(app);
    if matches!(app.screen, Screen::Config | Screen::Global) {
        begin_edit(app);
    }
}

fn save_config(app: &mut App) {
    match app.cfg.save(&config_path()) {
        Ok(()) => {
            app.config_dirty_reload = app.daemon_alive;
            app.flash("Config saved");
            if app.cfg.pair.is_empty() {
                app.editing = false;
                app.screen = Screen::Home;
            }
            app.refresh_cheap();
        }
        Err(e) => app.flash(e.0),
    }
}

fn add_pair(app: &mut App) {
    let id = new_pair_id();
    app.cfg.pair.push(FolderPair {
        id: id.clone(),
        name: "New project".into(),
        source: String::new(),
        destination: String::new(),
        enabled: true,
        backup_schedule: String::new(),
        integrity_schedule: String::new(),
        excludes: Vec::new(),
        read_only: true,
        retention: RetentionPolicy::default(),
    });
    app.selected = app.cfg.pair.len().saturating_sub(1);
    app.screen = Screen::Config;
    app.edit_field = 0;
    begin_edit(app);
    app.flash("Type to edit. ↑↓ or Enter moves to the next field. Ctrl-S or F2 saves.");
}

fn remove_selected_pair(app: &mut App) {
    if let Some(id) = app.selected_pair().map(|p| p.id.clone()) {
        app.cfg.pair.retain(|p| p.id != id);
        app.selected = app.selected.saturating_sub(1);
        app.editing = false;
        app.flash("Project removed — Ctrl-S on the config screen saves. Snapshots stay on disk.");
        app.screen = Screen::Home;
    }
}

fn copy_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut child = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        child.wait().map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        for cmd in ["wl-copy", "xclip"] {
            let mut command = Command::new(cmd);
            if cmd == "xclip" {
                command.args(["-selection", "clipboard"]);
            }
            if let Ok(mut child) = command.stdin(Stdio::piped()).spawn() {
                if let Some(stdin) = child.stdin.as_mut() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return Ok(());
            }
        }
        Err("no clipboard helper found".into())
    }
}
