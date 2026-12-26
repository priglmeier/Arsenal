//! Requests from Arsenal to a running service.
//!
//! Arsenal drops a small file into `Share/commands`. The service reads each one, carries it
//! out, and deletes it, so only the service ever writes the list of allowed servers.
//!
//! - `ADD  name`: creates a one-time join code for a new server
//! - `REMOVE  name`: takes a server off the list
//! - `BACKUP  name  address`: chooses the Backup Master and the address it is reached at
//! - `NOBACKUP`: the group has no Backup Master any more
//! - `SYNC`: compares everything with every connected server
//! - `SAVE`: creates a backup of the shared changes
//! - `RESTORE  file`: adds what is missing from a backup
//! - `PROMOTE`: on the Backup Master, turns it into the master

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::share_dir;

const COMMANDS_DIR: &str = "commands";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Add(String),
    Remove(String),
    Backup(String, String),
    NoBackup,
    Promote,
    Sync,
    Save,
    Restore(String),
}

fn commands_dir(folder: &Path) -> PathBuf {
    share_dir(folder).join(COMMANDS_DIR)
}

/// Used by Arsenal: asks the service to carry out `command`.
pub fn send(folder: &Path, command: &Command) -> io::Result<()> {
    let dir = commands_dir(folder);
    fs::create_dir_all(&dir)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let line = match command {
        Command::Add(name) => format!("ADD\t{name}\n"),
        Command::Remove(name) => format!("REMOVE\t{name}\n"),
        Command::Backup(name, address) => format!("BACKUP\t{name}\t{address}\n"),
        Command::NoBackup => "NOBACKUP\n".to_string(),
        Command::Promote => "PROMOTE\n".to_string(),
        Command::Sync => "SYNC\n".to_string(),
        Command::Save => "SAVE\n".to_string(),
        Command::Restore(name) => format!("RESTORE\t{name}\n"),
    };
    let temp = dir.join(format!("{nanos}.tmp"));
    fs::write(&temp, line)?;
    fs::rename(&temp, dir.join(format!("{nanos}.cmd")))
}

/// Used by the service: reads and deletes every waiting request, oldest first.
pub fn take(folder: &Path) -> Vec<Command> {
    let dir = commands_dir(folder);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "cmd"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        if let Ok(text) = fs::read_to_string(&path) {
            let line = text.lines().next().unwrap_or("");
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["ADD", name] => out.push(Command::Add(name.to_string())),
                ["REMOVE", name] => out.push(Command::Remove(name.to_string())),
                ["BACKUP", name, address] => {
                    out.push(Command::Backup(name.to_string(), address.to_string()))
                }
                ["NOBACKUP"] => out.push(Command::NoBackup),
                ["PROMOTE"] => out.push(Command::Promote),
                ["SYNC"] => out.push(Command::Sync),
                ["SAVE"] => out.push(Command::Save),
                ["RESTORE", name] => out.push(Command::Restore(name.to_string())),
                _ => {}
            }
        }
        let _ = fs::remove_file(&path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_arrive_in_order_and_are_deleted() {
        let dir = std::env::temp_dir().join(format!("arsenal-share-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let all = vec![
            Command::Add("S2".into()),
            Command::Remove("S3".into()),
            Command::Backup("S4".into(), "10.0.0.4:7420".into()),
            Command::NoBackup,
            Command::Promote,
            Command::Sync,
            Command::Save,
            Command::Restore("file.txt".into()),
        ];
        for command in &all {
            send(&dir, command).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(take(&dir), all);
        assert!(take(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
