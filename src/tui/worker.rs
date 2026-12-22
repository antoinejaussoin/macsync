use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::backup::run_backup;
use crate::config::Config;
use crate::integrity::{run_integrity, IntegrityOutcome};
use crate::lock::{acquire_wait, job_started_now, write_job, JobInfo};
use crate::logutil::PairLogger;
use crate::notify::{backup_failed, destination_ok, destination_unavailable, integrity_failed};
use crate::paths::{config_path, log_file, state_path};
use crate::progress::{ChannelSink, ProgressSink};
use crate::retention::{delete_snapshot, list_snapshots};
use crate::rsync::{resolve_rsync_path, TransferProgress};
use crate::state::AppState;
use crate::stats::{
    measure_new_snapshot, measure_pair, measure_source, reconcile_cache, MeasureProgress,
};

use super::WorkEvent;

#[derive(Debug, Clone)]
pub enum WorkRequest {
    Backup { pair_ids: Vec<String> },
    Integrity { pair_id: String },
    Measure { pair_id: String },
    MeasureSource { pair_id: String },
    DeleteSnapshot { pair_id: String, snapshot: String },
    Cancel,
}

#[derive(Debug, Clone)]
pub struct QueueItem {
    pub pair_id: String,
    pub pair_name: String,
    pub kind: String,
    pub status: String,
}

pub fn spawn_worker(
    req_rx: Receiver<WorkRequest>,
    evt_tx: Sender<WorkEvent>,
    cancel: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || worker_loop(req_rx, evt_tx, cancel))
}

fn worker_loop(req_rx: Receiver<WorkRequest>, evt_tx: Sender<WorkEvent>, cancel: Arc<AtomicBool>) {
    loop {
        let req = match req_rx.recv() {
            Ok(r) => r,
            Err(_) => break,
        };
        match req {
            WorkRequest::Cancel => {
                cancel.store(true, Ordering::SeqCst);
            }
            WorkRequest::Backup { pair_ids } => {
                cancel.store(false, Ordering::SeqCst);
                run_backup_queue(&pair_ids, &req_rx, &evt_tx, &cancel);
            }
            WorkRequest::Integrity { pair_id } => {
                cancel.store(false, Ordering::SeqCst);
                run_one_integrity(&pair_id, &evt_tx, &cancel);
            }
            WorkRequest::Measure { pair_id } => {
                cancel.store(false, Ordering::SeqCst);
                run_measure(&pair_id, &evt_tx, &cancel);
            }
            WorkRequest::MeasureSource { pair_id } => {
                cancel.store(false, Ordering::SeqCst);
                run_measure_source(&pair_id, &evt_tx, &cancel);
            }
            WorkRequest::DeleteSnapshot { pair_id, snapshot } => {
                cancel.store(false, Ordering::SeqCst);
                run_delete(&pair_id, &snapshot, &evt_tx, &cancel);
            }
        }
    }
}

fn drain_cancel(req_rx: &Receiver<WorkRequest>, cancel: &AtomicBool) -> bool {
    while let Ok(req) = req_rx.try_recv() {
        if matches!(req, WorkRequest::Cancel) {
            cancel.store(true, Ordering::SeqCst);
            return true;
        }
    }
    cancel.load(Ordering::SeqCst)
}

fn load_cfg() -> Result<Config, String> {
    let mut cfg = Config::load_or_create(&config_path()).map_err(|e| e.0)?.0;
    cfg.rsync_path = resolve_rsync_path(&cfg.rsync_path);
    Ok(cfg)
}

