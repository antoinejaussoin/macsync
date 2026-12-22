use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{Config, FolderPair, KeepYearly};
use crate::fsinfo::free_bytes;
use crate::lock::{daemon_status, read_job, JobInfo};
use crate::notify::destination_ok;
use crate::paths::{config_path, log_file, state_path};
use crate::service::service_info;
use crate::retention::{
    latest_snapshot_name, list_snapshots, replacement_latest, retention_plan,
};
use crate::rsync::{format_bytes, resolve_rsync_path, TransferProgress};
use crate::schedule::{next_after, now_local, CronExpr};
use crate::state::{AppState, PairStats};
use crate::stats::{reconcile_cache, MeasureProgress};
use ratatui::widgets::TableState;

use super::browse::{BrowseEntry, BrowseFilter};

use super::worker::QueueItem;
use super::WorkEvent;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Home,
    Project,
    Config,
    Global,
    Daemon,
    Help,
    Browse,
}

pub struct BrowseState {
    pub snapshot: String,
    pub previous: Option<String>,
    pub dest: PathBuf,
    pub rel: PathBuf,
    pub entries: Vec<BrowseEntry>,
    pub selected: usize,
    pub filter: BrowseFilter,
    pub loading: bool,
    pub sizing: bool,
    pub files_seen: u64,
    pub generation: u64,
    pub table: TableState,
    pub click_row: u16,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct PairRow {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub dest_ok: bool,
    pub dest_error: String,
    pub snap_count: usize,
    pub latest: Option<String>,
    pub last_backup: Option<String>,
    pub last_backup_ok: Option<bool>,
    pub last_integrity: Option<String>,
    pub last_integrity_ok: Option<bool>,
    pub next_backup: Option<String>,
    pub inprogress: bool,
    pub free_bytes: Option<u64>,
    pub cached_total: Option<u64>,
    pub cached_partial: bool,
    pub source_bytes: Option<u64>,
    pub source: String,
    pub destination: String,
}

#[derive(Clone)]
pub struct SnapRow {
    pub name: String,
    pub keep: bool,
    pub unique_bytes: Option<u64>,
    pub files: Option<u64>,
    pub is_latest: bool,
}

#[derive(Clone)]
pub struct ConfirmDelete {
    pub pair_id: String,
    pub snapshot: String,
    pub is_latest: bool,
    pub previous: Option<String>,
}

pub struct App {
    pub screen: Screen,
    pub prev_screen: Screen,
    pub cfg: Config,
    pub state: AppState,
    pub rows: Vec<PairRow>,
    pub selected: usize,
    pub snap_selected: usize,
    pub snaps: Vec<SnapRow>,
    pub snap_table: TableState,
    /// Terminal row of the first visible snapshot entry, for mouse clicks.
    pub snap_click_row: u16,
    /// Terminal row of the first visible home-table entry, for mouse clicks.
    pub home_click_row: u16,
    pub browse: Option<BrowseState>,
    pub log_tail: String,
    pub job_log: String,
    pub flash: String,
    pub flash_until: Option<Instant>,
    pub help: bool,
    pub job_running: bool,
    pub job_kind: String,
    pub job_pair: String,
    /// Full-screen job overlay. When false, the project screen shows the job in the bottom panel.
    pub job_modal_maximized: bool,
    pub backup_progress: Option<TransferProgress>,
    pub measure_progress: Option<MeasureProgress>,
    pub queue_running: Option<QueueItem>,
    pub queue_waiting: Vec<QueueItem>,
    pub queue_finished: Vec<QueueItem>,
    pub daemon_job: Option<JobInfo>,
    pub daemon_pid: Option<u32>,
    pub daemon_alive: bool,
    pub service_installed: bool,
    pub service_backend: String,
    pub service_path: String,
    pub config_dirty_reload: bool,
    pub edit_field: usize,
    pub edit_buffer: String,
    pub editing: bool,
    pub restore_cmd: Option<String>,
    pub confirm_delete: Option<ConfirmDelete>,
    pub confirm_uninstall: bool,
    pub last_refresh: Instant,
    pub status_line: String,
}

impl App {
    pub fn load() -> Result<Self, String> {
        let (mut cfg, created) = Config::load_or_create(&config_path()).map_err(|e| e.0)?;
        cfg.rsync_path = resolve_rsync_path(&cfg.rsync_path);
        let mut app = Self {
            screen: Screen::Home,
            prev_screen: Screen::Home,
            cfg,
            state: AppState::load(&state_path()),
            rows: Vec::new(),
            selected: 0,
            snap_selected: 0,
            snaps: Vec::new(),
            snap_table: TableState::default(),
            snap_click_row: 0,
            home_click_row: 3,
            browse: None,
            log_tail: String::new(),
            job_log: String::new(),
            flash: String::new(),
            flash_until: None,
            help: false,
            job_running: false,
            job_kind: String::new(),
            job_pair: String::new(),
            job_modal_maximized: true,
            backup_progress: None,
            measure_progress: None,
            queue_running: None,
            queue_waiting: Vec::new(),
            queue_finished: Vec::new(),
            daemon_job: None,
            daemon_pid: None,
            daemon_alive: false,
            service_installed: false,
            service_backend: String::new(),
            service_path: String::new(),
            config_dirty_reload: false,
            edit_field: 0,
            edit_buffer: String::new(),
            editing: false,
            restore_cmd: None,
            confirm_delete: None,
            confirm_uninstall: false,
            last_refresh: Instant::now() - Duration::from_secs(10),
            status_line: String::new(),
        };
        app.refresh_cheap();
        if created {
            app.flash(format!(
                "Created empty {} — press a to add the first project",
                config_path().display()
            ));
        } else if app.rows.is_empty() {
            app.flash("No projects yet. Press a to add the first one.");
        }
        Ok(app)
    }

