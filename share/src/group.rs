//! Who is the master and who is the Backup Master, as this server knows it.
//!
//! Each promotion raises `term`, and each other change raises `rev`. The highest record wins
//! everywhere, so an old master that comes back finds the higher number and becomes a member.
//! `seat` is the `rev` at which the master chose this Backup Master: when two were promoted apart,
//! the one that was chosen later wins.
//!
//! `Share/group.txt` holds the record, the old masters that still have to be told about a
//! promotion, and the join code that was used last.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::{replace_file, share_dir};

const GROUP_FILE: &str = "group.txt";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    /// The public key.
    pub key: String,
    /// Empty for a first master: each member then uses the address from its own settings.
    pub address: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub term: u64,
    pub seat: u64,
    pub rev: u64,
    pub master: Peer,
    pub backup: Option<Peer>,
}

impl Group {
    /// A new group with this server as its master.
    pub fn new(name: &str, key: &str) -> Group {
        Group {
            term: 1,
            seat: 0,
            rev: 0,
            master: Peer { name: name.into(), key: key.into(), address: String::new() },
            backup: None,
        }
    }

    /// Records are compared by this.
    pub fn version(&self) -> (u64, u64, u64, &str) {
        (self.term, self.seat, self.rev, &self.master.key)
    }

    pub fn is_backup(&self, key: &str) -> bool {
        self.backup.as_ref().is_some_and(|b| b.key == key)
    }

    pub fn to_line(&self) -> String {
        let none = Peer::default();
        let b = self.backup.as_ref().unwrap_or(&none);
        let m = &self.master;
        [
            &self.term.to_string(),
            &self.seat.to_string(),
            &self.rev.to_string(),
            &m.name,
            &m.key,
            &m.address,
            &b.name,
            &b.key,
            &b.address,
        ]
        .map(String::as_str)
        .join("\t")
    }

    pub fn parse(text: &str) -> Option<Group> {
        let f: Vec<&str> = text.split('\t').collect();
        let [term, seat, rev, mn, mk, ma, bn, bk, ba] = f.as_slice() else {
            return None;
        };
        let peer = |n: &str, k: &str, a: &str| Peer { name: n.into(), key: k.into(), address: a.into() };
        if mk.is_empty() {
            return None;
        }
        Some(Group {
            term: term.parse().ok()?,
            seat: seat.parse().ok()?,
            rev: rev.parse().ok()?,
            master: peer(mn, mk, ma),
            backup: (!bk.is_empty()).then(|| peer(bn, bk, ba)),
        })
    }
}

/// What this server remembers between starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub group: Option<Group>,
    /// After a promotion: the old master, until it knows about it.
    pub old_masters: Vec<Peer>,
    pub used_code: String,
}

impl Saved {
    pub fn load(folder: &Path) -> Saved {
        let mut saved = Saved::default();
        let text = fs::read_to_string(share_dir(folder).join(GROUP_FILE)).unwrap_or_default();
        for line in text.lines() {
            match line.split_once('\t') {
                Some(("GROUP", rest)) => saved.group = Group::parse(rest),
                Some(("OLD", rest)) => {
                    if let [n, k, a] = rest.split('\t').collect::<Vec<_>>().as_slice() {
                        saved.old_masters.push(Peer {
                            name: n.to_string(),
                            key: k.to_string(),
                            address: a.to_string(),
                        });
                    }
                }
                Some(("USED", rest)) => saved.used_code = rest.to_string(),
                _ => {}
            }
        }
        saved
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        let mut text = String::from("# Arsenal Share: written by the service. Do not edit.\n");
        if let Some(group) = &self.group {
            text.push_str(&format!("GROUP\t{}\n", group.to_line()));
        }
        for p in &self.old_masters {
            text.push_str(&format!("OLD\t{}\t{}\t{}\n", p.name, p.key, p.address));
        }
        if !self.used_code.is_empty() {
            text.push_str(&format!("USED\t{}\n", self.used_code));
        }
        replace_file(&share_dir(folder).join(GROUP_FILE), &text)
    }
}

/// The port of an address such as `192.168.1.10:7420`.
pub fn port_of(address: &str) -> Option<u16> {
    let (host, port) = address.trim().rsplit_once(':')?;
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    port.parse().ok().filter(|p| *p != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_round_trips() {
        let dir = std::env::temp_dir().join(format!("arsenal-share-group-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(share_dir(&dir)).unwrap();
        assert_eq!(Saved::load(&dir), Saved::default());
        let mut group = Group::new("M", "km");
        assert_eq!(Group::parse(&group.to_line()), Some(group.clone()));
        let b = Peer { name: "B".into(), key: "kb".into(), address: "10.0.0.2:7420".into() };
        group.backup = Some(b.clone());
        let saved = Saved { group: Some(group), old_masters: vec![b], used_code: "CODE".into() };
        saved.save(&dir).unwrap();
        assert_eq!(Saved::load(&dir), saved);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_promotion_beats_every_other_change() {
        let mut old = Group::new("M", "z");
        old.rev = 99;
        let mut new = Group::new("B", "a");
        new.term = 2;
        assert!(new.version() > old.version());
    }

    #[test]
    fn addresses_need_a_host_and_a_port() {
        assert_eq!(port_of("192.168.1.10:7420"), Some(7420));
        assert_eq!(port_of("192.168.1.10"), None);
        assert_eq!(port_of(":7420"), None);
        assert_eq!(port_of("host:0"), None);
    }
}
