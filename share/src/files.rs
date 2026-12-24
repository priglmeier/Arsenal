//! The two files between Pesticide and the service, and saving lines safely.
//!
//! The format is the one in Pesticide's `Sharing_File_Format.md`: one item per line, with a
//! semicolon between the parts. Lines that start with `//` are notes.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::change::{resolve_bans, Change};

pub const OUTBOX: &str = "Pesticide_Outbox.txt";
pub const INBOX: &str = "Pesticide_Inbox.txt";
/// Pesticide's names for the two types it shares.
const TYPE_BAN: &str = "Ban";
const TYPE_UNBAN: &str = "Un-ban";
/// The length of a player identity.
const IDENTITY_LENGTH: usize = 36;

/// The service's own files go in this folder inside the Pesticide folder.
pub fn share_dir(folder: &Path) -> PathBuf {
    folder.join("Share")
}

/// New changes from this server, whose name is `server`. A missing file is the same as an empty
/// one, and so is a file that Pesticide is still writing: it is read again a moment later.
pub fn read_outbox(folder: &Path, server: &str) -> Vec<Change> {
    let path = folder.join(OUTBOX);
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    // Without a line end, the last line may be cut off. It is used only if it stays the same.
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        thread::sleep(Duration::from_millis(100));
        if fs::read(&path).ok().as_ref() != Some(&bytes) {
            return Vec::new();
        }
    }
    parse_outbox(&String::from_utf8_lossy(&bytes), server).unwrap_or_default()
}

/// Reads the outbox text. Returns `None` when it has fewer changes than its `Lines` line says.
fn parse_outbox(text: &str, server: &str) -> Option<Vec<Change>> {
    let mut expected: Option<usize> = None;
    let mut found = 0;
    let mut changes = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let parts: Vec<&str> = line.split(';').map(str::trim).collect();
        if expected.is_none() && parts.len() == 2 && parts[0] == "Lines" {
            expected = Some(parts[1].parse().ok()?);
            continue;
        }
        found += 1;
        changes.extend(outbox_change(&parts, server));
    }
    (found >= expected?).then_some(changes)
}

/// `Type; Number; Unix time; Identity; Player name; Admin; Reason`
fn outbox_change(parts: &[&str], server: &str) -> Option<Change> {
    if parts.len() < 7 {
        return None;
    }
    let kind = match parts[0] {
        TYPE_BAN => "BAN",
        TYPE_UNBAN => "UNBAN",
        _ => return None,
    };
    let change = Change {
        server: server.to_string(),
        number: parts[1].parse().ok()?,
        time: parts[2].parse().ok()?,
        kind: kind.to_string(),
        player_id: parts[3].to_lowercase(),
        player_name: parts[4].to_string(),
        admin: parts[5].to_string(),
        reason: parts[6].to_string(),
        length: "0".to_string(),
    };
    pesticide_accepts(&change).then_some(change)
}

/// Pesticide's own rules for a line: a 36-character identity and a 10-digit time.
fn pesticide_accepts(change: &Change) -> bool {
    change.player_id.chars().count() == IDENTITY_LENGTH
        && !change.player_id.contains(';')
        && (1_000_000_000..=9_999_999_999).contains(&change.time)
}

/// The inbox text without its `Version` line: the highest outbox number that is saved, then the
/// newest ban or un-ban of each player. Pesticide does not read other types yet.
///
/// A player whose newest change is from this server, `own`, is left out, because Pesticide has it
/// already. `offset` is the group's time minus this server's time.
pub fn inbox_text<'a>(
    confirmed: u64,
    changes: impl Iterator<Item = &'a Change>,
    own: Option<&str>,
    offset: i64,
) -> String {
    let mut out = format!("Received; {confirmed}\n");
    for mut change in resolve_bans(changes.filter(|c| pesticide_accepts(c))) {
        change.time -= offset;
        if own == Some(change.server.as_str()) || !pesticide_accepts(&change) {
            continue;
        }
        let kind = if change.kind == "BAN" { TYPE_BAN } else { TYPE_UNBAN };
        out.push_str(&format!(
            "{kind}; {}; {}; {}; {}; {}; {}; {}\n",
            change.id(),
            change.time,
            change.player_id,
            part(&change.player_name),
            part(&change.admin),
            part(&change.reason),
            part(&change.server),
        ));
    }
    out
}

/// A semicolon separates the parts, so inside one it becomes a comma.
fn part(text: &str) -> String {
    text.replace(';', ",").replace(['\r', '\n', '\t'], " ").trim().to_string()
}

/// Writes the inbox through a temporary file and a rename, so Pesticide never reads half a file.
/// The `Version` line is the time in milliseconds, so it is different every time.
pub fn write_inbox(folder: &Path, text: &str) -> io::Result<()> {
    let version = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    replace_file(&folder.join(INBOX), &format!("Version; {version}\n{text}"))
}

