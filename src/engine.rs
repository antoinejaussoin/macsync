use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use std::path::Path;

use crate::backup::run_backup;
use crate::config::Config;
use crate::integrity::{run_integrity, IntegrityOutcome};
use crate::lock::{
    acquire_wait, clear_daemon_pid, job_started_now, write_daemon_pid, write_job, JobInfo,
};
use crate::logutil::{ensure_data_dirs, set_echo_stdio, PairLogger};
use crate::notify::{
    backup_failed, clear_mount_alert, destination_ok, destination_unavailable, integrity_failed,
    mark_mount_alert, publish, should_mount_alert,
};
use crate::paths::{config_path, log_file, state_path};
use crate::progress::{ProgressSink, StdioSink};
use crate::retention::list_snapshots;
use crate::rsync::{check_rsync, resolve_rsync_path};
use crate::schedule::{now_local, truncate_minute, CronExpr, ScheduleTracker};
use crate::state::AppState;
use crate::stats::{measure_new_snapshot, reconcile_cache};

static RELOAD: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

pub fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGHUP, handle_sighup as *const () as usize);
        libc::signal(libc::SIGTERM, handle_sigterm as *const () as usize);
        libc::signal(libc::SIGINT, handle_sigterm as *const () as usize);
    }
}

extern "C" fn handle_sighup(_: libc::c_int) {
    RELOAD.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigterm(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

struct PairSched {
    id: String,
    backup: Option<CronExpr>,
    integrity: Option<CronExpr>,
}

fn build_schedules(cfg: &Config) -> Result<Vec<PairSched>, String> {
    let mut out = Vec::new();
    for pair in &cfg.pair {
        if !pair.enabled {
            continue;
        }
        let backup = CronExpr::parse(&pair.backup_schedule)
            .map_err(|e| format!("pair '{}': backup_schedule: {e}", pair.id))?;
        let integrity = CronExpr::parse(&pair.integrity_schedule)
            .map_err(|e| format!("pair '{}': integrity_schedule: {e}", pair.id))?;
        out.push(PairSched {
            id: pair.id.clone(),
            backup,
            integrity,
        });
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum JobKind {
    Backup,
    Integrity,
}

fn jobs_due(schedules: &[PairSched], tracker: &mut ScheduleTracker, now: chrono::NaiveDateTime) -> Vec<(String, JobKind)> {
    let start = truncate_minute(tracker.last_tick);
    let end = truncate_minute(now);
    tracker.last_tick = now;

    let mut due = Vec::new();
    if end <= start {
        return due;
    }

    let mut backup_fired = HashSet::new();
    let mut integrity_fired = HashSet::new();
    let mut t = start + chrono::Duration::minutes(1);
    while t <= end {
        for sched in schedules {
            if let Some(ref cron) = sched.backup {
                if cron.matches(t) && backup_fired.insert(sched.id.clone()) {
                    due.push((sched.id.clone(), JobKind::Backup));
                }
            }
            if let Some(ref cron) = sched.integrity {
                if cron.matches(t) && integrity_fired.insert(sched.id.clone()) {
                    due.push((sched.id.clone(), JobKind::Integrity));
                }
            }
        }
        t += chrono::Duration::minutes(1);
    }
    due
}

fn run_job(
    cfg: &Config,
    pair_id: &str,
    kind: JobKind,
    state: &Mutex<AppState>,
    state_file: &std::path::Path,
    cancel: &Arc<AtomicBool>,
) {
    let Some(pair) = cfg.pair_by_id(pair_id).cloned() else {
        return;
    };
    let log = match PairLogger::open(&log_file(pair_id)) {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("cannot open log for {pair_id}: {e}");
            eprintln!("macsync: {msg}");
            match kind {
                JobKind::Backup => report_notify(backup_failed(&cfg.notify, &pair.name, &msg)),
                JobKind::Integrity => {
                    report_notify(integrity_failed(&cfg.notify, &pair.name, &msg))
                }
            }
            return;
        }
    };

    match kind {
        JobKind::Backup => {
            if let Err(msg) = destination_ok(Path::new(&pair.destination)) {
                log.error(&msg);
                maybe_notify_mount(cfg, state, state_file, &pair.id, &pair.name, &msg);
                let mut st = state.lock().unwrap();
                st.merge_from_disk(state_file);
                st.mark_backup(pair_id, false);
                let _ = st.save(state_file);
                return;
            }
            let sink: Arc<dyn ProgressSink> = Arc::new(StdioSink);
            match run_backup(cfg, &pair, &log, cancel, sink) {
                Ok(done) => {
                    let mut st = state.lock().unwrap();
                    st.merge_from_disk(state_file);
                    clear_mount_alert(&mut st, pair_id);
                    st.mark_backup(pair_id, true);
                    st.record_backup_run(
                        pair_id,
                        &done.stamp,
                        &done.summary,
                        done.elapsed.as_secs(),
                    );
                    reconcile_pair_cache(&mut st, pair_id, Path::new(&pair.destination));
                    let previous = st.pairs.get(pair_id).and_then(|p| p.stats.clone());
                    let _ = st.save(state_file);
                    drop(st);
                    log.info(&format!("Measuring unique size of snapshot {}", done.stamp));
                    match measure_new_snapshot(
                        Path::new(&pair.destination),
                        &done.stamp,
                        previous.as_ref(),
                        cancel,
                        |_| {},
                        |stats| {
                            let mut st = state.lock().unwrap();
                            st.merge_from_disk(state_file);
                            st.pair_mut(pair_id).stats = Some(stats.clone());
                            let _ = st.save(state_file);
                        },
                    ) {
                        Ok(result) => {
                            let mut st = state.lock().unwrap();
                            st.merge_from_disk(state_file);
                            st.pair_mut(pair_id).stats = Some(result.stats.clone());
                            let _ = st.save(state_file);
                            if let Some(stat) = result.stats.snapshots.get(&done.stamp) {
                                log.info(&format!(
                                    "Snapshot {} unique size {} ({} entries)",
                                    done.stamp, stat.unique_bytes, stat.files
                                ));
                            }
                        }
                        Err(e) => {
                            log.warn(&format!(
                                "Could not measure snapshot {}: {e}",
                                done.stamp
                            ));
                        }
                    }
                }
                Err(e) => {
                    log.error(&e.0);
                    let mut st = state.lock().unwrap();
                    st.merge_from_disk(state_file);
                    st.mark_backup(pair_id, false);
                    let _ = st.save(state_file);
                    drop(st);
                    if !cancel.load(Ordering::SeqCst) {
                        report_notify(backup_failed(&cfg.notify, &pair.name, &e.0));
                    }
                }
            }
        }
        JobKind::Integrity => {
            if let Err(msg) = destination_ok(Path::new(&pair.destination)) {
                log.error(&msg);
                maybe_notify_mount(cfg, state, state_file, &pair.id, &pair.name, &msg);
                let mut st = state.lock().unwrap();
                st.merge_from_disk(state_file);
                st.mark_integrity(pair_id, false);
                st.record_integrity_message(pair_id, &msg);
                let _ = st.save(state_file);
                return;
            }
            match run_integrity(cfg, &pair, &log, cancel) {
                Ok(r) => {
                    let ok = r.outcome != IntegrityOutcome::Failed;
                    let mut st = state.lock().unwrap();
                    st.merge_from_disk(state_file);
                    st.mark_integrity(pair_id, ok);
                    st.record_integrity_message(pair_id, &r.message);
                    let _ = st.save(state_file);
                    drop(st);
                    if r.outcome == IntegrityOutcome::Failed {
                        report_notify(integrity_failed(&cfg.notify, &pair.name, &r.message));
                    }
                }
                Err(e) => {
                    log.error(&e.0);
                    let mut st = state.lock().unwrap();
                    st.merge_from_disk(state_file);
                    st.mark_integrity(pair_id, false);
                    st.record_integrity_message(pair_id, &e.0);
                    let _ = st.save(state_file);
                    drop(st);
                    if !cancel.load(Ordering::SeqCst) {
                        report_notify(integrity_failed(&cfg.notify, &pair.name, &e.0));
                    }
                }
            }
        }
    }
}

fn reconcile_pair_cache(state: &mut AppState, pair_id: &str, dest: &Path) {
    let Ok(snaps) = list_snapshots(dest) else {
        return;
    };
    let mut oldest_first: Vec<String> = snaps.into_iter().map(|(n, _)| n).collect();
    oldest_first.reverse();
    if let Some(stats) = state.pair_mut(pair_id).stats.as_mut() {
        reconcile_cache(stats, &oldest_first);
    }
}

fn report_notify(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("macsync: notify failed: {e}");
    }
}

fn maybe_notify_mount(
    cfg: &Config,
    state: &Mutex<AppState>,
    state_file: &Path,
    pair_id: &str,
    pair_name: &str,
    message: &str,
) {
    if !cfg.notify.enabled() {
        return;
    }
    let mut st = state.lock().unwrap();
    let pair_state = st.pairs.get(pair_id).cloned().unwrap_or_default();
    if !should_mount_alert(&pair_state, cfg.notify.mount_remind_hours) {
        return;
    }
    match destination_unavailable(&cfg.notify, pair_name, message) {
        Ok(()) => {
            st.merge_from_disk(state_file);
            mark_mount_alert(&mut st, pair_id);
            let _ = st.save(state_file);
        }
        Err(e) => eprintln!("macsync: notify failed: {e}"),
    }
}

fn check_destinations(cfg: &Config, state: &Mutex<AppState>, state_file: &Path) {
    if !cfg.notify.enabled() {
        return;
    }
    for pair in &cfg.pair {
        if !pair.enabled {
            continue;
        }
        match destination_ok(Path::new(&pair.destination)) {
            Ok(()) => {
                let mut st = state.lock().unwrap();
                st.merge_from_disk(state_file);
                if st.pairs.get(&pair.id).and_then(|p| p.last_mount_alert.as_ref()).is_some() {
                    clear_mount_alert(&mut st, &pair.id);
                    let _ = st.save(state_file);
                }
            }
            Err(msg) => {
                maybe_notify_mount(cfg, state, state_file, &pair.id, &pair.name, &msg);
            }
        }
    }
}

pub fn run_daemon() -> Result<(), String> {
    ensure_data_dirs().map_err(|e| e.to_string())?;
    set_echo_stdio(true);
    install_signal_handlers();
    write_daemon_pid().map_err(|e| e.to_string())?;

    let cfg_path = config_path();
    let mut cfg = Config::load_or_create(&cfg_path).map_err(|e| e.0)?.0;
    cfg.require_pairs().map_err(|e| e.0)?;
    cfg.rsync_path = resolve_rsync_path(&cfg.rsync_path);
    let rsync = check_rsync(&cfg.rsync_path).map_err(|e| e.0)?;
    eprintln!(
        "macsync: rsync {} at {}, config {}",
        rsync.version,
        rsync.path,
        cfg_path.display()
    );

    let state_file = state_path();
    let state = Arc::new(Mutex::new(AppState::load(&state_file)));
    let cfg_lock = Arc::new(RwLock::new(cfg));

    let tick_start = {
        let st = state.lock().unwrap();
        st.scheduler_tick().unwrap_or_else(now_local)
    };
    let mut tracker = ScheduleTracker::new(tick_start);
    let mut schedules = build_schedules(&cfg_lock.read().unwrap())?;
    let cancel = Arc::new(AtomicBool::new(false));

    eprintln!(
        "macsync: running ({} enabled pair(s)); SIGHUP reloads config",
        schedules.len()
    );

    while !STOP.load(Ordering::SeqCst) {
        if RELOAD.swap(false, Ordering::SeqCst) {
            match Config::load(&cfg_path) {
                Ok(mut new_cfg) => {
                    new_cfg.rsync_path = resolve_rsync_path(&new_cfg.rsync_path);
                    if let Err(e) = check_rsync(&new_cfg.rsync_path) {
                        eprintln!("macsync: reload ignored (rsync): {e}");
                    } else {
                        match build_schedules(&new_cfg) {
                            Ok(s) => {
                                schedules = s;
                                *cfg_lock.write().unwrap() = new_cfg;
                                eprintln!("macsync: config reloaded from {}", cfg_path.display());
                            }
                            Err(e) => eprintln!("macsync: reload ignored: {e}"),
                        }
                    }
                }
                Err(e) => eprintln!("macsync: reload ignored: {e}"),
            }
        }

        let now = now_local();
        let due = jobs_due(&schedules, &mut tracker, now);
        {
            let mut st = state.lock().unwrap();
            st.merge_from_disk(&state_file);
            st.set_scheduler_tick(now);
            let _ = st.save(&state_file);
        }

        {
            let cfg_snap = cfg_lock.read().unwrap().clone();
            check_destinations(&cfg_snap, &state, &state_file);
        }

        for (pair_id, kind) in due {
            if STOP.load(Ordering::SeqCst) {
                cancel.store(true, Ordering::SeqCst);
                break;
            }
            cancel.store(false, Ordering::SeqCst);

            let _job_lock = match acquire_wait(&cancel) {
                Ok(lock) => lock,
                Err(e) => {
                    eprintln!("macsync: {e}");
                    break;
                }
            };
            let pair_name = cfg_lock
                .read()
                .unwrap()
                .pair_by_id(&pair_id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| pair_id.clone());
            let _ = write_job(&JobInfo {
                pid: std::process::id(),
                pair_id: pair_id.clone(),
                pair_name,
                kind: match kind {
                    JobKind::Backup => "backup".into(),
                    JobKind::Integrity => "integrity".into(),
                },
                started: job_started_now(),
                queue: Vec::new(),
            });

            // Propagate STOP into cancel while the job runs.
            let cancel_job = cancel.clone();
            let stop_watch = Arc::new(AtomicBool::new(false));
            let stop_watch_flag = stop_watch.clone();
            let watcher = thread::spawn(move || {
                while !stop_watch_flag.load(Ordering::SeqCst) {
                    if STOP.load(Ordering::SeqCst) {
                        cancel_job.store(true, Ordering::SeqCst);
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            });

            let cfg_snap = cfg_lock.read().unwrap().clone();
            run_job(
                &cfg_snap,
                &pair_id,
                kind,
                &state,
                &state_file,
                &cancel,
            );

            stop_watch.store(true, Ordering::SeqCst);
            let _ = watcher.join();
        }

        for _ in 0..15 {
            if STOP.load(Ordering::SeqCst) || RELOAD.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    cancel.store(true, Ordering::SeqCst);
    clear_daemon_pid();
    eprintln!("macsync: shutting down");
    Ok(())
}

pub fn run_test_notify() -> Result<(), String> {
    let cfg = Config::load(&config_path()).map_err(|e| e.0)?;
    if !cfg.notify.enabled() {
        return Err("notify.topic is empty in config".into());
    }
    let (title, body) = crate::notify::test_message();
    publish(&cfg.notify, &title, &body, "white_check_mark")
        .map_err(|e| e)?;
    println!("Sent test notification to {}", cfg.notify.topic.trim());
    Ok(())
}