    pub fn flash(&mut self, msg: impl Into<String>) {
        self.flash = msg.into();
        self.flash_until = Some(Instant::now() + Duration::from_secs(4));
    }

    pub fn selected_pair(&self) -> Option<&FolderPair> {
        self.cfg.pair.get(self.selected)
    }

    pub fn refresh_cheap(&mut self) {
        if !matches!(self.screen, Screen::Config | Screen::Global) && !self.editing {
            if let Ok(mut cfg) = Config::load(&config_path()) {
                cfg.rsync_path = resolve_rsync_path(&cfg.rsync_path);
                self.cfg = cfg;
            }
        }
        self.state = AppState::load(&state_path());
        let (pid, alive) = daemon_status();
        self.daemon_pid = pid;
        self.daemon_alive = alive;
        self.daemon_job = read_job();
        let service = service_info();
        self.service_installed = service.installed;
        self.service_backend = service.backend.to_string();
        self.service_path = service.unit_path.display().to_string();

        let mut rows = Vec::new();
        let mut cache_changed = false;
        for pair in &self.cfg.pair {
            let dest = Path::new(&pair.destination);
            let dest_check = destination_ok(dest);
            let dest_ok = dest_check.is_ok();
            let dest_error = dest_check.err().unwrap_or_default();
            let snaps = list_snapshots(dest).unwrap_or_default();
            let mut oldest_first: Vec<String> = snaps.iter().map(|(n, _)| n.clone()).collect();
            oldest_first.reverse();
            if dest_ok {
                if let Some(stats) = self.state.pair_mut(&pair.id).stats.as_mut() {
                    let before = stats.snapshots.len();
                    reconcile_cache(stats, &oldest_first);
                    if stats.snapshots.len() != before {
                        cache_changed = true;
                    }
                }
            }
            let pst = self.state.pairs.get(&pair.id);
            let stats = pst.and_then(|p| p.stats.as_ref());
            let (cached_total, cached_partial) = stats
                .map(|s| cached_total(s, &oldest_first))
                .unwrap_or((None, false));
            let next_backup = CronExpr::parse(&pair.backup_schedule)
                .ok()
                .flatten()
                .and_then(|c| next_after(&c, now_local()))
                .map(|t| t.format("%Y-%m-%d %H:%M").to_string());
            rows.push(PairRow {
                id: pair.id.clone(),
                name: pair.name.clone(),
                enabled: pair.enabled,
                dest_ok,
                dest_error,
                snap_count: snaps.len(),
                latest: latest_snapshot_name(dest).or_else(|| snaps.first().map(|(n, _)| n.clone())),
                last_backup: pst.and_then(|p| p.last_backup.clone()),
                last_backup_ok: pst.and_then(|p| p.last_backup_ok),
                last_integrity: pst.and_then(|p| p.last_integrity.clone()),
                last_integrity_ok: pst.and_then(|p| p.last_integrity_ok),
                next_backup,
                inprogress: has_inprogress(dest),
                free_bytes: if dest_ok { free_bytes(dest) } else { None },
                cached_total,
                cached_partial,
                source_bytes: stats.and_then(|s| s.source_bytes),
                source: pair.source.clone(),
                destination: pair.destination.clone(),
            });
        }
        if cache_changed {
            let _ = self.state.save(&state_path());
        }
        self.rows = rows;
        if self.selected >= self.cfg.pair.len() {
            self.selected = self.cfg.pair.len().saturating_sub(1);
        }
        self.refresh_project_detail();
        self.last_refresh = Instant::now();
        if let Some(until) = self.flash_until {
            if Instant::now() > until {
                self.flash.clear();
                self.flash_until = None;
            }
        }
    }

