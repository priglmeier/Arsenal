//! The master's list of allowed servers and the one-time join codes waiting to be used.
//!
//! The file `Share/servers.txt` has one line per entry, fields separated by tabs:
//!
//! - `SERVER  name  key  last-seen`
//! - `CODE  code  expires  name`
//!
//! Only the master's service writes it. Arsenal reads it to show the list.
//! The keys are secrets, so the file stays in the Pesticide folder and is never logged.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::share_dir;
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
fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Compares two keys without stopping at the first difference.
fn same_key(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Allowed {
    pub fn parse(text: &str) -> Allowed {
        let mut allowed = Allowed::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["SERVER", name, key, seen] if valid_name(name) => {
                    allowed.servers.push(ServerEntry {
                        name: name.to_string(),
                        key: key.to_string(),
                        last_seen: seen.parse().unwrap_or(0),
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
            out.push_str(&format!("SERVER\t{}\t{}\t{}\n", s.name, s.key, s.last_seen));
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

    /// Writes the file through a temporary file and a rename.
    pub fn save(&self, folder: &Path) -> io::Result<()> {
        let dir = share_dir(folder);
        let target = dir.join(SERVERS_FILE);
        let temp = dir.join(format!("{SERVERS_FILE}.tmp"));
        fs::write(&temp, self.to_text())?;
        let mut last = None;
        for _ in 0..10 {
            match fs::rename(&temp, &target) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last = Some(err);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
        let _ = fs::remove_file(&temp);
        Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "rename failed")))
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

    /// Uses a code once. It must match the server's name and must not be expired.
    /// Returns the server's new key.
    pub fn redeem(&mut self, code: &str, name: &str, now: u64) -> Option<String> {
        let wanted = normalize_code(code);
        let index = self.codes.iter().position(|c| {
            normalize_code(&c.code) == wanted && c.name == name && c.expires >= now
        })?;
        let key = random::token().ok()?;
        self.codes.remove(index);
        self.servers.retain(|s| s.name != name);
        self.servers.push(ServerEntry {
            name: name.to_string(),
            key: key.clone(),
            last_seen: now,
        });
        Some(key)
    }

    /// Takes a server off the list, and any code waiting for it. Its key stops working at once.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.servers.len() + self.codes.len();
        self.servers.retain(|s| s.name != name);
        self.codes.retain(|c| c.name != name);
        before != self.servers.len() + self.codes.len()
    }

    pub fn verify(&self, name: &str, key: &str) -> bool {
        self.servers
            .iter()
            .any(|s| s.name == name && same_key(&s.key, key))
    }

    pub fn touch(&mut self, name: &str, now: u64) {
        if let Some(s) = self.servers.iter_mut().find(|s| s.name == name) {
            s.last_seen = now;
        }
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
    fn a_code_works_once_for_the_right_name() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 1000).unwrap();
        assert_eq!(a.redeem(&code, "S3", 1001), None);
        let key = a.redeem(&code.to_lowercase().replace('-', " "), "S2", 1001).unwrap();
        assert_eq!(key.len(), 64);
        assert_eq!(a.redeem(&code, "S2", 1002), None);
        assert!(a.verify("S2", &key));
        assert!(!a.verify("S2", "wrong"));
        assert!(!a.verify("S9", &key));
    }

    #[test]
    fn a_code_expires_after_ten_minutes() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 1000).unwrap();
        assert_eq!(a.redeem(&code, "S2", 1000 + CODE_LIFETIME + 1), None);
        a.purge(1000 + CODE_LIFETIME + 1);
        assert!(a.codes.is_empty());
    }

    #[test]
    fn a_removed_server_loses_its_key() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 0).unwrap();
        let key = a.redeem(&code, "S2", 1).unwrap();
        assert!(a.remove("S2"));
        assert!(!a.verify("S2", &key));
        assert!(!a.remove("S2"));
    }

    #[test]
    fn names_are_checked_and_duplicates_refused() {
        let mut a = Allowed::default();
        assert!(a.add_code("bad name", 0).is_err());
        assert!(a.add_code("", 0).is_err());
        let code = a.add_code("S2", 0).unwrap();
        a.redeem(&code, "S2", 1).unwrap();
        assert!(a.add_code("S2", 2).is_err());
    }

    #[test]
    fn the_file_round_trips() {
        let mut a = Allowed::default();
        let code = a.add_code("S2", 5).unwrap();
        a.redeem(&code, "S2", 6).unwrap();
        a.add_code("S3", 7).unwrap();
        assert_eq!(Allowed::parse(&a.to_text()), a);
    }
}