fn run_backup_queue(
    pair_ids: &[String],
    req_rx: &Receiver<WorkRequest>,
    evt_tx: &Sender<WorkEvent>,
    cancel: &Arc<AtomicBool>,
) {
    let mut pending: Vec<String> = pair_ids.to_vec();
    let mut results: Vec<QueueItem> = Vec::new();

    while let Some(pair_id) = pending.first().cloned() {
        if drain_cancel(req_rx, cancel) {
            let _ = evt_tx.send(WorkEvent::QueueDone {
                message: "Backup queue cancelled".into(),
            });
            return;
        }
        publish_queue(evt_tx, &pair_id, &pending, &results, "waiting");

        if crate::lock::lock_busy() {
            let _ = evt_tx.send(WorkEvent::Status(
                "Waiting for the job lock (daemon or another job is running)".into(),
            ));
        }

        let lock = match acquire_wait(cancel) {
            Ok(l) => l,
            Err(e) => {
                let _ = evt_tx.send(WorkEvent::QueueDone { message: e });
                return;
            }
        };

        let cfg = match load_cfg() {
            Ok(c) => c,
            Err(e) => {
                let _ = evt_tx.send(WorkEvent::QueueDone { message: e });
                return;
            }
        };
        let Some(pair) = cfg.pair_by_id(&pair_id).cloned() else {
            pending.remove(0);
            continue;
        };

        let _ = write_job(&JobInfo {
            pid: std::process::id(),
            pair_id: pair.id.clone(),
            pair_name: pair.name.clone(),
            kind: "backup".into(),
            started: job_started_now(),
            queue: pending.iter().skip(1).cloned().collect(),
        });
        publish_queue(evt_tx, &pair_id, &pending, &results, "running");
        let _ = evt_tx.send(WorkEvent::JobStarted {
            pair_id: pair.id.clone(),
            kind: "backup".into(),
        });

        let log = match PairLogger::open(&log_file(&pair.id)) {
            Ok(l) => l,
            Err(e) => {
                let message = format!("cannot open log: {e}");
                report_notify(evt_tx, backup_failed(&cfg.notify, &pair.name, &message));
                results.push(QueueItem {
                    pair_id: pair.id.clone(),
                    pair_name: pair.name.clone(),
                    kind: "backup".into(),
                    status: format!("failed: {e}"),
                });
                pending.remove(0);
                drop(lock);
                continue;
            }
        };
        let sink: Arc<dyn ProgressSink> = Arc::new(ChannelSink::new(evt_tx.clone()));
        let outcome = run_backup(&cfg, &pair, &log, cancel, sink);
        let mut st = AppState::load(&state_path());
        match outcome {
            Ok(done) => {
                st.mark_backup(&pair.id, true);
                st.record_backup_run(&pair.id, &done.stamp, &done.summary, done.elapsed.as_secs());
                reconcile_pair(&mut st, &pair.id, &pair.destination);
                let _ = st.save(&state_path());
                measure_after_backup(&pair, &done.stamp, evt_tx, cancel, &log);
                results.push(QueueItem {
                    pair_id: pair.id.clone(),
                    pair_name: pair.name.clone(),
                    kind: "backup".into(),
                    status: format!("ok {}", done.stamp),
                });
                let _ = evt_tx.send(WorkEvent::JobFinished {
                    pair_id: pair.id.clone(),
                    ok: true,
                    message: format!("Backup finished: {}", done.stamp),
                });
            }
            Err(e) => {
                st.mark_backup(&pair.id, false);
                let _ = st.save(&state_path());
                results.push(QueueItem {
                    pair_id: pair.id.clone(),
                    pair_name: pair.name.clone(),
                    kind: "backup".into(),
                    status: format!("failed: {}", e.0),
                });
                let cancelled = cancel.load(Ordering::SeqCst);
                if !cancelled {
                    report_notify(evt_tx, backup_failed(&cfg.notify, &pair.name, &e.0));
                }
                let _ = evt_tx.send(WorkEvent::JobFinished {
                    pair_id: pair.id.clone(),
                    ok: false,
                    message: e.0,
                });
                if cancelled {
                    pending.clear();
                    drop(lock);
                    let _ = evt_tx.send(WorkEvent::QueueDone {
                        message: "Backup cancelled".into(),
                    });
                    return;
                }
            }
        }
        pending.remove(0);
        drop(lock);
    }

    let _ = evt_tx.send(WorkEvent::QueueUpdated {
        running: None,
        waiting: Vec::new(),
        finished: results,
    });
    let _ = evt_tx.send(WorkEvent::QueueDone {
        message: "Backup queue finished".into(),
    });
}

fn queue_pair_name(names: &HashMap<String, String>, pair_id: &str) -> String {
    names
        .get(pair_id)
        .filter(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| pair_id.to_string())
}