    pub fn refresh_project_detail(&mut self) {
        let Some(pair) = self.selected_pair().cloned() else {
            self.snaps.clear();
            self.log_tail.clear();
            return;
        };
        let dest = Path::new(&pair.destination);
        let snaps = list_snapshots(dest).unwrap_or_default();
        let latest = latest_snapshot_name(dest);
        let plan = retention_plan(&snaps, &pair.retention, latest.as_deref());
        let stats = self.state.pairs.get(&pair.id).and_then(|p| p.stats.as_ref());
        self.snaps = snaps
            .iter()
            .map(|(name, _)| {
                let keep = plan
                    .iter()
                    .find(|d| d.name == *name)
                    .map(|d| d.keep)
                    .unwrap_or(true);
                let st = stats.and_then(|s| s.snapshots.get(name));
                SnapRow {
                    name: name.clone(),
                    keep,
                    unique_bytes: st.map(|s| s.unique_bytes),
                    files: st.map(|s| s.files),
                    is_latest: latest.as_deref() == Some(name.as_str()),
                }
            })
            .collect();
        if self.snap_selected >= self.snaps.len() {
            self.snap_selected = self.snaps.len().saturating_sub(1);
        }
        self.log_tail = tail_file(&log_file(&pair.id), 48 * 1024);
    }

    pub fn refresh_job_log(&mut self) {
        if self.job_pair.is_empty() {
            return;
        }
        self.job_log = tail_file(&log_file(&self.job_pair), 96 * 1024);
    }

    pub fn apply_event(&mut self, ev: WorkEvent) {
        match ev {
            WorkEvent::BackupProgress(p) => self.backup_progress = Some(p),
            WorkEvent::MeasureProgress(p) => {
                self.backup_progress = None;
                self.measure_progress = Some(p);
            }
            WorkEvent::Status(s) => {
                self.status_line = s.clone();
                self.flash(s);
            }
            WorkEvent::JobStarted { pair_id, kind } => {
                self.job_running = true;
                self.job_pair = pair_id;
                self.job_kind = kind;
                self.job_modal_maximized = true;
                self.backup_progress = None;
                self.measure_progress = None;
                self.refresh_job_log();
            }
            WorkEvent::JobFinished {
                pair_id,
                ok,
                message,
            } => {
                self.status_line = format!("{pair_id}: {message}");
                self.flash(if ok {
                    message
                } else {
                    format!("Failed: {message}")
                });
                self.refresh_cheap();
            }
            WorkEvent::QueueUpdated {
                running,
                waiting,
                finished,
            } => {
                self.queue_running = running;
                self.queue_waiting = waiting;
                self.queue_finished = finished;
            }
            WorkEvent::QueueDone { message } => {
                self.job_running = false;
                self.job_kind.clear();
                self.job_pair.clear();
                self.job_modal_maximized = true;
                self.backup_progress = None;
                self.measure_progress = None;
                self.queue_running = None;
                self.flash(message);
                self.refresh_cheap();
            }
        }
    }

    pub fn measuring_pair(&self, pair_id: &str) -> bool {
        self.job_running && self.job_kind == "measure" && self.job_pair == pair_id
    }

