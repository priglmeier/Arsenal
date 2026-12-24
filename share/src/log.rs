//! The sharing log, `Pesticide_Sharing_MMDDYYYY.log` in the Pesticide folder, one file a day.
//!
//! A line has the date and time, the level, what happened, and its details:
//! `12/23/2026 20:01:05  INFO: Sent to Primary-1; Type: Ban; Player: Name`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::change::Change;
use crate::files::append_line;

/// The same message from outside, such as a refused connection, is written this often at most.
const REPEAT: Duration = Duration::from_secs(600);
/// With more changes than this at once, one line has their number.
const SINGLE_LINES: usize = 10;

pub fn file_for_today(folder: &Path) -> PathBuf {
    folder.join(chrono::Local::now().format("Pesticide_Sharing_%m%d%Y.log").to_string())
}

pub struct Log {
    folder: PathBuf,
    /// Messages of `once`, and when they were written.
    seen: Mutex<HashMap<String, Instant>>,
}

impl Log {
    pub fn new(folder: &Path) -> Log {
        Log { folder: folder.to_path_buf(), seen: Mutex::new(HashMap::new()) }
    }

    fn write(&self, level: &str, text: &str) {
        let time = chrono::Local::now().format("%m/%d/%Y %H:%M:%S");
        let text = text.replace(['\r', '\n', '\t'], " ");
        // There is no better place to report that the log itself cannot be written.
        let _ = append_line(&file_for_today(&self.folder), &format!("{time}  {level}: {text}"), false);
    }

    pub fn info(&self, text: &str) {
        self.write("INFO", text);
    }

    pub fn warn(&self, text: &str) {
        self.write("WARNING", text);
    }

    pub fn error(&self, text: &str) {
        self.write("ERROR", text);
    }

    /// True when this message was not written lately.
    pub fn is_new(&self, text: &str) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, at| at.elapsed() < REPEAT);
        seen.insert(text.to_string(), Instant::now()).is_none()
    }

    pub fn warn_once(&self, text: &str) {
        if self.is_new(text) {
            self.warn(text);
        }
    }

    pub fn error_once(&self, text: &str) {
        if self.is_new(text) {
            self.error(text);
        }
    }

    /// The connection works again, so the next problem is news.
    pub fn forget(&self) {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// `what` is such as `Sent to Primary-1`.
    pub fn changes(&self, what: &str, changes: &[Change]) {
        if changes.len() > SINGLE_LINES {
            self.info(&format!("{what}; Changes: {}", changes.len()));
            return;
        }
        for c in changes {
            let kind = match c.kind.as_str() {
                "BAN" => "Ban",
                "UNBAN" => "Un-ban",
                other => other,
            };
            self.info(&format!(
                "{what}; Type: {kind}; Player: {}; Player ID: {}; Admin: {}; Reason: {}; Change ID: {}",
                c.player_name,
                c.player_id,
                c.admin,
                c.reason,
                c.id()
            ));
        }
    }
}