fn publish_queue(
    evt_tx: &Sender<WorkEvent>,
    current: &str,
    pending: &[String],
    finished: &[QueueItem],
    status: &str,
) {
    let names = load_cfg()
        .ok()
        .map(|cfg| {
            cfg.pair
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let waiting = pending
        .iter()
        .skip(1)
        .map(|id| QueueItem {
            pair_id: id.clone(),
            pair_name: queue_pair_name(&names, id),
            kind: "backup".into(),
            status: "queued".into(),
        })
        .collect();
    let running = Some(QueueItem {
        pair_id: current.to_string(),
        pair_name: queue_pair_name(&names, current),
        kind: "backup".into(),
        status: status.to_string(),
    });
    let _ = evt_tx.send(WorkEvent::QueueUpdated {
        running,
        waiting,
        finished: finished.to_vec(),
    });
}

fn report_notify(evt_tx: &Sender<WorkEvent>, result: Result<(), String>) {
    if let Err(e) = result {
        let _ = evt_tx.send(WorkEvent::Status(format!("ntfy failed: {e}")));
    }
}

fn fail_job(evt_tx: &Sender<WorkEvent>, pair_id: &str, message: String) {
    let _ = evt_tx.send(WorkEvent::JobFinished {
        pair_id: pair_id.to_string(),
        ok: false,
        message: message.clone(),
    });
    let _ = evt_tx.send(WorkEvent::QueueDone { message });
}

fn run_one_integrity(pair_id: &str, evt_tx: &Sender<WorkEvent>, cancel: &Arc<AtomicBool>) {
    let _ = evt_tx.send(WorkEvent::Status("Waiting for job lock…".into()));
    let lock = match acquire_wait(cancel) {
        Ok(l) => l,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let cfg = match load_cfg() {
        Ok(c) => c,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let Some(pair) = cfg.pair_by_id(pair_id).cloned() else {
        fail_job(evt_tx, pair_id, "pair not found".into());
        return;
    };
    let _ = write_job(&JobInfo {
        pid: std::process::id(),
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        kind: "integrity".into(),
        started: job_started_now(),
        queue: Vec::new(),
    });
    let _ = evt_tx.send(WorkEvent::JobStarted {
        pair_id: pair.id.clone(),
        kind: "integrity".into(),
    });
    let log = match PairLogger::open(&log_file(&pair.id)) {
        Ok(l) => l,
        Err(e) => {
            let message = format!("cannot open log: {e}");
            report_notify(evt_tx, integrity_failed(&cfg.notify, &pair.name, &message));
            fail_job(evt_tx, &pair.id, message);
            return;
        }
    };
    if let Err(msg) = destination_ok(std::path::Path::new(&pair.destination)) {
        log.error(&msg);
        let mut st = AppState::load(&state_path());
        st.mark_integrity(&pair.id, false);
        st.record_integrity_message(&pair.id, &msg);
        let _ = st.save(&state_path());
        report_notify(
            evt_tx,
            destination_unavailable(&cfg.notify, &pair.name, &msg),
        );
        fail_job(evt_tx, &pair.id, msg);
        return;
    }
    let mut st = AppState::load(&state_path());
    match run_integrity(&cfg, &pair, &log, cancel) {
        Ok(r) => {
            let ok = r.outcome != IntegrityOutcome::Failed;
            st.mark_integrity(&pair.id, ok);
            st.record_integrity_message(&pair.id, &r.message);
            let _ = st.save(&state_path());
            if r.outcome == IntegrityOutcome::Failed {
                report_notify(
                    evt_tx,
                    integrity_failed(&cfg.notify, &pair.name, &r.message),
                );
            }
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok,
                message: r.message.clone(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone { message: r.message });
        }
        Err(e) => {
            st.mark_integrity(&pair.id, false);
            st.record_integrity_message(&pair.id, &e.0);
            let _ = st.save(&state_path());
            if !cancel.load(Ordering::SeqCst) {
                report_notify(evt_tx, integrity_failed(&cfg.notify, &pair.name, &e.0));
            }
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: false,
                message: e.0.clone(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone { message: e.0 });
        }
    }
    drop(lock);
}

fn run_measure(pair_id: &str, evt_tx: &Sender<WorkEvent>, cancel: &Arc<AtomicBool>) {
    let _ = evt_tx.send(WorkEvent::Status("Waiting for job lock…".into()));
    let lock = match acquire_wait(cancel) {
        Ok(l) => l,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let cfg = match load_cfg() {
        Ok(c) => c,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let Some(pair) = cfg.pair_by_id(pair_id).cloned() else {
        fail_job(evt_tx, pair_id, "pair not found".into());
        return;
    };
    let dest = std::path::Path::new(&pair.destination);
    if dest.join(".").exists() {
        if let Ok(entries) = std::fs::read_dir(dest) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".inprogress-") {
                    fail_job(
                        evt_tx,
                        &pair.id,
                        "Cannot measure while an incomplete snapshot is present".into(),
                    );
                    return;
                }
            }
        }
    }
    let _ = write_job(&JobInfo {
        pid: std::process::id(),
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        kind: "measure".into(),
        started: job_started_now(),
        queue: Vec::new(),
    });
    let _ = evt_tx.send(WorkEvent::JobStarted {
        pair_id: pair.id.clone(),
        kind: "measure".into(),
    });

    let previous = AppState::load(&state_path())
        .pairs
        .get(&pair.id)
        .and_then(|p| p.stats.clone());
    let evt = evt_tx.clone();
    let pair_id_persist = pair.id.clone();
    match measure_pair(
        dest,
        previous.as_ref(),
        cancel,
        move |p: MeasureProgress| {
            let _ = evt.send(WorkEvent::MeasureProgress(p));
        },
        |stats| persist_pair_stats(&pair_id_persist, stats),
    ) {
        Ok(result) => {
            persist_pair_stats(&pair.id, &result.stats);
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: true,
                message: "Size measurement finished".into(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone {
                message: "Size measurement finished".into(),
            });
        }
        Err(e) => {
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: false,
                message: e.clone(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone { message: e });
        }
    }
    drop(lock);
}

fn run_delete(
    pair_id: &str,
    snapshot: &str,
    evt_tx: &Sender<WorkEvent>,
    cancel: &Arc<AtomicBool>,
) {
    let _ = evt_tx.send(WorkEvent::Status("Waiting for job lock…".into()));
    let lock = match acquire_wait(cancel) {
        Ok(l) => l,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let cfg = match load_cfg() {
        Ok(c) => c,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let Some(pair) = cfg.pair_by_id(pair_id).cloned() else {
        fail_job(evt_tx, pair_id, "pair not found".into());
        return;
    };
    let dest = std::path::Path::new(&pair.destination);
    if dest_has_inprogress(dest) {
        fail_job(
            evt_tx,
            &pair.id,
            "Cannot delete a snapshot while an incomplete snapshot is present".into(),
        );
        return;
    }
    let _ = write_job(&JobInfo {
        pid: std::process::id(),
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        kind: "delete".into(),
        started: job_started_now(),
        queue: Vec::new(),
    });
    let _ = evt_tx.send(WorkEvent::JobStarted {
        pair_id: pair.id.clone(),
        kind: "delete".into(),
    });
    let log = PairLogger::open(&log_file(&pair.id)).ok();
    if let Some(log) = &log {
        log.info(&format!("Deleting snapshot {snapshot}"));
    }
    let _ = evt_tx.send(WorkEvent::Status(format!("Deleting snapshot {snapshot}…")));
    match delete_snapshot(dest, snapshot) {
        Ok(done) => {
            let mut st = AppState::load(&state_path());
            reconcile_pair(&mut st, &pair.id, &pair.destination);
            let _ = st.save(&state_path());
            let message = match &done.latest_now {
                Some(latest) => format!("Deleted snapshot {}; latest is {latest}", done.name),
                None => format!("Deleted snapshot {}; no snapshots remain", done.name),
            };
            if let Some(log) = &log {
                log.info(&message);
            }
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: true,
                message: message.clone(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone { message });
        }
        Err(e) => {
            let message = format!("Could not delete snapshot {snapshot}: {e}");
            if let Some(log) = &log {
                log.error(&message);
            }
            fail_job(evt_tx, &pair.id, message);
        }
    }
    drop(lock);
}

fn persist_pair_stats(pair_id: &str, stats: &crate::state::PairStats) {
    let path = state_path();
    let mut st = AppState::load(&path);
    st.pair_mut(pair_id).stats = Some(stats.clone());
    let _ = st.save(&path);
}

fn measure_after_backup(
    pair: &crate::config::FolderPair,
    stamp: &str,
    evt_tx: &Sender<WorkEvent>,
    cancel: &Arc<AtomicBool>,
    log: &PairLogger,
) {
    if cancel.load(Ordering::SeqCst) {
        return;
    }
    log.info(&format!("Measuring unique size of snapshot {stamp}"));
    let _ = write_job(&JobInfo {
        pid: std::process::id(),
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        kind: "measure".into(),
        started: job_started_now(),
        queue: Vec::new(),
    });
    let previous = AppState::load(&state_path())
        .pairs
        .get(&pair.id)
        .and_then(|p| p.stats.clone());
    let evt = evt_tx.clone();
    let pair_id = pair.id.clone();
    match measure_new_snapshot(
        std::path::Path::new(&pair.destination),
        stamp,
        previous.as_ref(),
        cancel,
        move |p: MeasureProgress| {
            let _ = evt.send(WorkEvent::MeasureProgress(p));
        },
        |stats| persist_pair_stats(&pair_id, stats),
    ) {
        Ok(result) => {
            persist_pair_stats(&pair.id, &result.stats);
            if let Some(stat) = result.stats.snapshots.get(stamp) {
                log.info(&format!(
                    "Snapshot {stamp} unique size {} ({} entries)",
                    stat.unique_bytes, stat.files
                ));
            }
        }
        Err(e) => {
            log.warn(&format!("Could not measure snapshot {stamp}: {e}"));
        }
    }
}

fn run_measure_source(pair_id: &str, evt_tx: &Sender<WorkEvent>, cancel: &Arc<AtomicBool>) {
    let _ = evt_tx.send(WorkEvent::Status("Waiting for job lock…".into()));
    let lock = match acquire_wait(cancel) {
        Ok(l) => l,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let cfg = match load_cfg() {
        Ok(c) => c,
        Err(e) => {
            fail_job(evt_tx, pair_id, e);
            return;
        }
    };
    let Some(pair) = cfg.pair_by_id(pair_id).cloned() else {
        fail_job(evt_tx, pair_id, "pair not found".into());
        return;
    };
    if crate::config::source_is_remote(&pair.source) {
        fail_job(
            evt_tx,
            pair_id,
            "Source size is only available for a local folder".into(),
        );
        return;
    }
    let _ = write_job(&JobInfo {
        pid: std::process::id(),
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        kind: "measure".into(),
        started: job_started_now(),
        queue: Vec::new(),
    });
    let _ = evt_tx.send(WorkEvent::JobStarted {
        pair_id: pair.id.clone(),
        kind: "measure".into(),
    });
    let evt = evt_tx.clone();
    match measure_source(
        std::path::Path::new(&pair.source),
        cancel,
        move |p: MeasureProgress| {
            let _ = evt.send(WorkEvent::MeasureProgress(p));
        },
    ) {
        Ok(bytes) => {
            let path = state_path();
            let mut st = AppState::load(&path);
            let stats = st.pair_mut(&pair.id).stats.get_or_insert_with(Default::default);
            stats.source_bytes = Some(bytes);
            stats.source_measured_at = Some(
                crate::schedule::now_local()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            );
            let _ = st.save(&path);
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: true,
                message: "Source size measurement finished".into(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone {
                message: "Source size measurement finished".into(),
            });
        }
        Err(e) => {
            let _ = evt_tx.send(WorkEvent::JobFinished {
                pair_id: pair.id.clone(),
                ok: false,
                message: e.clone(),
            });
            let _ = evt_tx.send(WorkEvent::QueueDone { message: e });
        }
    }
    drop(lock);
}

fn dest_has_inprogress(dest: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dest) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with(".inprogress-")
    })
}

fn reconcile_pair(state: &mut AppState, pair_id: &str, dest: &str) {
    let Ok(snaps) = list_snapshots(std::path::Path::new(dest)) else {
        return;
    };
    let mut oldest_first: Vec<String> = snaps.into_iter().map(|(n, _)| n).collect();
    oldest_first.reverse();
    if let Some(stats) = state.pair_mut(pair_id).stats.as_mut() {
        reconcile_cache(stats, &oldest_first);
    }
}

#[allow(dead_code)]
fn _keep_progress_type(_: TransferProgress, _: Duration) {}