    /// TUI job that uses the job overlay (backup, integrity, delete). Measure stays inline.
    pub fn tui_job_view(&self) -> bool {
        self.queue_running.is_some() || (self.job_running && self.job_kind != "measure")
    }

    pub fn job_modal_open(&self) -> bool {
        self.tui_job_view() && self.job_modal_maximized
    }

    /// Manual TUI job or a daemon/remote job currently holding the lock.
    pub fn any_job_running(&self) -> bool {
        self.job_running || self.daemon_job.is_some()
    }

    pub fn toggle_job_modal(&mut self) {
        if self.tui_job_view() {
            self.job_modal_maximized = !self.job_modal_maximized;
        }
    }

    pub fn minimize_job_modal(&mut self) {
        if self.tui_job_view() {
            self.job_modal_maximized = false;
        }
    }

    pub fn job_pair_name(&self) -> String {
        if self.job_pair.is_empty() {
            return String::new();
        }
        self.cfg
            .pair
            .iter()
            .find(|p| p.id == self.job_pair)
            .map(|p| p.name.clone())
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|r| r.id == self.job_pair)
                    .map(|r| r.name.clone())
            })
            .unwrap_or_else(|| self.job_pair.clone())
    }

    pub fn restore_command(&self) -> Option<String> {
        let pair = self.selected_pair()?;
        let snap = self.snaps.get(self.snap_selected)?;
        let src = format!("{}/{}/", pair.destination.trim_end_matches('/'), snap.name);
        let dest = if pair.source.ends_with('/') {
            pair.source.clone()
        } else {
            format!("{}/", pair.source)
        };
        Some(format!("rsync -aHAX \"{src}\" \"{dest}\""))
    }

    pub fn begin_delete_confirm(&mut self) -> Result<(), String> {
        if self.job_running {
            return Err("A job is already running".into());
        }
        if self.daemon_job.is_some() {
            return Err("Cannot delete a snapshot while another job is running".into());
        }
        let pair = self
            .selected_pair()
            .ok_or_else(|| "No project selected".to_string())?;
        let row = self
            .rows
            .get(self.selected)
            .ok_or_else(|| "No project selected".to_string())?;
        if !row.dest_ok {
            return Err(format!("Destination is not available: {}", row.dest_error));
        }
        if row.inprogress {
            return Err("Cannot delete a snapshot while an incomplete snapshot is present".into());
        }
        let snap = self
            .snaps
            .get(self.snap_selected)
            .ok_or_else(|| "Select a snapshot first".to_string())?;
        let dest = Path::new(&pair.destination);
        let listed = list_snapshots(dest).unwrap_or_default();
        let previous = if snap.is_latest {
            replacement_latest(&listed, &snap.name)
        } else {
            None
        };
        self.confirm_delete = Some(ConfirmDelete {
            pair_id: pair.id.clone(),
            snapshot: snap.name.clone(),
            is_latest: snap.is_latest,
            previous,
        });
        Ok(())
    }
}

fn cached_total(stats: &PairStats, oldest_first: &[String]) -> (Option<u64>, bool) {
    crate::stats::cached_pair_total(stats, oldest_first)
}

fn has_inprogress(dest: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dest) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with(".inprogress-")
    })
}

fn tail_file(path: &Path, max_bytes: usize) -> String {
    let Ok(data) = fs::read(path) else {
        return String::new();
    };
    let slice = if data.len() > max_bytes {
        let start = data.len() - max_bytes;
        let start = data[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| start + i + 1)
            .unwrap_or(start);
        &data[start..]
    } else {
        &data
    };
    String::from_utf8_lossy(slice).into_owned()
}

pub fn format_opt_bytes(v: Option<u64>) -> String {
    v.map(format_bytes).unwrap_or_else(|| "—".into())
}

pub fn keep_yearly_label(v: &KeepYearly) -> String {
    match v {
        KeepYearly::Forever => "forever".into(),
        KeepYearly::Years(n) => n.to_string(),
    }
}

pub const PAIR_FIELDS: &[&str] = &[
    "name",
    "source",
    "destination",
    "enabled",
    "backup_schedule",
    "integrity_schedule",
    "excludes",
    "read_only",
    "keep_last",
    "keep_daily",
    "keep_weekly",
    "keep_monthly",
    "keep_yearly",
];