/// Replaces a whole file through a temporary file and a rename.
/// On Windows a rename fails while the file is open, so it tries again a few times.
pub fn replace_file(target: &Path, text: &str) -> io::Result<()> {
    let mut temp = target.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    fs::write(&temp, text)?;
    let mut last_error = None;
    for _ in 0..10 {
        match fs::rename(&temp, target) {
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

/// Adds one line to a file. With `sync` it waits until the line is on the disk. After an error the file is as it
/// was before. A last line that was cut off by a crash is ended first.
pub fn append_line(path: &Path, line: &str, sync: bool) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let length = file.metadata()?.len();
    let mut text = String::new();
    if length > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            text.push('\n');
        }
    }
    text.push_str(line);
    text.push('\n');
    file.seek(SeekFrom::End(0))?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| if sync { file.sync_data() } else { Ok(()) });
    if result.is_err() {
        let _ = file.set_len(length);
    }
    result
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

    const P1: &str = "11111111-1111-1111-1111-111111111111";
    const P2: &str = "22222222-2222-2222-2222-222222222222";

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
        assert!(read_outbox(&dir, "S").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_outbox_is_read_as_pesticide_writes_it() {
        let dir = temp_folder("outbox");
        let text = format!(
            "// Bans and un-bans of this server for other servers. Written by Pesticide, do not edit.\r\n\
             Lines; 3\r\n\
             Ban; 13; 1798042000; {}; Player Name; Admin Name; Reason\r\n\
             garbage\r\n\
             Un-ban; 14; 1798042100; {P2}; Player Name; Admin Name; \r\n",
            P1.to_uppercase()
        );
        fs::write(dir.join(OUTBOX), text).unwrap();
        let list = read_outbox(&dir, "Server2");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id(), "Server2-13");
        assert_eq!((list[0].kind.as_str(), list[0].time), ("BAN", 1_798_042_000));
        assert_eq!(list[0].player_id, P1);
        assert_eq!(list[0].player_name, "Player Name");
        assert_eq!(list[0].admin, "Admin Name");
        assert_eq!(list[0].reason, "Reason");
        assert_eq!((list[1].kind.as_str(), list[1].reason.as_str()), ("UNBAN", ""));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_outbox_that_is_still_being_written_waits() {
        let line = format!("Ban; 1; 1798042000; {P1}; N; A; R\n");
        assert_eq!(parse_outbox("", "S"), None);
        assert_eq!(parse_outbox("// Note\n", "S"), None);
        assert_eq!(parse_outbox(&format!("Lines; 2\n{line}"), "S"), None);
        assert_eq!(parse_outbox(&format!("Lines; 1\n{line}"), "S").unwrap().len(), 1);
        assert_eq!(parse_outbox("Lines; 0\n", "S"), Some(Vec::new()));
    }

    #[test]
    fn the_inbox_is_replaced_whole_with_a_new_version() {
        let dir = temp_folder("inbox");
        write_inbox(&dir, "same\n").unwrap();
        let first = fs::read_to_string(dir.join(INBOX)).unwrap();
        thread::sleep(Duration::from_millis(5));
        write_inbox(&dir, "same\n").unwrap();
        let second = fs::read_to_string(dir.join(INBOX)).unwrap();
        assert!(first.starts_with("Version; ") && first.ends_with("\nsame\n"));
        assert_eq!(second.lines().count(), 2);
        assert_ne!(first, second);
        assert!(!dir.join(format!("{INBOX}.tmp")).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_inbox_text_has_the_newest_change_of_each_player() {
        let mut named = ban("Server2", 17, 1_798_040_900, "BAN", P2);
        named.player_name = "Semi;colon".into();
        named.reason = String::new();
        let changes = vec![
            ban("A", 1, 1_798_000_100, "BAN", P1),
            ban("B", 1, 1_798_000_200, "UNBAN", P1),
            ban("A", 2, 1_798_000_300, "KICK", P1),
            ban("A", 3, 1_798_000_300, "BAN", "too-short"),
            named,
        ];
        assert_eq!(
            inbox_text(7, changes.iter(), None, 0),
            format!(
                "Received; 7\n\
                 Un-ban; B-1; 1798000200; {P1}; N; A; R; B\n\
                 Ban; Server2-17; 1798040900; {P2}; Semi,colon; A; ; Server2\n"
            )
        );
    }

    #[test]
    fn the_inbox_has_this_servers_time_and_not_its_own_changes() {
        let changes = vec![
            ban("A", 1, 1_798_000_100, "BAN", P1),
            ban("Me", 1, 1_798_000_200, "UNBAN", P1),
            ban("Me", 2, 1_798_000_100, "BAN", P2),
            ban("A", 2, 1_798_000_200, "UNBAN", P2),
        ];
        // The older ban of A is not given either, because the own un-ban is newer.
        assert_eq!(
            inbox_text(2, changes.iter(), Some("Me"), 100),
            format!("Received; 2\nUn-ban; A-2; 1798000100; {P2}; N; A; R; A\n")
        );
        assert_eq!(inbox_text(2, changes.iter(), None, 0).lines().count(), 3);
    }

    #[test]
    fn a_line_cut_off_by_a_crash_does_not_damage_the_next_one() {
        let dir = temp_folder("append");
        let path = dir.join("log.txt");
        append_line(&path, "one", true).unwrap();
        fs::write(&path, "one\ntw").unwrap();
        append_line(&path, "three", true).unwrap();
        append_line(&path, "four", true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntw\nthree\nfour\n");
        fs::remove_dir_all(dir).unwrap();
    }
}
