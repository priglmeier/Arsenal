//! The master's list of allowed servers and the one-time join codes waiting to be used.
//!
//! The file `Share/servers.txt` has one line per entry, fields separated by tabs:
//!
//! - `MEMBER  name  key  last-seen  address`
//! - `CODE  code  expires  name`
//!
//! The key is the server's public key, which is not a secret. A waiting code is one, so the file is
//! never logged. `address` is where the server last connected from.
//!
//! Only the service writes the file. The Backup Master has a copy, without the codes.
//! `SERVER` lines are from before the encryption. They are ignored, so those servers join again.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::{replace_file, share_dir};
use crate::random;

pub const SERVERS_FILE: &str = "servers.txt";
/// A join code works for this many seconds.
pub const CODE_LIFETIME: u64 = 600;
/// A server counts as online when it was seen this recently (seconds).
pub const ONLINE_SECONDS: u64 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub name: String,
    pub key: String,
    pub last_seen: u64,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeEntry {
    pub code: String,
    pub name: String,
    pub expires: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowed {
    pub servers: Vec<ServerEntry>,
    pub codes: Vec<CodeEntry>,
}

/// Checks a server name: letters, digits, dashes, and underscores, up to 40 characters.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Upper case, with dashes and spaces removed, so `k7qm 4xnp` matches `K7QM-4XNP`.
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

impl Allowed {
    pub fn parse(text: &str) -> Allowed {
        let mut allowed = Allowed::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["MEMBER", name, key, seen, address] if valid_name(name) => {
                    allowed.servers.push(ServerEntry {
                        name: name.to_string(),
                        key: key.to_string(),
                        last_seen: seen.parse().unwrap_or(0),
                        address: address.to_string(),
                    })
                }
                ["CODE", code, expires, name] if valid_name(name) => {
                    allowed.codes.push(CodeEntry {
                        code: code.to_string(),
                        name: name.to_string(),
                        expires: expires.parse().unwrap_or(0),
                    })
                }
                _ => {}
            }
        }
        allowed
    }

    pub fn to_text(&self) -> String {
        let mut out = String::from("# Arsenal Share: allowed servers. Secret. Do not share this file.\n");
        for s in &self.servers {
            out.push_str(&format!(
                "MEMBER\t{}\t{}\t{}\t{}\n",
                s.name, s.key, s.last_seen, s.address
            ));
        }
        for c in &self.codes {
            out.push_str(&format!("CODE\t{}\t{}\t{}\n", c.code, c.expires, c.name));
        }
        out
    }

    pub fn load(folder: &Path) -> Allowed {
        fs::read_to_string(share_dir(folder).join(SERVERS_FILE))
            .map(|text| Allowed::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        replace_file(&share_dir(folder).join(SERVERS_FILE), &self.to_text())
    }

    /// Adds a one-time code for a server that is about to join. A server already on the
    /// list is refused. A second code for the same name replaces the first.
    pub fn add_code(&mut self, name: &str, now: u64) -> Result<String, String> {
        if !valid_name(name) {
            return Err("A server name may use letters, digits, dashes, and underscores".into());
        }
        if self.servers.iter().any(|s| s.name == name) {
            return Err(format!("{name} is already on the list"));
        }
        let code = random::join_code().map_err(|e| e.to_string())?;
        self.codes.retain(|c| c.name != name);
        self.codes.push(CodeEntry {
            code: code.clone(),
            name: name.to_string(),
            expires: now + CODE_LIFETIME,
        });
        Ok(code)
    }

    /// Every code that can still be used, in its plain form.
    pub fn waiting_codes(&self, now: u64) -> Vec<String> {
        self.codes
            .iter()
            .filter(|c| c.expires >= now)
            .map(|c| normalize_code(&c.code))
            .collect()
    }

    /// Uses a code once: the server is put on the list with its public key, under the name it
    /// gives itself. The name typed for the code on the master does not have to be the same.
    pub fn redeem(&mut self, code: &str, name: &str, key: &str, now: u64) -> Result<(), String> {
        let code = normalize_code(code);
        if !self.waiting_codes(now).contains(&code) {
            return Err("The join code expired. Create a new one on the master".into());
        }
        if self.servers.iter().any(|s| s.name == name && s.key != key) {
            return Err(format!("Another server is already named {name}. Change the name here"));
        }
        self.codes.retain(|c| normalize_code(&c.code) != code);
        self.servers.retain(|s| s.key != key);
        self.servers.push(ServerEntry {
            name: name.to_string(),
            key: key.to_string(),
            last_seen: now,
            address: String::new(),
        });
        Ok(())
    }

    /// Takes a server off the list, and any code waiting for it. Its key stops working at once.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.servers.len() + self.codes.len();
        self.servers.retain(|s| s.name != name);
        self.codes.retain(|c| c.name != name);
        before != self.servers.len() + self.codes.len()
    }

    pub fn by_key(&self, key: &str) -> Option<&ServerEntry> {
        self.servers.iter().find(|s| s.key == key)
    }

    pub fn touch(&mut self, key: &str, now: u64, address: &str) {
        if let Some(s) = self.servers.iter_mut().find(|s| s.key == key) {
            s.last_seen = now;
            s.address = address.to_string();
        }
    }

    /// The list for the Backup Master in one line, with the master itself in it.
    pub fn roster(&self, my_name: &str, my_key: &str) -> String {
        let mut parts = vec![format!("{my_name},{my_key}")];
        for s in &self.servers {
            parts.push(format!("{},{}", s.name, s.key));
        }
        parts.join(";")
    }

    /// Takes over the master's list, without this server itself.
    pub fn set_roster(&mut self, roster: &str, my_key: &str) {
        let old = std::mem::take(&mut self.servers);
        for part in roster.split(';') {
            let Some((name, key)) = part.split_once(',') else {
                continue;
            };
            if !valid_name(name) || key == my_key {
                continue;
            }
            let known = old.iter().find(|s| s.key == key);
            self.servers.push(ServerEntry {
                name: name.to_string(),
                key: key.to_string(),
                last_seen: known.map_or(0, |s| s.last_seen),
                address: known.map_or(String::new(), |s| s.address.clone()),
            });
        }
        self.codes.clear();
    }

    /// Drops codes that have expired.
    pub fn purge(&mut self, now: u64) {
        self.codes.retain(|c| c.expires >= now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_works_once_whatever_name_it_was_created_for() {
        let mut a = Allowed::default();
        let code = a.add_code("test-1", 1000).unwrap();
        assert!(a.redeem("AAAA-AAAA-AAAA", "Test-1", "k", 1001).is_err());
        a.redeem(&code.to_lowercase().replace('-', " "), "Test-1", "k", 1001).unwrap();
        assert!(a.redeem(&code, "Test-1", "k", 1002).is_err());
        assert_eq!(a.by_key("k").unwrap().name, "Test-1");
        assert!(a.codes.is_empty() && a.by_key("other").is_none());
        // Two servers cannot have the same name, and the code stays for another try.
        let code = a.add_code("other", 1003).unwrap();
        assert!(a.redeem(&code, "Test-1", "k2", 1004).unwrap_err().contains("already named"));
        a.redeem(&code, "Test-2", "k2", 1005).unwrap();
        assert_eq!(a.servers.len(), 2);
    }

    #[test]
    fn a_code_expires_after_ten_minutes() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 1000).unwrap();
        assert!(a.redeem(&code, "S2", "k", 1000 + CODE_LIFETIME + 1).is_err());
        a.purge(1000 + CODE_LIFETIME + 1);
        assert!(a.codes.is_empty());
    }

    #[test]
    fn a_removed_server_loses_its_key() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 0).unwrap();
        a.redeem(&code, "S2", "k", 1).unwrap();
        assert!(a.remove("S2"));
        assert!(a.by_key("k").is_none());
        assert!(!a.remove("S2"));
    }

    #[test]
    fn names_are_checked_and_duplicates_refused() {
        let mut a = Allowed::default();
        assert!(a.add_code("bad name", 0).is_err());
        assert!(a.add_code("", 0).is_err());
        let code = a.add_code("S2", 0).unwrap();
        a.redeem(&code, "S2", "k", 1).unwrap();
        assert!(a.add_code("S2", 2).is_err());
    }

    #[test]
    fn the_file_round_trips_and_old_entries_are_ignored() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 5).unwrap();
        a.redeem(&code, "S2", "k", 6).unwrap();
        a.touch("k", 7, "10.0.0.2");
        a.add_code("S3", 7).unwrap();
        assert_eq!(Allowed::parse(&a.to_text()), a);
        assert_eq!(Allowed::parse("SERVER\tS1\tsecret\t5\n"), Allowed::default());
    }

    #[test]
    fn the_backup_master_gets_the_list_with_the_master_and_without_itself() {
        let mut a = Allowed::default();
        for (name, key) in [("B", "kb"), ("C", "kc")] {
            let code = a.add_code(name, 0).unwrap();
            a.redeem(&code, name, key, 1).unwrap();
        }
        let mut b = Allowed::default();
        b.set_roster(&a.roster("M", "km"), "kb");
        let names: Vec<&str> = b.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["M", "C"]);
    }
}
