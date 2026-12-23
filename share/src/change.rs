//! One Pesticide change, its one-line text form, and the rule for combining bans.
//!
//! This text form is only for the service's own files and for the network. The files that
//! Pesticide reads and writes have their own format, in `files.rs`.
//!
//! A change is one line with eight fields separated by tabs:
//! `id  time  type  player-id  player-name  admin  reason  length`
//!
//! - `id` is the server ID, a dash, and a rising number, such as `MSTP-1-42`.
//! - `time` is seconds since 1970 (UTC).
//! - `type` is upper case: `BAN`, `UNBAN`, `KICK`, and so on.
//! - A tab, new line, or backslash inside a field is written as `\t`, `\n`, or `\\`.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub server: String,
    pub number: u64,
    pub time: i64,
    pub kind: String,
    pub player_id: String,
    pub player_name: String,
    pub admin: String,
    pub reason: String,
    pub length: String,
}

impl Change {
    pub fn id(&self) -> String {
        format!("{}-{}", self.server, self.number)
    }

    /// Bans and un-bans are combined by "newest wins"; every other type is kept as it is.
    pub fn is_ban_state(&self) -> bool {
        self.kind == "BAN" || self.kind == "UNBAN"
    }

    pub fn to_line(&self) -> String {
        [
            self.id(),
            self.time.to_string(),
            self.kind.clone(),
            escape(&self.player_id),
            escape(&self.player_name),
            escape(&self.admin),
            escape(&self.reason),
            escape(&self.length),
        ]
        .join("\t")
    }

    /// Reads one line. Returns `None` for blank lines, comments (`#`), and damaged lines.
    pub fn parse(line: &str) -> Option<Change> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() || line.starts_with('#') {
            return None;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 8 {
            return None;
        }
        let (server, number) = fields[0].rsplit_once('-')?;
        if server.is_empty() {
            return None;
        }
        let kind = fields[2].trim().to_uppercase();
        if kind.is_empty() {
            return None;
        }
        Some(Change {
            server: server.to_string(),
            number: number.parse().ok()?,
            time: fields[1].trim().parse().ok()?,
            kind,
            player_id: unescape(fields[3]),
            player_name: unescape(fields[4]),
            admin: unescape(fields[5]),
            reason: unescape(fields[6]),
            length: unescape(fields[7]),
        })
    }

    /// Orders changes by time. At the same second a ban wins, as in Pesticide. After that the
    /// number and server decide, so every machine picks the same winner.
    fn age_key(&self) -> (i64, bool, u64, &str) {
        (self.time, self.kind == "BAN", self.number, &self.server)
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// For each player, keeps only the newest ban or un-ban. Other types are ignored here.
pub fn resolve_bans<'a>(changes: impl Iterator<Item = &'a Change>) -> Vec<Change> {
    let mut newest: BTreeMap<&str, &Change> = BTreeMap::new();
    for change in changes.filter(|c| c.is_ban_state()) {
        match newest.get(change.player_id.as_str()) {
            Some(existing) if existing.age_key() >= change.age_key() => {}
            _ => {
                newest.insert(change.player_id.as_str(), change);
            }
        }
    }
    newest.into_values().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(server: &str, number: u64, time: i64, kind: &str, player: &str) -> Change {
        Change {
            server: server.into(),
            number,
            time,
            kind: kind.into(),
            player_id: player.into(),
            player_name: "Name".into(),
            admin: "Admin".into(),
            reason: "Reason".into(),
            length: "0".into(),
        }
    }

    #[test]
    fn a_line_survives_a_round_trip_with_odd_characters() {
        let mut c = change("MSTP-1", 42, 1_700_000_000, "BAN", "abc-123");
        c.reason = "tab\there\nnew line and \\ slash".into();
        let line = c.to_line();
        assert!(!line.contains('\n'));
        assert_eq!(Change::parse(&line), Some(c));
    }

    #[test]
    fn the_server_id_may_contain_dashes() {
        let c = Change::parse("MSTP-1-42\t5\tban\tp\tn\ta\tr\t0").unwrap();
        assert_eq!(c.server, "MSTP-1");
        assert_eq!(c.number, 42);
        assert_eq!(c.kind, "BAN");
    }

    #[test]
    fn blank_comment_and_damaged_lines_are_skipped() {
        assert_eq!(Change::parse(""), None);
        assert_eq!(Change::parse("# header"), None);
        assert_eq!(Change::parse("not a change"), None);
        assert_eq!(Change::parse("A-x\t5\tBAN\tp\tn\ta\tr\t0"), None);
    }

    #[test]
    fn the_newest_ban_or_unban_wins() {
        let list = vec![
            change("A", 1, 200, "BAN", "p1"),
            change("B", 1, 300, "UNBAN", "p1"),
            change("A", 2, 100, "BAN", "p2"),
            change("A", 3, 150, "KICK", "p3"),
        ];
        let resolved = resolve_bans(list.iter());
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].kind, "UNBAN");
        assert_eq!(resolved[1].player_id, "p2");
    }

    #[test]
    fn a_tie_goes_the_same_way_on_every_machine() {
        let a = vec![change("A", 1, 100, "BAN", "p"), change("B", 1, 100, "UNBAN", "p")];
        let b = vec![change("B", 1, 100, "UNBAN", "p"), change("A", 1, 100, "BAN", "p")];
        assert_eq!(resolve_bans(a.iter()), resolve_bans(b.iter()));
        assert_eq!(resolve_bans(a.iter())[0].kind, "BAN");
    }
}
