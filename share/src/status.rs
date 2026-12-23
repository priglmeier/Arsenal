//! The service's status file, which Arsenal reads to show what the service is doing.
//!
//! `Share/service.status` holds `key=value` lines: `state`, `role`, `server`, `pid`,
//! `updated` (seconds since 1970), and `message`. A copy that was updated in the last
//! few seconds means a service is running.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::share_dir;

pub const STATUS_FILE: &str = "service.status";
pub const STOP_FILE: &str = "stop";
/// A status older than this many seconds is treated as a service that is no longer running.
pub const FRESH_SECONDS: u64 = 5;

pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct Status {
    dir: PathBuf,
    role: String,
    server: String,
}

impl Status {
    pub fn new(folder: &Path, role: &str, server: &str) -> Self {
        Self {
            dir: share_dir(folder),
            role: role.to_string(),
            server: server.to_string(),
        }
    }

    pub fn write(&self, state: &str, message: &str) {
        let text = format!(
            "state={state}\nrole={}\nserver={}\npid={}\nupdated={}\nmessage={}\n",
            self.role,
            self.server,
            std::process::id(),
            now_seconds(),
            message.replace(['\n', '\r'], " ")
        );
        let _ = fs::write(self.dir.join(STATUS_FILE), text);
    }

    /// True when a stop was asked for. The request file is removed.
    pub fn stop_requested(&self) -> bool {
        let path = self.dir.join(STOP_FILE);
        if path.exists() {
            let _ = fs::remove_file(path);
            true
        } else {
            false
        }
    }
}

/// What a status file says, for Arsenal and for the start-up check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatusInfo {
    pub state: String,
    pub role: String,
    pub server: String,
    pub pid: u32,
    pub updated: u64,
    pub message: String,
}

impl StatusInfo {
    /// Reads `<Pesticide folder>/Share/service.status`.
    pub fn read(folder: &Path) -> Option<StatusInfo> {
        let text = fs::read_to_string(share_dir(folder).join(STATUS_FILE)).ok()?;
        let mut info = StatusInfo::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "state" => info.state = value.to_string(),
                "role" => info.role = value.to_string(),
                "server" => info.server = value.to_string(),
                "pid" => info.pid = value.parse().unwrap_or(0),
                "updated" => info.updated = value.parse().unwrap_or(0),
                "message" => info.message = value.to_string(),
                _ => {}
            }
        }
        Some(info)
    }

    pub fn is_fresh(&self) -> bool {
        now_seconds().saturating_sub(self.updated) <= FRESH_SECONDS
    }
}

/// Asks a running service to stop by creating the stop file.
pub fn request_stop(folder: &Path) -> std::io::Result<()> {
    fs::write(share_dir(folder).join(STOP_FILE), "stop\n")
}
