//! The two files between Pesticide and the service, and the service's own status files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::change::{resolve_bans, Change};

pub const OUTBOX: &str = "Pesticide_Outbox.txt";
pub const INBOX: &str = "Pesticide_Inbox.txt";
/// How many non-ban changes the inbox carries.
const INBOX_TAIL: usize = 500;

/// The service's own files go in this folder inside the Pesticide folder.
pub fn share_dir(folder: &Path) -> PathBuf {
    folder.join("Share")
}

/// New changes from this server. A missing file is the same as an empty one.
pub fn read_outbox(folder: &Path) -> Vec<Change> {
    match fs::read_to_string(folder.join(OUTBOX)) {
        Ok(text) => text.lines().filter_map(Change::parse).collect(),
        Err(_) => Vec::new(),
    }
}

/// The inbox text: a short header, then the newest ban or un-ban for each player, then the
/// latest other changes. `confirmed` is the highest outbox number the master has stored.
pub fn inbox_text(confirmed: u64, seq: u64, changes: &[Change]) -> String {
    let mut out = String::new();
    out.push_str("#ARSENAL-SHARE\t1\n");
    out.push_str(&format!("#CONFIRMED\t{confirmed}\n"));
    out.push_str(&format!("#SEQ\t{seq}\n"));
    for change in resolve_bans(changes.iter()) {
        out.push_str(&change.to_line());
        out.push('\n');
    }
    let others: Vec<&Change> = changes.iter().filter(|c| !c.is_ban_state()).collect();
    let start = others.len().saturating_sub(INBOX_TAIL);
    for change in &others[start..] {
        out.push_str(&change.to_line());
        out.push('\n');
    }
    out
}

/// Writes the inbox through a temporary file and a rename, so Pesticide never reads half a file.
/// On Windows a rename fails while the file is open, so it tries again a few times.
pub fn write_inbox(folder: &Path, text: &str) -> io::Result<()> {
    let target = folder.join(INBOX);
    let temp = folder.join(format!("{INBOX}.tmp"));
    fs::write(&temp, text)?;
    let mut last_error = None;
    for _ in 0..10 {
        match fs::rename(&temp, &target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_error = Some(err);
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let _ = fs::remove_file(&temp);
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "rename failed")))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn temp_folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arsenal-share-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ban(server: &str, number: u64, time: i64, kind: &str, player: &str) -> Change {
        Change {
            server: server.into(),
            number,
            time,
            kind: kind.into(),
            player_id: player.into(),
            player_name: "N".into(),
            admin: "A".into(),
            reason: "R".into(),
            length: "0".into(),
        }
    }

    #[test]
    fn a_missing_outbox_is_empty() {
        let dir = temp_folder("missing");
        assert!(read_outbox(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_outbox_skips_damaged_lines() {
        let dir = temp_folder("outbox");
        let good = ban("S", 1, 5, "BAN", "p").to_line();
        fs::write(dir.join(OUTBOX), format!("{good}\ngarbage\n\n")).unwrap();
        assert_eq!(read_outbox(&dir).len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_inbox_is_replaced_whole() {
        let dir = temp_folder("inbox");
        write_inbox(&dir, "first\n").unwrap();
        write_inbox(&dir, "second\n").unwrap();
        assert_eq!(fs::read_to_string(dir.join(INBOX)).unwrap(), "second\n");
        assert!(!dir.join(format!("{INBOX}.tmp")).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_inbox_text_has_a_header_and_resolved_bans() {
        let changes = vec![
            ban("A", 1, 100, "BAN", "p1"),
            ban("B", 1, 200, "UNBAN", "p1"),
            ban("A", 2, 150, "KICK", "p2"),
        ];
        let text = inbox_text(7, 3, &changes);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "#ARSENAL-SHARE\t1");
        assert_eq!(lines[1], "#CONFIRMED\t7");
        assert_eq!(lines[2], "#SEQ\t3");
        assert_eq!(lines.len(), 5);
        assert!(lines[3].contains("UNBAN"));
        assert!(lines[4].contains("KICK"));
    }
}