pub const GLOBAL_FIELDS: &[&str] = &[
    "rsync_path",
    "remote_rsync_path",
    "ssh.port",
    "ssh.identity_file",
    "notify.topic",
    "notify.token",
    "notify.mount_remind_hours",
];

pub fn pair_field_value(pair: &FolderPair, field: &str) -> String {
    match field {
        "name" => pair.name.clone(),
        "source" => pair.source.clone(),
        "destination" => pair.destination.clone(),
        "enabled" => pair.enabled.to_string(),
        "backup_schedule" => pair.backup_schedule.clone(),
        "integrity_schedule" => pair.integrity_schedule.clone(),
        "excludes" => pair.excludes.join(", "),
        "read_only" => pair.read_only.to_string(),
        "keep_last" => pair.retention.keep_last.to_string(),
        "keep_daily" => pair.retention.keep_daily.to_string(),
        "keep_weekly" => pair.retention.keep_weekly.to_string(),
        "keep_monthly" => pair.retention.keep_monthly.to_string(),
        "keep_yearly" => keep_yearly_label(&pair.retention.keep_yearly),
        _ => String::new(),
    }
}

pub fn apply_pair_field(pair: &mut FolderPair, field: &str, value: &str) -> Result<(), String> {
    match field {
        "name" => pair.name = value.trim().to_string(),
        "source" => pair.source = value.trim().to_string(),
        "destination" => pair.destination = value.trim().to_string(),
        "enabled" => pair.enabled = parse_bool(value)?,
        "backup_schedule" => {
            CronExpr::parse(value).map_err(|e| e)?;
            pair.backup_schedule = value.trim().to_string();
        }
        "integrity_schedule" => {
            CronExpr::parse(value).map_err(|e| e)?;
            pair.integrity_schedule = value.trim().to_string();
        }
        "excludes" => {
            pair.excludes = value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        "read_only" => pair.read_only = parse_bool(value)?,
        "keep_last" => pair.retention.keep_last = parse_u32(value)?,
        "keep_daily" => pair.retention.keep_daily = parse_u32(value)?,
        "keep_weekly" => pair.retention.keep_weekly = parse_u32(value)?,
        "keep_monthly" => pair.retention.keep_monthly = parse_u32(value)?,
        "keep_yearly" => {
            let v = value.trim();
            pair.retention.keep_yearly = if v.eq_ignore_ascii_case("forever") {
                KeepYearly::Forever
            } else {
                KeepYearly::Years(parse_u32(v)?)
            };
        }
        _ => {}
    }
    Ok(())
}

pub fn global_field_value(cfg: &Config, field: &str) -> String {
    match field {
        "rsync_path" => cfg.rsync_path.clone(),
        "remote_rsync_path" => cfg.remote_rsync_path.clone(),
        "ssh.port" => cfg.ssh.port.to_string(),
        "ssh.identity_file" => cfg.ssh.identity_file.clone(),
        "notify.topic" => cfg.notify.topic.clone(),
        "notify.token" => cfg.notify.token.clone(),
        "notify.mount_remind_hours" => cfg.notify.mount_remind_hours.to_string(),
        _ => String::new(),
    }
}

pub fn apply_global_field(cfg: &mut Config, field: &str, value: &str) -> Result<(), String> {
    match field {
        "rsync_path" => cfg.rsync_path = value.trim().to_string(),
        "remote_rsync_path" => cfg.remote_rsync_path = value.trim().to_string(),
        "ssh.port" => {
            cfg.ssh.port = value
                .trim()
                .parse()
                .map_err(|_| "port must be a number".to_string())?
        }
        "ssh.identity_file" => cfg.ssh.identity_file = value.trim().to_string(),
        "notify.topic" => cfg.notify.topic = value.trim().to_string(),
        "notify.token" => cfg.notify.token = value.trim().to_string(),
        "notify.mount_remind_hours" => cfg.notify.mount_remind_hours = parse_u32(value)?,
        _ => {}
    }
    Ok(())
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => Ok(true),
        "false" | "no" | "0" | "off" => Ok(false),
        _ => Err("expected true/false".into()),
    }
}

fn parse_u32(value: &str) -> Result<u32, String> {
    value
        .trim()
        .parse()
        .map_err(|_| "expected a non-negative integer".into())
}

pub fn new_pair_id() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}
