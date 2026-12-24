//! Backups of the shared changes, one file each, in `Sharing_Backups` in the Pesticide folder.
//!
//! The folder is beside `Share`, so it is still there when `Share` is deleted. A backup has the
//! changes only: no keys, no join codes, and no list of allowed servers.
//!
//! The name ends with the date: `Pesticide_Sharing_Backup_HHMMSS_MMDDYYYY.txt`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDateTime};

use crate::change::Change;
use crate::files::replace_file;

pub const BACKUPS_DIR: &str = "Sharing_Backups";
/// The oldest ones are deleted when there are more.
pub const KEEP: usize = 30;
const NAME_FORMAT: &str = "Pesticide_Sharing_Backup_%H%M%S_%m%d%Y.txt";
const COUNT: &str = "# Changes: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub name: String,
    pub time: NaiveDateTime,
}

pub fn backups_dir(folder: &Path) -> PathBuf {
    folder.join(BACKUPS_DIR)
}

/// All backups, newest first. Other files in the folder are ignored.
pub fn list(folder: &Path) -> Vec<Backup> {
    let Ok(entries) = fs::read_dir(backups_dir(folder)) else {
        return Vec::new();
    };
    let mut found: Vec<Backup> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|name| {
            let time = NaiveDateTime::parse_from_str(&name, NAME_FORMAT).ok()?;
            Some(Backup { name, time })
        })
        .collect();
    found.sort_by(|a, b| b.time.cmp(&a.time));
    found
}

/// Saves a backup and deletes the oldest ones above `KEEP`. Returns its file name.
pub fn create(folder: &Path, changes: &[Change]) -> io::Result<String> {
    create_at(folder, changes, Local::now().naive_local())
}

fn create_at(folder: &Path, changes: &[Change], time: NaiveDateTime) -> io::Result<String> {
    let dir = backups_dir(folder);
    fs::create_dir_all(&dir)?;
    // Two in the same second get their own files.
    let mut time = time;
    while dir.join(time.format(NAME_FORMAT).to_string()).exists() {
        time += chrono::Duration::seconds(1);
    }
    let name = time.format(NAME_FORMAT).to_string();
    let mut text = format!("# Backup of the shared bans. Written by Arsenal, do not edit.\n{COUNT}{}\n", changes.len());
    for change in changes {
        text.push_str(&change.to_line());
        text.push('\n');
    }
    replace_file(&dir.join(&name), &text)?;
    // The new one is never deleted, also when the clock was ahead before.
    let others = list(folder).into_iter().filter(|b| b.name != name);
    for old in others.skip(KEEP - 1) {
        let _ = fs::remove_file(dir.join(old.name));
    }
    Ok(name)
}

/// Reads a backup. One that is cut off or damaged is an error, so it is never half restored.
pub fn read(folder: &Path, name: &str) -> io::Result<Vec<Change>> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    if !list(folder).iter().any(|b| b.name == name) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "There is no such backup"));
    }
    let text = fs::read_to_string(backups_dir(folder).join(name))?;
    let expected: usize = text
        .lines()
        .find_map(|l| l.strip_prefix(COUNT))
        .and_then(|n| n.trim().parse().ok())
        .ok_or_else(|| bad("The backup is damaged"))?;
    let changes: Vec<Change> = text.lines().filter_map(Change::parse).collect();
    if changes.len() != expected {
        return Err(bad("The backup is damaged"));
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arsenal-share-bak-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn change(number: u64) -> Change {
        Change::parse(&format!("M-{number}\t1798000000\tBAN\tp\tn\ta\tr\t0")).unwrap()
    }

    #[test]
    fn a_backup_is_read_back_and_a_damaged_one_is_refused() {
        let dir = temp_folder("read");
        let changes = vec![change(1), change(2)];
        let name = create(&dir, &changes).unwrap();
        assert_eq!(read(&dir, &name).unwrap(), changes);
        let path = backups_dir(&dir).join(&name);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, &text[..text.len() - 20]).unwrap();
        assert!(read(&dir, &name).is_err());
        fs::write(&path, "").unwrap();
        assert!(read(&dir, &name).is_err());
        assert!(read(&dir, "../Share/ledger.txt").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn thirty_are_kept_and_other_files_are_left_alone() {
        let dir = temp_folder("keep");
        let start = NaiveDateTime::parse_from_str("12202026 080000", "%m%d%Y %H%M%S").unwrap();
        for day in 0..33 {
            create_at(&dir, &[change(1)], start + chrono::Duration::days(day)).unwrap();
        }
        fs::write(backups_dir(&dir).join("Notes.txt"), "mine").unwrap();
        // The clock is set back: the new one stays, although its date is the oldest.
        let name = create_at(&dir, &[change(1)], start).unwrap();
        assert_ne!(create_at(&dir, &[change(1)], start + chrono::Duration::days(32)).unwrap(), name);
        let name = create_at(&dir, &[change(1)], start).unwrap();
        let all = list(&dir);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all[0].time, start + chrono::Duration::days(32) + chrono::Duration::seconds(1));
        assert_eq!(all[KEEP - 1].name, name);
        assert_eq!(name, "Pesticide_Sharing_Backup_080000_12202026.txt");
        assert!(backups_dir(&dir).join("Notes.txt").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
