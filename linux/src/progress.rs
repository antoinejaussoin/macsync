use crate::rsync::TransferProgress;

/// Receives live rsync output. Daemon uses stdio; the TUI uses a channel.
pub trait ProgressSink: Send + Sync {
    fn on_progress(&self, progress: &TransferProgress);
    fn on_stats_line(&self, line: &str);
    fn on_rsync_line(&self, line: &str);
}

/// Forwards rsync progress to a channel for the TUI worker.
pub struct ChannelSink {
    tx: std::sync::Mutex<std::sync::mpsc::Sender<crate::tui::WorkEvent>>,
}

impl ChannelSink {
    pub fn new(tx: std::sync::mpsc::Sender<crate::tui::WorkEvent>) -> Self {
        Self {
            tx: std::sync::Mutex::new(tx),
        }
    }
}

impl ProgressSink for ChannelSink {
    fn on_progress(&self, progress: &TransferProgress) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(crate::tui::WorkEvent::BackupProgress(progress.clone()));
        }
    }

    fn on_stats_line(&self, _line: &str) {
        // The TUI tails the on-disk log. Live undated channel lines made it flicker.
    }

    fn on_rsync_line(&self, _line: &str) {}
}

/// Mirrors progress to stdout/stderr, matching the old daemon behaviour.
pub struct StdioSink;

impl ProgressSink for StdioSink {
    fn on_progress(&self, progress: &TransferProgress) {
        println!("{}", progress.summary_line());
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }

    fn on_stats_line(&self, line: &str) {
        println!("{line}");
    }

    fn on_rsync_line(&self, line: &str) {
        eprintln!("rsync: {line}");
    }
}
