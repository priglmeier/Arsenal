//! The group's time, so that the newest change wins although the clocks of the servers differ.
//!
//! The master's clock counts. It sends its time to every server that connects, and each server
//! keeps the difference to its own clock. Changes are stored with the group's time. Pesticide
//! compares with the clock of its own server, so the inbox gets the times of that clock.
//!
//! The group's time never runs behind the newest change. So when the master's clock was ahead and
//! is set right, new changes still count as newer than the ones before.
//!
//! `Share/clock.txt` has the difference, for the time without a connection.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::files::{replace_file, share_dir};

const CLOCK_FILE: &str = "clock.txt";
/// Smaller differences are the delay of the network, and are left alone.
pub const TOLERANCE: i64 = 5;
/// A change dated later than this has a broken date, and the group's time does not follow it.
const LATEST: i64 = 9_000_000_000;

#[derive(Debug, Default)]
pub struct Clock {
    /// The group's time minus this server's time, in seconds.
    offset: i64,
    is_known: bool,
    file: Option<PathBuf>,
}

impl Clock {
    pub fn load(folder: &Path) -> Clock {
        let file = share_dir(folder).join(CLOCK_FILE);
        let offset = fs::read_to_string(&file)
            .ok()
            .and_then(|text| text.trim().strip_prefix("OFFSET\t")?.parse().ok());
        Clock { offset: offset.unwrap_or(0), is_known: offset.is_some(), file: Some(file) }
    }

    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// False until the master was reached once.
    pub fn is_known(&self) -> bool {
        self.is_known
    }

    /// The master sent its time. Returns true when the difference is another one now.
    pub fn compare(&mut self, group_time: i64, now: i64) -> io::Result<bool> {
        let offset = group_time - now;
        if self.is_known && (offset - self.offset).abs() < TOLERANCE {
            return Ok(false);
        }
        let offset = if offset.abs() < TOLERANCE { 0 } else { offset };
        self.set(offset)
    }

    /// The master is an older Arsenal that does not send its time.
    pub fn assume_equal(&mut self) -> io::Result<bool> {
        if self.is_known {
            return Ok(false);
        }
        self.set(0)
    }

    /// Moves the group's time forward when a change is dated later than it.
    pub fn follow(&mut self, newest_change: i64, now: i64) -> io::Result<bool> {
        if newest_change >= LATEST || newest_change <= now + self.offset + TOLERANCE {
            return Ok(false);
        }
        self.set(newest_change + 1 - now)
    }

    fn set(&mut self, offset: i64) -> io::Result<bool> {
        let is_other = offset != self.offset;
        self.offset = offset;
        self.is_known = true;
        if let Some(file) = &self.file {
            replace_file(file, &format!("OFFSET\t{offset}\n"))?;
        }
        Ok(is_other)
    }
}

/// `2 h 5 min ahead of` or `40 s behind`, for the log.
pub fn describe(offset: i64) -> String {
    let secs = offset.unsigned_abs();
    let time = match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    };
    format!("{time} {}", if offset > 0 { "behind" } else { "ahead of" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_differences_are_left_alone() {
        let mut c = Clock::default();
        assert!(!c.is_known());
        assert!(!c.compare(1002, 1000).unwrap());
        assert!(c.is_known() && c.offset() == 0);
        assert!(c.compare(8200, 1000).unwrap());
        assert_eq!(c.offset(), 7200);
        assert!(!c.compare(8203, 1000).unwrap());
        assert_eq!(c.offset(), 7200);
        assert!(c.compare(1001, 1000).unwrap());
        assert_eq!(c.offset(), 0);
    }

    #[test]
    fn the_time_never_runs_behind_the_newest_change() {
        let mut c = Clock::default();
        assert!(!c.follow(1004, 1000).unwrap());
        assert!(c.follow(8200, 1000).unwrap());
        assert_eq!(1000 + c.offset(), 8201);
        assert!(!c.follow(8200, 1000).unwrap());
        assert!(!c.follow(9_999_999_999, 1000).unwrap());
    }

    #[test]
    fn the_difference_is_kept_between_starts() {
        let dir = std::env::temp_dir().join(format!("arsenal-share-clock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(share_dir(&dir)).unwrap();
        Clock::load(&dir).compare(500, 1000).unwrap();
        let c = Clock::load(&dir);
        assert!(c.is_known() && c.offset() == -500);
        assert_eq!(describe(-500), "8 min ahead of");
        assert_eq!(describe(7500), "2 h 5 min behind");
        fs::remove_dir_all(dir).unwrap();
    }
}
