//! The service: the same code for the master, the Backup Master, and the members. It runs in its
//! own threads inside Arsenal, and stops when Arsenal closes.
//!
//! Every server keeps a ledger with all changes it knows, its own included. Two servers that
//! connect first tell each other how far they are, then each sends what the other one lacks. So
//! nothing is lost while a server is offline, whichever server that is, and a master that comes
//! back from an old backup gets everything again. A check sum of the numbers from each server
//! shows changes that are missing in between.
//!
//! Members connect to the master. When it cannot be reached for about a minute, they connect to
//! the Backup Master, and go back as soon as the master answers. The Backup Master passes changes
//! on, but only the master changes the list of allowed servers.
//!
//! The Backup Master becomes the master only by a request from Arsenal (`PROMOTE`). See `group.rs`
//! for how the others learn about it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::allowed::{normalize_code, valid_name, Allowed};
use crate::backup;
use crate::change::Change;
use crate::clock::{self, Clock};
use crate::commands::{self, Command};
use crate::files::{append_line, inbox_text, read_outbox, share_dir, write_inbox};
use crate::group::{port_of, Group, Peer, Saved};
use crate::identity::Identity;
use crate::log::Log;
use crate::net::{Incoming, Pending, SecureConn, BAD_CODE, NO_CODE, TOO_MANY};
use crate::status::{self, now_seconds, Status, StatusInfo};

/// The role from the settings. It decides only until there is a group record.
#[derive(Clone, Debug)]
pub enum Role {
    /// Collects every change. `listen` is an address such as `0.0.0.0:7420`.
    Master { listen: String },
    /// Connects to the master at `master`, such as `192.168.1.10:7420`.
    Member { master: String },
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long the master is out of reach before a member uses the Backup Master.
    pub failover: Duration,
    /// How often a member on the Backup Master tries the master again.
    pub failback: Duration,
    /// A connection without a sign of life for this long is closed.
    pub silence: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            failover: Duration::from_secs(60),
            failback: Duration::from_secs(15),
            silence: Duration::from_secs(20),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub folder: PathBuf,
    pub server_id: String,
    pub role: Role,
    /// Member only: the one-time code from the master. Each code is used once.
    pub join_code: String,
    pub timing: Timing,
}

/// Every change this server knows, in the order it received them.
#[derive(Default)]
struct Ledger {
    entries: Vec<Change>,
    ids: HashSet<String>,
    /// Each server's highest number.
    highest: BTreeMap<String, u64>,
    /// Changes that came after a higher number from the same server.
    late: HashSet<String>,
    /// The latest time of all changes that Pesticide can use.
    newest_time: i64,
    file: Option<PathBuf>,
}

impl Ledger {
    fn open(path: PathBuf) -> Ledger {
        let mut ledger = Ledger::default();
        if let Ok(text) = fs::read_to_string(&path) {
            for change in text.lines().filter_map(|l| Change::parse(l.split_once('\t')?.1)) {
                ledger.remember(change);
            }
        }
        // The check sums cover these.
        ledger.late.clear();
        ledger.file = Some(path);
        ledger
    }

    fn remember(&mut self, change: Change) {
        if self.ids.insert(change.id()) {
            let highest = self.highest.entry(change.server.clone()).or_default();
            if change.number < *highest {
                self.late.insert(change.id());
            }
            *highest = (*highest).max(change.number);
            self.newest_time = self.newest_time.max(change.time);
            self.entries.push(change);
        }
    }

    /// Adds a change, unless it is already here. It is saved first. `sync` is for this server's
    /// own changes, because Pesticide deletes them after that.
    fn add(&mut self, change: Change, sync: bool) -> io::Result<bool> {
        if self.ids.contains(&change.id()) {
            return Ok(false);
        }
        if let Some(path) = &self.file {
            let line = format!("{}\t{}", self.entries.len() + 1, change.to_line());
            append_line(path, &line, sync)?;
        }
        self.remember(change);
        Ok(true)
    }

    fn highest_number_from(&self, server: &str) -> u64 {
        self.highest.get(server).copied().unwrap_or(0)
    }

    /// Adds what is missing, saved in one step. Returns how many were added.
    fn add_missing(&mut self, changes: Vec<Change>) -> io::Result<usize> {
        let mut new: Vec<Change> = Vec::new();
        let mut ids = HashSet::new();
        for change in changes {
            if !self.ids.contains(&change.id()) && ids.insert(change.id()) {
                new.push(change);
            }
        }
        if new.is_empty() {
            return Ok(0);
        }
        if let Some(path) = &self.file {
            let first = self.entries.len() + 1;
            let lines: Vec<String> = new
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{}\t{}", first + i, c.to_line()))
                .collect();
            append_line(path, &lines.join("\n"), true)?;
        }
        let count = new.len();
        new.into_iter().for_each(|c| self.remember(c));
        Ok(count)
    }

    /// For each server, a sum over the numbers up to `limit(server)`.
    fn sums(&self, limit: impl Fn(&str) -> u64) -> BTreeMap<String, u64> {
        let mut sums: BTreeMap<String, u64> = BTreeMap::new();
        for change in self.entries.iter().filter(|c| c.number <= limit(&c.server)) {
            let sum = sums.entry(change.server.clone()).or_default();
            *sum = sum.wrapping_add(scatter(change.number));
        }
        sums
    }
}

/// Spreads a number over all 64 bits, so that different sets have different sums.
fn scatter(number: u64) -> u64 {
    let mut x = number.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Remembers recent wrong join codes, so a guesser is slowed down.
#[derive(Default)]
struct FailLog(Mutex<Vec<Instant>>);

impl FailLog {
    const WINDOW: Duration = Duration::from_secs(60);
    const LIMIT: usize = 5;

    fn blocked(&self) -> bool {
        let mut list = lock(&self.0);
        list.retain(|t| t.elapsed() < Self::WINDOW);
        list.len() >= Self::LIMIT
    }

    fn add(&self) {
        lock(&self.0).push(Instant::now());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sync Now: how far each open connection is with comparing everything once more.
#[derive(Default)]
struct SyncState {
    is_asked: bool,
    /// Goes up with each Sync Now.
    round: u64,
    /// Set while a round is under way.
    started: Option<Instant>,
    note: String,
    open: Vec<OpenSession>,
    next_id: u64,
}

struct OpenSession {
    id: u64,
    name: String,
    /// The last round in which both sides had the same.
    done: u64,
    /// How many changes of the ledger the other side has confirmed or had.
    level: usize,
}

/// How long Sync Now waits for a connection and for the answers.
const SYNC_WITHIN: Duration = Duration::from_secs(12);

/// Everything the threads share. No thread holds two of the locks at the same time.
struct Node {
    config: Config,
    identity: Identity,
    ledger: Mutex<Ledger>,
    allowed: Mutex<Allowed>,
    saved: Mutex<Saved>,
    clock: Mutex<Clock>,
    /// How the last backup or restore went.
    backup_note: Mutex<String>,
    sync: Arc<Mutex<SyncState>>,
    fails: FailLog,
    log: Arc<Log>,
    stop: Arc<AtomicBool>,
    /// Set when this run is over, whatever the reason.
    ended: AtomicBool,
    /// The state and message of the connection to the master or Backup Master.
    link: Mutex<(String, String)>,
    /// How many servers are connected to this one.
    connected: AtomicUsize,
}

impl Node {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.ended.load(Ordering::Relaxed)
    }

    fn group(&self) -> Option<Group> {
        lock(&self.saved).group.clone()
    }

    fn change_saved(&self, change: impl FnOnce(&mut Saved)) {
        let mut saved = lock(&self.saved);
        let before = saved.clone();
        change(&mut saved);
        if *saved == before {
            return;
        }
        if let Err(err) = saved.save(&self.config.folder) {
            self.log.error_once(&format!("Could not save the group; Reason: {err}"));
        }
        let (old, new) = (before.group.unwrap_or_default(), saved.group.clone().unwrap_or_default());
        if new.master.name != old.master.name && !new.master.name.is_empty() {
            self.log.info(&format!("New master; Master: {}", new.master.name));
        }
        if new.backup != old.backup {
            match &new.backup {
                Some(b) => self.log.info(&format!(
                    "Backup Master chosen; Backup Master: {}; Address: {}",
                    b.name, b.address
                )),
                None => self.log.info("No Backup Master now"),
            }
        }
    }

    fn is_master(&self) -> bool {
        self.group().is_some_and(|g| g.master.key == self.identity.public)
    }

    fn is_backup(&self) -> bool {
        self.group().is_some_and(|g| g.is_backup(&self.identity.public))
    }

    /// Takes over a newer record from a server that is trusted to have it.
    fn adopt(&self, new: Group) {
        self.change_saved(|saved| {
            if saved.group.as_ref().is_some_and(|g| g.version() >= new.version()) {
                return;
            }
            // Nobody has to tell the master about itself.
            saved.old_masters.retain(|p| p.key != new.master.key);
            saved.group = Some(new);
        });
    }

    fn set_link(&self, state: &str, message: &str) {
        match state {
            "connected" => {}
            "joining" | "joined" => {
                let text = if state == "joining" {
                    format!("Joining; Server: {}; Master: {message}", self.config.server_id)
                } else {
                    "Joined the group".to_string()
                };
                if self.log.is_new(&text) {
                    self.log.info(&text);
                }
            }
            "disconnected" => self.log.warn_once(&format!("Not connected; Reason: {message}")),
            _ => self.log.warn_once(&format!("Not allowed; Reason: {message}")),
        }
        *lock(&self.link) = (state.to_string(), message.to_string());
    }

    /// Where this server listens, or `None` for a plain member.
    fn listen_address(&self) -> Option<String> {
        if let Role::Master { listen } = &self.config.role {
            return Some(listen.clone());
        }
        let group = self.group()?;
        let me = &self.identity.public;
        let own = if group.master.key == *me {
            Some(group.master)
        } else {
            group.backup.filter(|b| b.key == *me)
        };
        Some(format!("0.0.0.0:{}", port_of(&own?.address)?))
    }

    /// The addresses to try for the master: the group's, then the one in the settings.
    fn master_addresses(&self, group: &Group) -> Vec<String> {
        let mut list = vec![group.master.address.clone()];
        if let Role::Member { master } = &self.config.role {
            list.push(master.clone());
        }
        list.retain(|a| !a.trim().is_empty());
        list.dedup();
        list
    }

    /// Waits in small steps, so a stop is noticed quickly.
    fn pause(&self, time: Duration) {
        let started = Instant::now();
        while started.elapsed() < time && !self.stopping() {
            thread::sleep(Duration::from_millis(50));
        }
    }

    // ----- requests from Arsenal -----

    fn carry_out(&self, command: Command) {
        match command {
            Command::Promote => self.promote(),
            Command::Sync => lock(&self.sync).is_asked = true,
            // The list of allowed servers changes only on the master.
            _ if !self.is_master() => {}
            Command::Save => self.back_up_now(),
            Command::Restore(name) => self.restore(&name),
            Command::Add(name) => {
                // A refused name shows nowhere else, so Arsenal checks it first.
                if name != self.config.server_id {
                    // The code itself is a secret and never written here.
                    match lock(&self.allowed).add_code(&name, now_seconds()) {
                        Ok(_) => self.log.info(&format!("Join code created; Server: {name}")),
                        Err(err) => self
                            .log
                            .warn(&format!("Join code not created; Server: {name}; Reason: {err}")),
                    }
                }
            }
            Command::Remove(name) => {
                lock(&self.allowed).remove(&name);
                self.log.info(&format!("Removed from the list; Server: {name}"));
                self.change_saved(|saved| {
                    saved.old_masters.retain(|p| p.name != name);
                    if let Some(g) = &mut saved.group {
                        if g.backup.as_ref().is_some_and(|b| b.name == name) {
                            g.backup = None;
                            g.rev += 1;
                        }
                    }
                });
            }
            Command::Backup(name, address) => {
                if port_of(&address).is_none() {
                    return;
                }
                let key = {
                    let list = lock(&self.allowed);
                    let Some(entry) = list.servers.iter().find(|s| s.name == name) else {
                        return;
                    };
                    entry.key.clone()
                };
                self.change_saved(|saved| {
                    if let Some(g) = &mut saved.group {
                        g.backup = Some(Peer { name, key, address: address.trim().to_string() });
                        g.rev += 1;
                    }
                });
            }
            Command::NoBackup => self.change_saved(|saved| {
                if let Some(g) = &mut saved.group {
                    if g.backup.take().is_some() {
                        g.rev += 1;
                    }
                }
            }),
        }
    }

    /// The Backup Master becomes the master. The higher term makes the old one a member.
    fn promote(&self) {
        let Some(group) = self.group().filter(|g| g.is_backup(&self.identity.public)) else {
            return;
        };
        // Without the list of allowed servers it would turn everyone away.
        if lock(&self.allowed).by_key(&group.master.key).is_none() {
            self.log.warn("Not promoted; Reason: The list of allowed servers has not arrived yet");
            return;
        }
        self.log.info(&format!("Promoted to master; Old master: {}", group.master.name));
        let address = self.master_addresses(&group).into_iter().next().unwrap_or_default();
        self.change_saved(|saved| {
            saved.old_masters.retain(|p| p.key != group.master.key && p.key != self.identity.public);
            saved.old_masters.push(Peer { address, ..group.master });
            saved.group = Some(Group {
                term: group.term + 1,
                seat: group.rev,
                rev: 0,
                master: group.backup.unwrap_or_default(),
                backup: None,
            });
        });
    }

    // ----- Sync Now -----

    /// Starts a round. The files of Pesticide were read just before.
    fn start_sync(&self) {
        let mut sync = lock(&self.sync);
        if std::mem::take(&mut sync.is_asked) {
            sync.round += 1;
            sync.started = Some(Instant::now());
            sync.note = "Synchronizing...".to_string();
        }
    }

    /// How the round went, once every connected server has the same, or the time is over.
    fn sync_result(&self) -> Option<(bool, String)> {
        let count = lock(&self.ledger).entries.len();
        let (done, silent) = {
            let sync = lock(&self.sync);
            let started = sync.started?;
            // A server that has just connected again can have an old connection for a moment.
            let mut names: BTreeMap<String, bool> = BTreeMap::new();
            for s in &sync.open {
                *names.entry(s.name.clone()).or_default() |= s.done >= sync.round && s.level == count;
            }
            let is_done = !names.is_empty() && names.values().all(|done| *done);
            if !is_done && started.elapsed() < SYNC_WITHIN {
                return None;
            }
            let (done, silent): (Vec<_>, Vec<_>) = names.into_iter().partition(|(_, done)| *done);
            let only_names = |list: Vec<(String, bool)>| list.into_iter().map(|(n, _)| n).collect::<Vec<_>>();
            (only_names(done), only_names(silent))
        };
        let mut problems = Vec::new();
        if !silent.is_empty() {
            problems.push(format!("No answer: {}", silent.join(", ")));
        }
        if self.is_master() {
            let listed: Vec<String> = lock(&self.allowed).servers.iter().map(|s| s.name.clone()).collect();
            let missing: Vec<&str> = listed
                .iter()
                .filter(|n| !done.contains(n) && !silent.contains(n))
                .map(String::as_str)
                .collect();
            if listed.is_empty() {
                problems.push("No servers on the list".to_string());
            } else if !missing.is_empty() {
                problems.push(format!("Not connected: {}", missing.join(", ")));
            }
        } else if done.is_empty() && silent.is_empty() {
            problems.push("No connection to the master".to_string());
        }
        let time = chrono::Local::now().format("%I:%M:%S %p");
        let result = match done.is_empty() {
            true => "Not synchronized".to_string(),
            false => format!("Synchronized; With: {}; Time: {time}", done.join(", ")),
        };
        problems.insert(0, result);
        Some((problems.len() > 1, problems.join("; ")))
    }

    fn finish_sync(&self, (is_problem, text): (bool, String)) {
        if is_problem {
            self.log.warn(&format!("Sync Now; {text}"));
        } else {
            self.log.info(&format!("Sync Now; {text}"));
        }
        let mut sync = lock(&self.sync);
        sync.started = None;
        sync.note = format!("{}{text}", if is_problem { "!" } else { "" });
    }

    // ----- the group's time -----

    fn change_clock(&self, change: impl FnOnce(&mut Clock) -> io::Result<bool>) {
        let (result, offset) = {
            let mut clock = lock(&self.clock);
            (change(&mut clock), clock.offset())
        };
        match result {
            Ok(false) => {}
            Ok(true) if offset == 0 => self.log.info("This server's clock is the same as the group's"),
            Ok(true) => self.log.warn(&format!(
                "Clock difference, corrected; This server's clock: {} the group's time",
                clock::describe(offset)
            )),
            Err(err) => self.log.error_once(&format!("Could not save the clock difference; Reason: {err}")),
        }
    }

    fn group_time(&self) -> i64 {
        now_seconds() as i64 + lock(&self.clock).offset()
    }

    /// Only a server that knows the group's time may tell others.
    fn send_time(&self, conn: &mut SecureConn) -> io::Result<()> {
        if self.is_master() || lock(&self.clock).is_known() {
            conn.send(&format!("CLOCK\t{}", self.group_time()))?;
        }
        Ok(())
    }

    // ----- backups -----

    fn note(&self, problem: bool, text: &str) {
        if problem {
            self.log.error_once(text);
        } else {
            self.log.info(text);
        }
        *lock(&self.backup_note) = format!("{}{text}", if problem { "!" } else { "" });
    }

    /// Saves all changes. `Ok(false)` when there are none yet.
    fn back_up(&self) -> io::Result<bool> {
        let changes = lock(&self.ledger).entries.clone();
        if changes.is_empty() {
            return Ok(false);
        }
        let name = backup::create(&self.config.folder, &changes)?;
        self.note(false, &format!("Backup created; Changes: {}", changes.len()));
        self.log.info(&format!("Backup file; Name: {name}"));
        Ok(true)
    }

    fn back_up_now(&self) {
        match self.back_up() {
            Ok(true) => {}
            Ok(false) => self.note(false, "Nothing to back up yet"),
            Err(err) => self.note(true, &format!("Backup failed; Reason: {err}")),
        }
    }

    /// The master creates one backup a day.
    fn back_up_daily(&self) {
        if !self.is_master() {
            return;
        }
        let today = chrono::Local::now().date_naive();
        if backup::list(&self.config.folder).iter().any(|b| b.time.date() == today) {
            return;
        }
        if let Err(err) = self.back_up() {
            self.note(true, &format!("Backup failed; Reason: {err}"));
        }
    }

    /// Adds the changes of a backup that are missing here. Nothing is replaced or deleted, so the
    /// newest change of each player still wins, and a removed ban stays removed.
    fn restore(&self, name: &str) {
        let result = backup::read(&self.config.folder, name).and_then(|changes| {
            // What is here now can be brought back too.
            self.back_up()?;
            let added = lock(&self.ledger).add_missing(changes)?;
            self.own_changes_too()?;
            Ok(added)
        });
        match result {
            Ok(0) => self.note(false, "Restored; Nothing was missing"),
            Ok(added) => self.note(false, &format!("Restored; Changes added: {added}")),
            Err(err) => self.note(true, &format!("Restore failed; Reason: {err}")),
        }
    }

    fn own_marker(&self) -> PathBuf {
        share_dir(&self.config.folder).join("own_changes_too")
    }

    /// From now on Pesticide gets this server's own changes back as well, because its own files
    /// may have been lost. It ignores the ones it still has.
    fn own_changes_too(&self) -> io::Result<()> {
        match self.own_marker().exists() {
            true => Ok(()),
            false => fs::write(self.own_marker(), ""),
        }
    }

    // ----- this server's own files -----

    /// New changes from Pesticide go into the ledger, and the ledger goes into the inbox.
    fn exchange_files(&self, last_inbox: &mut String) {
        let me = &self.config.server_id;
        // Without the group's time a change could get a wrong date. Pesticide keeps it until then.
        let is_ready = self.is_master() || lock(&self.clock).is_known();
        let changes = if is_ready { read_outbox(&self.config.folder, me) } else { Vec::new() };
        let offset = lock(&self.clock).offset();
        let own = (!self.own_marker().exists()).then_some(me.as_str());
        let mut new = Vec::new();
        let text = {
            let mut ledger = lock(&self.ledger);
            let known = ledger.highest_number_from(me);
            for mut change in changes {
                change.time += offset;
                // A change that could not be saved is tried again, and so are the ones after it.
                if change.number <= known {
                    continue;
                }
                match ledger.add(change.clone(), true) {
                    Ok(true) => new.push(change),
                    Ok(false) => {}
                    Err(err) => {
                        self.log.error_once(&format!("Could not save a change; Reason: {err}"));
                        break;
                    }
                }
            }
            inbox_text(ledger.highest_number_from(me), ledger.entries.iter(), own, offset)
        };
        let newest = lock(&self.ledger).newest_time;
        if is_ready {
            self.change_clock(|clock| clock.follow(newest, now_seconds() as i64));
        }
        self.log.changes("New on this server", &new);
        if text == *last_inbox {
            return;
        }
        match write_inbox(&self.config.folder, &text) {
            Ok(()) => {
                // Only the first line says what was received from Pesticide.
                let bans = |t: &str| t.split_once('\n').map(|(_, rest)| rest.to_string());
                if !last_inbox.is_empty() && bans(&text) != bans(last_inbox) {
                    let count = text.lines().count() - 1;
                    self.log.info(&format!("Given to Pesticide; Players in the file: {count}"));
                }
                *last_inbox = text;
            }
            Err(err) => {
                self.log.error_once(&format!("Could not write the inbox file; Reason: {err}"))
            }
        }
    }

    fn status(&self, problem: &str) -> StatusInfo {
        let group = self.group().unwrap_or_default();
        let count = lock(&self.ledger).entries.len();
        let connected = self.connected.load(Ordering::Relaxed);
        let (state, message) = lock(&self.link).clone();
        let mut info = StatusInfo {
            server: self.config.server_id.clone(),
            master: group.master.name.clone(),
            ..StatusInfo::default()
        };
        if group.master.key == self.identity.public {
            info.role = "master".into();
            info.state = "listening".into();
            info.message = format!("{count} changes stored, servers connected: {connected}");
            for old in &lock(&self.saved).old_masters {
                info.message.push_str(&format!(". {} does not know the new master yet", old.name));
            }
        } else {
            let is_backup = group.is_backup(&self.identity.public);
            info.role = if is_backup { "backup" } else { "member" }.into();
            info.state = state;
            info.message = message;
            if info.message.is_empty() {
                info.message = format!("{count} changes stored");
            }
            if is_backup && connected > 0 {
                info.message.push_str(&format!(", servers connected: {connected}"));
            }
        }
        if !problem.is_empty() {
            info.message = problem.to_string();
        }
        info.saved = lock(&self.backup_note).clone();
        info.synced = lock(&self.sync).note.clone();
        if let Some(b) = group.backup {
            info.backup = b.name;
            info.backup_address = b.address;
        }
        info
    }
}

/// Runs until `stop` is set, and starts again after an error. Arsenal calls this in a thread.
pub fn keep_running(config: Config, stop: Arc<AtomicBool>) {
    let log = Arc::new(Log::new(&config.folder));
    let wait = |time: Duration| {
        let started = Instant::now();
        while started.elapsed() < time && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    };
    if let Err(err) = take_over(&config.folder, &wait) {
        log.warn(&err);
    }
    while !stop.load(Ordering::Relaxed) {
        let (config, flag, log) = (config.clone(), Arc::clone(&stop), Arc::clone(&log));
        let again = Arc::clone(&log);
        let result = thread::spawn(move || run_with(config, flag, None, log))
            .join()
            .unwrap_or_else(|_| Err("Sharing stopped because of a fault in the program".into()));
        match result {
            Ok(()) => return,
            Err(err) => again.error_once(&format!("Sharing cannot run; Reason: {err}")),
        }
        wait(Duration::from_secs(10));
    }
}

/// Stops the separate program from before, if it still runs. After a crash of Arsenal its status
/// looks alive for a few seconds, so this waits for that too.
fn take_over(folder: &Path, wait: &dyn Fn(Duration)) -> Result<(), String> {
    let elsewhere = || StatusInfo::read(folder).filter(StatusInfo::is_elsewhere);
    let Some(info) = elsewhere() else {
        return Ok(());
    };
    if !info.in_arsenal {
        let _ = status::request_stop(folder);
    }
    for _ in 0..20 {
        if elsewhere().is_none() {
            break;
        }
        wait(Duration::from_millis(500));
    }
    let _ = fs::remove_file(share_dir(folder).join(status::STOP_FILE));
    match elsewhere() {
        None => Ok(()),
        Some(_) if info.in_arsenal => Err("Another Arsenal is sharing this folder".into()),
        Some(_) => Err("The old arsenal-share program did not stop".into()),
    }
}

/// Runs until `stop` is set or a stop file appears. `bound` receives the address the service
/// listens on, which is useful when the port is 0.
pub fn run(
    config: Config,
    stop: Arc<AtomicBool>,
    bound: Option<Sender<SocketAddr>>,
) -> Result<(), String> {
    let log = Arc::new(Log::new(&config.folder));
    run_with(config, stop, bound, log)
}

fn run_with(
    config: Config,
    stop: Arc<AtomicBool>,
    bound: Option<Sender<SocketAddr>>,
    log: Arc<Log>,
) -> Result<(), String> {
    if !config.folder.is_dir() {
        return Err(format!(
            "The Pesticide folder does not exist: {}",
            config.folder.display()
        ));
    }
    let share = share_dir(&config.folder);
    fs::create_dir_all(&share).map_err(|e| format!("Could not create {}: {e}", share.display()))?;

    if let Some(info) = StatusInfo::read(&config.folder) {
        if info.is_elsewhere() {
            return Err(format!("Another program shares this folder (process {})", info.pid));
        }
    }

    let status = Status::new(&config.folder);
    let server = config.server_id.clone();
    let end = |state: &str, message: &str| {
        status.write(&StatusInfo {
            state: state.into(),
            server: server.clone(),
            message: message.into(),
            ..StatusInfo::default()
        });
    };
    let role = match &config.role {
        Role::Master { listen } => format!("Role: Master; Listen On: {listen}"),
        Role::Member { master } => format!("Role: Member; Master Address: {master}"),
    };
    log.info(&format!(
        "Sharing started; Server: {server}; {role}; Folder: {}",
        config.folder.display()
    ));
    let result = run_node(config, &stop, &status, bound, &log);
    match &result {
        Ok(()) => {
            log.info("Sharing stopped");
            end("stopped", "");
        }
        Err(err) => end("error", err),
    }
    result
}

fn run_node(
    config: Config,
    stop: &Arc<AtomicBool>,
    status: &Status,
    bound: Option<Sender<SocketAddr>>,
    log: &Arc<Log>,
) -> Result<(), String> {
    let folder = config.folder.clone();
    let share = share_dir(&folder);
    let identity = Identity::load_or_create(&folder)
        .map_err(|e| format!("Could not read or create this server's key: {e}"))?;
    let node = Arc::new(Node {
        ledger: Mutex::new(open_ledger(&share)),
        allowed: Mutex::new(Allowed::load(&folder)),
        saved: Mutex::new(Saved::load(&folder)),
        clock: Mutex::new(Clock::load(&folder)),
        backup_note: Mutex::new(String::new()),
        sync: Arc::default(),
        fails: FailLog::default(),
        log: Arc::clone(log),
        stop: Arc::clone(stop),
        ended: AtomicBool::new(false),
        link: Mutex::new(("starting".into(), String::new())),
        connected: AtomicUsize::new(0),
        identity,
        config,
    });
    // The key file from before the encryption.
    let _ = fs::remove_file(share.join("member.key"));
    start_group(&node);

    let client = Arc::clone(&node);
    let client = thread::spawn(move || client_loop(&client));
    let teller = Arc::clone(&node);
    let teller = thread::spawn(move || {
        while !teller.stopping() {
            let old_masters = lock(&teller.saved).old_masters.clone();
            for old in old_masters {
                tell_old_master(&teller, &old);
            }
            teller.pause(Duration::from_secs(3));
        }
    });

    let result = main_loop(&node, status, bound);
    node.ended.store(true, Ordering::Relaxed);
    let _ = client.join();
    let _ = teller.join();
    result
}

/// The ledger, with what a member kept in a file of its own for a short time.
fn open_ledger(share: &Path) -> Ledger {
    let mut ledger = Ledger::open(share.join("ledger.txt"));
    let own = share.join("own.txt");
    if let Ok(text) = fs::read_to_string(&own) {
        if text.lines().filter_map(Change::parse).all(|c| ledger.add(c, true).is_ok()) {
            let _ = fs::remove_file(own);
        }
    }
    ledger
}

/// A master from the settings starts a group of its own when there is none.
fn start_group(node: &Node) {
    if matches!(node.config.role, Role::Master { .. }) {
        node.change_saved(|saved| {
            if saved.group.is_none() {
                saved.group = Some(Group::new(&node.config.server_id, &node.identity.public));
            }
        });
    }
}

/// How long the servers on the list have to connect after the listening has started.
const EXPECTED_WITHIN: Duration = Duration::from_secs(60);

/// Names each server on the list that has not connected since the listening started. It is
/// switched off, or something between the two computers blocks the port.
fn report_missing(node: &Node, port: &str, started: u64) {
    if !node.is_master() {
        return;
    }
    let servers = lock(&node.allowed).servers.clone();
    for s in servers.iter().filter(|s| s.last_seen < started) {
        node.log.warn(&format!(
            "Not connected since the start; Server: {}; Last address: {}; Check: Is it running, and does the firewall on this computer allow TCP port {port}",
            s.name, s.address
        ));
    }
}

/// Files, requests, the listener, and the status.
fn main_loop(
    node: &Arc<Node>,
    status: &Status,
    mut bound: Option<Sender<SocketAddr>>,
) -> Result<(), String> {
    let mut listener: Option<(String, TcpListener)> = None;
    let mut last_bind: Option<Instant> = None;
    let mut problem = String::new();
    let mut last_inbox = String::new();
    let mut last_list = lock(&node.allowed).to_text();
    let mut last_status: Option<(Instant, StatusInfo)> = None;
    let mut last_backup: Option<Instant> = None;
    // When the listening started, until the missing servers are reported.
    let mut listening: Option<(Instant, u64)> = None;

    loop {
        if node.stopping() || status.stop_requested() {
            return Ok(());
        }
        for command in commands::take(&node.config.folder) {
            node.carry_out(command);
        }

        let wanted = node.listen_address();
        if listener.as_ref().map(|(address, _)| address) != wanted.as_ref()
            && last_bind.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
        {
            listener = None;
            problem.clear();
            last_bind = None;
            if let Some(address) = wanted {
                let opened = TcpListener::bind(&address)
                    .and_then(|l| l.set_nonblocking(true).map(|()| l));
                match opened {
                    Ok(open) => {
                        if let (Some(tx), Ok(at)) = (bound.take(), open.local_addr()) {
                            let _ = tx.send(at);
                        }
                        node.log.info(&format!("Listening for other servers; Address: {address}"));
                        listener = Some((address, open));
                        listening = Some((Instant::now(), now_seconds()));
                    }
                    Err(err) => {
                        problem = format!("Could not listen on {address}: {err}");
                        // Without its address a master from the settings is of no use.
                        if last_status.is_none() && node.is_master() {
                            return Err(problem);
                        }
                        node.log.error_once(&problem);
                        last_bind = Some(Instant::now());
                    }
                }
            }
        }
        if let Some((_, open)) = &listener {
            while let Ok((stream, _)) = open.accept() {
                let node = Arc::clone(node);
                thread::spawn(move || {
                    let _ = serve(&node, stream);
                });
            }
        }

        {
            let mut list = lock(&node.allowed);
            list.purge(now_seconds());
            let text = list.to_text();
            if text != last_list && list.save(&node.config.folder).is_ok() {
                last_list = text;
            }
        }

        if let (Some((at, seconds)), Some((address, _))) = (listening, &listener) {
            if at.elapsed() >= node.config.timing.failover.max(EXPECTED_WITHIN) {
                report_missing(node, address.rsplit(':').next().unwrap_or(""), seconds);
                listening = None;
            }
        }
        let synced = node.sync_result();
        node.exchange_files(&mut last_inbox);
        // What came in is in Pesticide's file now.
        if let Some(result) = synced {
            node.finish_sync(result);
        }
        node.start_sync();
        if last_backup.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
            node.back_up_daily();
            last_backup = Some(Instant::now());
        }

        let info = node.status(&problem);
        if last_status
            .as_ref()
            .is_none_or(|(at, old)| *old != info || at.elapsed() >= Duration::from_secs(2))
        {
            status.write(&info);
            last_status = Some((Instant::now(), info));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

// ----- both sides of a connection -----

/// How many changes are sent before reading again, so both sides never wait for each other.
const BATCH: usize = 200;
const READ_LINES: usize = 500;
const MAX_OPENING: usize = 10_000;
/// How often a connected server gets the group's time.
const TIME_EVERY: Duration = Duration::from_secs(60);

/// The changes that were here when the sending began, and what the other side had of them.
struct Start {
    count: usize,
    has: HashMap<String, u64>,
    /// Servers of which the other side lacks something below its highest number.
    gaps: HashSet<String>,
}

impl Start {
    fn lacks(&self, change: &Change) -> bool {
        change.number > self.has.get(&change.server).copied().unwrap_or(0)
            || self.gaps.contains(&change.server)
    }
}

/// What the other side has, and how far this side is in its ledger.
struct Exchange {
    log: Arc<Log>,
    peer: String,
    has: HashMap<String, u64>,
    next: usize,
    /// For each server, the highest number and the check sum of the other side.
    sums: HashMap<String, (u64, u64)>,
    /// How things were when the sending began.
    start: Option<Start>,
    /// What came from the other side is not sent back.
    theirs: HashSet<String>,
    /// Sent, but the other side has not said yet that it saved them.
    sent: Vec<Change>,
    /// Received and saved since the last answer.
    received: Vec<Change>,
    /// What to answer: the highest number from each server.
    saved: BTreeMap<String, u64>,
    /// Both sides had the same changes once since they connected.
    is_even: bool,
    sync: Arc<Mutex<SyncState>>,
    /// This connection in the list of open ones, from the first sending on.
    id: Option<u64>,
    /// The last round of Sync Now that was started here.
    round: u64,
    /// Asked the other side what it has, and it has not answered yet.
    is_waiting: bool,
    /// The other side asked what this one has.
    is_asked: bool,
    /// How often both sides were compared again because something was missing.
    repeats: u32,
}

impl Exchange {
    fn new(node: &Node, peer: &str) -> Self {
        Self {
            log: Arc::clone(&node.log),
            peer: peer.to_string(),
            has: HashMap::new(),
            next: 0,
            sums: HashMap::new(),
            start: None,
            theirs: HashSet::new(),
            sent: Vec::new(),
            received: Vec::new(),
            saved: BTreeMap::new(),
            is_even: false,
            sync: Arc::clone(&node.sync),
            id: None,
            round: 0,
            is_waiting: false,
            is_asked: false,
            repeats: 0,
        }
    }

    /// The opening lines: who is the master, the group's time, and what this side has.
    fn open(node: &Node, conn: &mut SecureConn) -> io::Result<()> {
        if let Some(group) = node.group() {
            conn.send(&format!("GROUP\t{}", group.to_line()))?;
        }
        node.send_time(conn)?;
        Self::send_summary(node, conn)?;
        conn.send("READY")
    }

    /// What this side has.
    fn send_summary(node: &Node, conn: &mut SecureConn) -> io::Result<()> {
        let (have, sums) = {
            let ledger = lock(&node.ledger);
            (ledger.highest.clone(), ledger.sums(|_| u64::MAX))
        };
        for (server, number) in have {
            conn.send(&format!("HAVE\t{server}\t{number}"))?;
            let sum = sums.get(&server).copied().unwrap_or(0);
            conn.send(&format!("SUM\t{server}\t{number}\t{sum}"))?;
        }
        Ok(())
    }

    /// Compares everything again. An older Arsenal ignores the question.
    fn ask(&mut self, node: &Node, conn: &mut SecureConn) -> io::Result<()> {
        Self::send_summary(node, conn)?;
        conn.send("CHECK")?;
        self.is_even = false;
        self.is_waiting = true;
        Ok(())
    }

    /// Goes through all changes again, with what the other side has just said it has.
    fn begin_again(&mut self) {
        self.start = None;
        self.next = 0;
    }

    /// The current round of Sync Now. The first call puts this connection on the list.
    fn join_round(&mut self) -> u64 {
        let mut sync = lock(&self.sync);
        if self.id.is_none() {
            sync.next_id += 1;
            let id = sync.next_id;
            sync.open.push(OpenSession { id, name: self.peer.clone(), done: 0, level: 0 });
            self.id = Some(id);
            // The opening lines have just compared everything.
            self.round = sync.round;
        }
        sync.round
    }

    fn report_level(&self) {
        let mut sync = lock(&self.sync);
        if let Some(s) = sync.open.iter_mut().find(|s| Some(s.id) == self.id) {
            s.level = self.next;
            if self.is_even {
                s.done = self.round;
            }
        }
    }

    fn take_have(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("SUM\t") {
            if let [server, number, sum] = rest.split('\t').collect::<Vec<_>>()[..] {
                if let (Ok(number), Ok(sum)) = (number.parse(), sum.parse()) {
                    self.sums.insert(server.to_string(), (number, sum));
                }
            }
            return;
        }
        let have = line.strip_prefix("HAVE\t").and_then(|r| r.split_once('\t'));
        if let Some((server, number)) = have {
            let number = number.parse().unwrap_or(0);
            let has = self.has.entry(server.to_string()).or_default();
            *has = (*has).max(number);
            let (done, open) = std::mem::take(&mut self.sent)
                .into_iter()
                .partition(|c: &Change| c.server == server && c.number <= number);
            self.sent = open;
            self.log.changes(&format!("Sent to {}", self.peer), &done);
        }
    }

    /// Takes a `HAVE`, `SUM`, `CHECK`, `CHECKED`, or `CHANGE` line. Other lines are ignored.
    fn take(&mut self, node: &Node, line: &str) -> io::Result<()> {
        match line {
            "CHECK" => self.is_asked = true,
            "CHECKED" => {
                self.is_waiting = false;
                self.begin_again();
            }
            _ => {}
        }
        self.take_have(line);
        if let Some(change) = line.strip_prefix("CHANGE\t").and_then(Change::parse) {
            let number = self.has.entry(change.server.clone()).or_default();
            *number = (*number).max(change.number);
            let saved = self.saved.entry(change.server.clone()).or_default();
            *saved = (*saved).max(change.number);
            let is_new = lock(&node.ledger).add(change.clone(), false).map_err(|err| {
                io::Error::new(err.kind(), format!("Could not save a change: {err}"))
            })?;
            if is_new {
                self.theirs.insert(change.id());
                if change.server == node.config.server_id {
                    // Only a server that lost its files gets its own changes from another one.
                    node.own_changes_too()?;
                }
                self.received.push(change);
            }
        }
        Ok(())
    }

    /// Tells the other side what was saved, and what this side has when it was asked.
    fn answer(&mut self, node: &Node, conn: &mut SecureConn) -> io::Result<()> {
        let received = std::mem::take(&mut self.received);
        self.log.changes(&format!("Received from {}", self.peer), &received);
        for (server, number) in std::mem::take(&mut self.saved) {
            conn.send(&format!("HAVE\t{server}\t{number}"))?;
        }
        if std::mem::take(&mut self.is_asked) {
            Self::send_summary(node, conn)?;
            conn.send("CHECKED")?;
            self.begin_again();
        }
        Ok(())
    }

    /// Sends what the other side lacks.
    fn send_news(&mut self, node: &Node, conn: &mut SecureConn) -> io::Result<()> {
        let round = self.join_round();
        if self.round != round {
            self.round = round;
            self.repeats = 0;
            self.ask(node, conn)?;
        }
        let mut news = Vec::new();
        {
            let ledger = lock(&node.ledger);
            let has = &self.has;
            let start = self.start.get_or_insert_with(|| {
                let sums = &self.sums;
                let mine = ledger.sums(|server| sums.get(server).map_or(0, |(number, _)| *number));
                let differs = |(server, sum): &(String, u64)| sums.get(server).is_some_and(|(_, s)| s != sum);
                let gaps = mine.into_iter().filter(differs).map(|(server, _)| server).collect();
                Start { count: ledger.entries.len(), has: has.clone(), gaps }
            });
            while self.next < ledger.entries.len() && news.len() < BATCH {
                let change = &ledger.entries[self.next];
                let has = self.has.entry(change.server.clone()).or_default();
                let is_missing = match self.next < start.count {
                    true => start.lacks(change),
                    false => change.number > *has || ledger.late.contains(&change.id()),
                };
                if is_missing && !self.theirs.contains(&change.id()) {
                    *has = (*has).max(change.number);
                    news.push(change.clone());
                }
                self.next += 1;
            }
        }
        for change in news {
            let line = format!("CHANGE\t{}", change.to_line());
            self.sent.push(change);
            conn.send(&line)?;
        }
        if !self.is_even && !self.is_waiting && self.sent.is_empty() {
            let (count, has_all) = {
                let ledger = lock(&node.ledger);
                let has = |(server, number): (&String, &u64)| ledger.highest_number_from(server) >= *number;
                (ledger.entries.len(), self.has.iter().all(has))
            };
            if self.next == count && has_all {
                let had_gaps = self.start.as_ref().is_some_and(|s| !s.gaps.is_empty());
                if had_gaps && self.repeats < 3 {
                    // Both sides have filled the gaps by now. This shows whether nothing is left.
                    self.repeats += 1;
                    self.ask(node, conn)?;
                } else {
                    self.is_even = true;
                    self.log.info(&format!("Up to date; Server: {}; Changes stored: {count}", self.peer));
                }
            }
        }
        if self.sent.is_empty() {
            self.report_level();
        }
        Ok(())
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        lock(&self.sync).open.retain(|s| Some(s.id) != self.id);
        if !self.sent.is_empty() {
            self.log.warn(&format!(
                "Not confirmed, so sent again later; Server: {}; Changes: {}",
                self.peer,
                self.sent.len()
            ));
        }
    }
}

// ----- the side that listens -----

fn serve(node: &Node, stream: TcpStream) -> io::Result<()> {
    let address = stream.peer_addr().map_or(String::new(), |a| a.ip().to_string());
    let refused = |err: &io::Error| {
        // A connection that is only opened and closed again is a test whether this server is there.
        if err.kind() != io::ErrorKind::UnexpectedEof {
            node.log.warn_once(&format!("Connection refused; Address: {address}; Reason: {err}"));
        }
    };
    // This line shows that the network and the firewall let the other computer through.
    let text = format!("Reached by another computer; Address: {address}");
    if node.log.is_new(&text) {
        node.log.info(&text);
    }
    match Incoming::read(stream).inspect_err(refused)? {
        Incoming::Join(pending) => serve_join(node, pending),
        Incoming::Session(pending) => {
            let conn = pending.accept_session(&node.identity).inspect_err(refused)?;
            serve_session(node, conn)
        }
    }
}

fn serve_join(node: &Node, pending: Pending) -> io::Result<()> {
    let name = pending.name().to_string();
    let address = pending.address();
    let refused = |why: &str| {
        // The name comes from outside, so it is written only when it could be a real one.
        let name = if valid_name(&name) { name.as_str() } else { "(not a valid name)" };
        node.log
            .warn(&format!("Join refused; Server: {name}; Address: {address}; Reason: {why}"));
    };
    if !node.is_master() {
        return pending.refuse("This server is not the master");
    }
    if node.fails.blocked() {
        node.log.warn_once(&format!("Too many wrong join codes; Address: {address}"));
        return pending.refuse(TOO_MANY);
    }
    if !valid_name(&name) {
        refused("Its name is not valid");
        return pending.refuse("This server's name is not valid");
    }
    let codes = lock(&node.allowed).waiting_codes(now_seconds());
    if codes.is_empty() {
        refused(NO_CODE);
        return pending.refuse(NO_CODE);
    }
    let (mut conn, code) = pending.accept_join(&node.identity, &codes).inspect_err(|err| {
        if err.kind() == io::ErrorKind::PermissionDenied {
            node.fails.add();
            refused(BAD_CODE);
        }
    })?;
    let joined = if name == node.config.server_id {
        Err(format!("The master is already named {name}. Change the name here"))
    } else {
        let mut list = lock(&node.allowed);
        list.redeem(&code, &name, &conn.peer, now_seconds()).and_then(|()| {
            list.save(&node.config.folder)
                .map_err(|err| format!("The master could not save its list: {err}"))
        })
    };
    match (joined, node.group()) {
        (Ok(()), Some(group)) => {
            node.log.info(&format!("Joined; Server: {name}; Address: {address}"));
            conn.send(&format!("JOINED\t{}", group.to_line()))?
        }
        (Err(why), _) => {
            refused(&why);
            conn.send(&format!("DENIED\t{why}"))?
        }
        (Ok(()), None) => conn.send("DENIED\tThis server is not the master")?,
    }
    conn.finish();
    Ok(())
}

/// One server's connection to this one, the master or the Backup Master.
fn serve_session(node: &Node, mut conn: SecureConn) -> io::Result<()> {
    let peer = conn.peer.clone();
    let entry = lock(&node.allowed).by_key(&peer).cloned();
    let name = entry.as_ref().map_or(String::new(), |e| e.name.clone());
    let mut exchange = Exchange::new(node, &name);
    let mut offered = None;
    for count in 0.. {
        let line = conn.wait()?;
        if line == "READY" {
            break;
        }
        if count > MAX_OPENING {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Too many opening lines"));
        }
        // Changes count only after the list was checked.
        if let Some(record) = line.strip_prefix("GROUP\t") {
            offered = Group::parse(record);
        }
        exchange.take_have(&line);
    }
    if entry.is_none() {
        node.log.warn_once(&format!(
            "Connection refused; Address: {}; Reason: This server is not on the list",
            conn.address()
        ));
        conn.send("DENIED\tThis server is not on the list")?;
        conn.finish();
        return Ok(());
    }
    if let Some(new) = offered {
        judge(node, &peer, new);
    }

    let is_serving = || node.is_master() || node.is_backup();
    let mut sent_group = node.group();
    if !is_serving() {
        return send_away(node, conn);
    }
    Exchange::open(node, &mut conn)?;
    node.log.info(&format!("Connected; Server: {name}; Address: {}", conn.address()));
    let result = stay_connected(node, conn, &peer, exchange, &mut sent_group);
    if !node.stopping() {
        match &result {
            Ok(()) => node.log.info(&format!("Disconnected; Server: {name}")),
            Err(err) => node.log.warn(&format!("Disconnected; Server: {name}; Reason: {err}")),
        }
    }
    result
}

fn stay_connected(
    node: &Node,
    mut conn: SecureConn,
    peer: &str,
    mut exchange: Exchange,
    sent_group: &mut Option<Group>,
) -> io::Result<()> {
    let is_serving = || node.is_master() || node.is_backup();
    let _online = Online::new(&node.connected);
    let mut sent_roster = String::new();
    let mut last_check: Option<Instant> = None;
    let mut last_time = Instant::now();
    while !node.stopping() {
        if last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            let listed = {
                let mut list = lock(&node.allowed);
                list.touch(peer, now_seconds(), &conn.address());
                list.by_key(peer).is_some()
            };
            if !listed {
                conn.send("DENIED\tThis server was removed from the list")?;
                conn.finish();
                return Ok(());
            }
            last_check = Some(Instant::now());
        }
        if !is_serving() {
            return send_away(node, conn);
        }
        if last_time.elapsed() >= TIME_EVERY {
            node.send_time(&mut conn)?;
            last_time = Instant::now();
        }
        let group = node.group();
        if group != *sent_group {
            if let Some(g) = &group {
                conn.send(&format!("GROUP\t{}", g.to_line()))?;
            }
            *sent_group = group.clone();
        }
        if node.is_master() && group.is_some_and(|g| g.is_backup(peer)) {
            let roster =
                lock(&node.allowed).roster(&node.config.server_id, &node.identity.public);
            if roster != sent_roster {
                conn.send(&format!("ROSTER\t{roster}"))?;
                sent_roster = roster;
            }
        }
        for _ in 0..READ_LINES {
            match conn.recv()? {
                Some(line) => exchange.take(node, &line)?,
                None => break,
            }
        }
        exchange.answer(node, &mut conn)?;
        exchange.send_news(node, &mut conn)?;
        conn.keep_alive(node.config.timing.silence)?;
    }
    Ok(())
}

/// The master looks at the record of a server that connects to it. Only its Backup Master can
/// report a promotion. Any other newer record is overruled with a higher number, so that this
/// server stays the only master.
fn judge(node: &Node, peer: &str, new: Group) {
    let me = &node.identity.public;
    let Some(group) = node.group().filter(|g| g.master.key == *me && g.version() < new.version())
    else {
        return;
    };
    if new.master.key == *me {
        // This master came back from an old backup: its own record has to be the newest.
        node.change_saved(|saved| {
            if let Some(g) = &mut saved.group {
                (g.term, g.seat, g.rev) = (new.term, new.seat, new.rev.saturating_add(1));
            }
        });
    } else if group.is_backup(peer) {
        node.adopt(new);
    } else {
        node.change_saved(|saved| {
            if let Some(g) = &mut saved.group {
                (g.term, g.seat) = (new.term.saturating_add(1), 0);
            }
        });
    }
}

/// Tells a member who the master is now.
fn send_away(node: &Node, mut conn: SecureConn) -> io::Result<()> {
    if let Some(group) = node.group() {
        conn.send(&format!("GROUP\t{}", group.to_line()))?;
    }
    conn.send("MOVED")?;
    conn.finish();
    Ok(())
}

/// Counts a connected server for as long as it lives.
struct Online<'a>(&'a AtomicUsize);

impl<'a> Online<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Online<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

// ----- the side that connects -----

/// Why a session with the master or Backup Master ended without an error.
#[derive(PartialEq)]
enum End {
    /// Someone else is the master now, or the master can be reached again.
    Moved,
    /// The master took this server off its list.
    Removed,
    Stopped,
}

fn client_loop(node: &Node) {
    let retry = Duration::from_secs(3).min(node.config.timing.failback);
    let mut lost_since = Instant::now();
    // Why the join code was refused. The same code is not tried again.
    let mut refusal: Option<String> = None;
    while !node.stopping() {
        if refusal.is_none() {
            refusal = join_if_asked(node);
        }
        let Some(group) = node.group() else {
            if matches!(node.config.role, Role::Master { .. }) {
                start_group(node);
            } else if node.config.join_code.trim().is_empty() {
                node.set_link("needs code", "Enter the join code from the master");
            } else if let Some(why) = &refusal {
                node.set_link("needs code", why);
            } else if is_used_code(node) {
                node.set_link("needs code", "This join code was used before. Enter a new one");
            }
            node.pause(retry);
            continue;
        };
        if group.master.key == node.identity.public {
            node.pause(retry);
            continue;
        }

        let mut end = try_server(node, &group, false);
        if matches!(end, Some(Ok(_))) {
            lost_since = Instant::now();
        }
        let use_backup = lost_since.elapsed() >= node.config.timing.failover;
        if !matches!(end, Some(Ok(_))) && use_backup && !group.is_backup(&node.identity.public) {
            if let Some(result @ Ok(_)) = try_server(node, &group, true) {
                end = Some(result);
            }
        }
        match end {
            Some(Ok(End::Moved)) => continue,
            Some(Ok(End::Removed)) => {
                node.change_saved(|saved| saved.group = None);
                node.set_link("denied", "The master took this server off its list");
            }
            _ => {}
        }
        node.pause(retry);
    }
}

fn is_used_code(node: &Node) -> bool {
    normalize_code(&node.config.join_code) == lock(&node.saved).used_code
}

/// Joins when the settings have a code that was not used yet. Returns why the code was refused.
fn join_if_asked(node: &Node) -> Option<String> {
    let code = normalize_code(&node.config.join_code);
    let Role::Member { master } = &node.config.role else {
        return None;
    };
    if code.is_empty() || is_used_code(node) || node.is_master() {
        return None;
    }
    // After a failed try, the reason stays on screen while it tries again.
    if node.group().is_none() && lock(&node.link).0 == "starting" {
        node.set_link("joining", master);
    }
    let joined = SecureConn::join(master, &node.identity, &node.config.server_id, &code)
        .and_then(|mut conn| {
            let line = conn.wait()?;
            if let Some(why) = line.strip_prefix("DENIED\t") {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, why.to_string()));
            }
            line.strip_prefix("JOINED\t")
                .and_then(Group::parse)
                .filter(|g| g.master.key == conn.peer)
                .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, BAD_CODE))
        });
    match joined {
        Ok(group) => {
            node.change_saved(|saved| {
                *saved = Saved { group: Some(group), old_masters: Vec::new(), used_code: code };
            });
            node.set_link("joined", "Joined. Connecting");
            None
        }
        Err(err) => {
            let is_refused = err.kind() == io::ErrorKind::PermissionDenied;
            let why = err.to_string();
            if node.group().is_none() {
                let state = if is_refused { "denied" } else { "disconnected" };
                node.set_link(state, &format!("{master}: {why}"));
            }
            (is_refused && why != TOO_MANY).then_some(why)
        }
    }
}

/// Connects to the master or the Backup Master and stays connected. `None` when there is no
/// address to try, and an error when no connection came about.
fn try_server(node: &Node, group: &Group, backup: bool) -> Option<io::Result<End>> {
    let (peer, addresses) = if backup {
        let peer = group.backup.clone()?;
        let address = peer.address.clone();
        (peer, vec![address])
    } else {
        (group.master.clone(), node.master_addresses(group))
    };
    let mut last = None;
    for address in addresses {
        if node.stopping() {
            return Some(Ok(End::Stopped));
        }
        let mut is_open = false;
        let result = SecureConn::dial(&address, &node.identity, &peer.key)
            .and_then(|conn| session(node, conn, &peer, backup, &mut is_open));
        match result {
            Err(err) => {
                node.set_link("disconnected", &format!("{} at {address}: {err}", peer.name));
                if is_open {
                    // It worked until now, so the time without a master starts here.
                    return Some(Ok(End::Stopped));
                }
                last = Some(Err(err));
            }
            ok => return Some(ok),
        }
    }
    last
}

/// A session with the master or the Backup Master. `is_open` is set once it is under way.
fn session(
    node: &Node,
    mut conn: SecureConn,
    peer: &Peer,
    backup: bool,
    is_open: &mut bool,
) -> io::Result<End> {
    let mut exchange = Exchange::new(node, &peer.name);
    Exchange::open(node, &mut conn)?;
    let mut last_probe = Instant::now();
    let mut last_line = Instant::now();
    loop {
        if node.stopping() {
            return Ok(End::Stopped);
        }
        for _ in 0..READ_LINES {
            let Some(line) = conn.recv()? else {
                break;
            };
            last_line = Instant::now();
            let (word, rest) = line.split_once('\t').unwrap_or((&line, ""));
            match word {
                "CLOCK" => {
                    if let Some(time) = rest.parse().ok().filter(|t| *t > 1_000_000_000) {
                        node.change_clock(|clock| clock.compare(time, now_seconds() as i64));
                    }
                }
                "READY" => {
                    *is_open = true;
                    node.change_clock(Clock::assume_equal);
                    let message = if backup { format!("Using the Backup Master {}", peer.name) } else { String::new() };
                    node.set_link("connected", &message);
                    node.log.forget();
                    let role = if backup { "Backup Master" } else { "master" };
                    node.log.info(&format!(
                        "Connected to the {role}; Server: {}; Address: {}",
                        peer.name,
                        conn.address()
                    ));
                }
                "GROUP" => {
                    if let Some(new) = Group::parse(rest) {
                        node.adopt(new);
                    }
                }
                "ROSTER" if !backup => {
                    lock(&node.allowed).set_roster(rest, &node.identity.public);
                }
                "MOVED" => {
                    let is_same = node.group().is_some_and(|g| g.master.key == peer.key || backup);
                    if is_same {
                        return Err(io::Error::new(io::ErrorKind::Other, "It does not serve members now"));
                    }
                    return Ok(End::Moved);
                }
                // Only the master decides who is on the list.
                "DENIED" if !backup => return Ok(End::Removed),
                "DENIED" => {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, rest.to_string()))
                }
                _ => exchange.take(node, &line)?,
            }
        }
        let Some(group) = node.group() else {
            return Ok(End::Moved);
        };
        let still_right = if backup { group.is_backup(&peer.key) } else { group.master.key == peer.key };
        if !still_right {
            return Ok(End::Moved);
        }
        if *is_open {
            exchange.answer(node, &mut conn)?;
            exchange.send_news(node, &mut conn)?;
        } else if last_line.elapsed() > Duration::from_secs(10) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "The other server did not answer"));
        }
        conn.keep_alive(node.config.timing.silence)?;

        if backup && last_probe.elapsed() >= node.config.timing.failback {
            let is_back = node
                .master_addresses(&group)
                .iter()
                .any(|a| SecureConn::dial(a, &node.identity, &group.master.key).is_ok());
            if is_back {
                node.log.info("The master answers again");
                return Ok(End::Moved);
            }
            last_probe = Instant::now();
        }
    }
}

/// After a promotion: finds the old master and tells it, so that it becomes a member. What it
/// answers counts, because it knows whether this server was still its Backup Master.
fn tell_old_master(node: &Node, old: &Peer) {
    let answer = SecureConn::dial(&old.address, &node.identity, &old.key).and_then(|mut conn| {
        Exchange::open(node, &mut conn)?;
        let mut theirs = None;
        loop {
            let line = conn.wait()?;
            match line.split_once('\t').unwrap_or((&line, "")) {
                ("GROUP", rest) => theirs = Group::parse(rest),
                ("READY" | "MOVED", _) => return Ok(theirs),
                // It has another master by now, and this server is not on its list.
                ("DENIED", _) => return Ok(node.group()),
                _ => {}
            }
        }
    });
    let (Ok(Some(theirs)), Some(mine)) = (answer, node.group()) else {
        return;
    };
    if theirs.version() >= mine.version() {
        node.log.info(&format!("The old master knows about the promotion; Server: {}", old.name));
        node.change_saved(|saved| saved.old_masters.retain(|p| p.key != old.key));
        node.adopt(theirs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{INBOX, OUTBOX};
    use std::io::{Read, Write};
    use std::sync::mpsc;

    fn temp_folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arsenal-share-svc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ban(server: &str, number: u64, time: i64, kind: &str, player: &str) -> Change {
        Change {
            server: server.into(),
            number,
            time: 1_798_000_000 + time,
            kind: kind.into(),
            player_id: format!("{player:-<36}"),
            player_name: "N".into(),
            admin: "A".into(),
            reason: "R".into(),
            length: "0".into(),
        }
    }

    /// Writes the outbox the way Pesticide does.
    fn write_outbox(dir: &Path, changes: &[Change]) {
        let mut text = format!("// Written by Pesticide, do not edit.\nLines; {}\n", changes.len());
        for c in changes {
            let kind = if c.kind == "BAN" { "Ban" } else { "Un-ban" };
            text.push_str(&format!(
                "{kind}; {}; {}; {}; {}; {}; {}\n",
                c.number, c.time, c.player_id, c.player_name, c.admin, c.reason
            ));
        }
        fs::write(dir.join(OUTBOX), text).unwrap();
    }

    fn wait_for(mut check: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if check() {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        false
    }

    fn inbox(dir: &Path) -> String {
        fs::read_to_string(dir.join(INBOX)).unwrap_or_default()
    }

    const FAST: Timing = Timing {
        failover: Duration::from_millis(1500),
        failback: Duration::from_millis(700),
        silence: Duration::from_secs(3),
    };

    /// A service under test. Dropping it stops it.
    struct Server {
        dir: PathBuf,
        config: Config,
        run: Option<(Arc<AtomicBool>, thread::JoinHandle<Result<(), String>>)>,
        addr: String,
    }

    impl Server {
        fn start(&mut self) {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let (config, flag) = (self.config.clone(), Arc::clone(&stop));
            self.run = Some((stop, thread::spawn(move || run(config, flag, Some(tx)))));
            if let Role::Master { listen } = &mut self.config.role {
                // The same port after a restart.
                self.addr = rx.recv_timeout(Duration::from_secs(5)).unwrap().to_string();
                *listen = self.addr.clone();
            }
        }

        fn stop(&mut self) {
            if let Some((stop, handle)) = self.run.take() {
                stop.store(true, Ordering::Relaxed);
                handle.join().unwrap().unwrap();
            }
        }

        fn command(&self, command: Command) {
            commands::send(&self.dir, &command).unwrap();
        }

        fn info(&self) -> StatusInfo {
            StatusInfo::read(&self.dir).unwrap_or_default()
        }

        /// Pesticide adds a ban or un-ban. Like the mod, it deletes what is confirmed.
        fn report(&self, change: Change) {
            write_outbox(&self.dir, &[change.clone()]);
            assert!(wait_for(|| inbox(&self.dir).contains(&format!("Received; {}\n", change.number))));
            write_outbox(&self.dir, &[]);
        }

        fn sees(&self, id: &str) -> bool {
            wait_for(|| inbox(&self.dir).contains(&format!("; {id};")))
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            if let Some((stop, handle)) = self.run.take() {
                stop.store(true, Ordering::Relaxed);
                let _ = handle.join();
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn server(test: &str, name: &str, role: Role, code: String) -> Server {
        let dir = temp_folder(&format!("{test}-{name}"));
        let config = Config {
            folder: dir.clone(),
            server_id: name.into(),
            role,
            join_code: code,
            timing: FAST,
        };
        let mut server = Server { dir, config, run: None, addr: String::new() };
        server.start();
        server
    }

    fn master(test: &str) -> Server {
        server(test, "M", Role::Master { listen: "127.0.0.1:0".into() }, String::new())
    }

    fn new_code(master: &Server, name: &str) -> String {
        master.command(Command::Add(name.into()));
        let find = || Allowed::load(&master.dir).codes.into_iter().find(|c| c.name == name);
        assert!(wait_for(|| find().is_some()));
        find().unwrap().code
    }

    fn member(test: &str, name: &str, master: &Server) -> Server {
        let role = Role::Member { master: master.addr.clone() };
        let s = server(test, name, role, new_code(master, name));
        assert!(wait_for(|| s.info().state == "connected"), "{name}: {:?}", s.info());
        s
    }

    /// Chooses `backup` as the Backup Master and waits until it has the list and all know it.
    fn choose_backup(master: &Server, backup: &Server, others: &[&Server]) {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let name = backup.config.server_id.clone();
        master.command(Command::Backup(name.clone(), format!("127.0.0.1:{port}")));
        assert!(wait_for(|| backup.info().role == "backup"));
        assert!(wait_for(|| Allowed::load(&backup.dir).servers.len()
            == Allowed::load(&master.dir).servers.len()));
        for s in others {
            assert!(wait_for(|| s.info().backup == name));
        }
    }

    #[test]
    fn the_ledger_ignores_a_change_it_already_has() {
        let mut ledger = Ledger::default();
        assert!(ledger.add(ban("A", 1, 5, "BAN", "p"), true).unwrap());
        assert!(!ledger.add(ban("A", 1, 5, "BAN", "p"), true).unwrap());
        assert!(ledger.add(ban("A", 2, 6, "BAN", "q"), true).unwrap());
        assert_eq!(ledger.highest_number_from("A"), 2);
        assert_eq!(ledger.entries.len(), 2);
    }

    #[test]
    fn a_change_that_cannot_be_saved_is_not_accepted() {
        let dir = temp_folder("nosave");
        // A folder in place of the file cannot be written to.
        let mut ledger = Ledger { file: Some(dir.clone()), ..Ledger::default() };
        assert!(ledger.add(ban("A", 1, 5, "BAN", "p"), true).is_err());
        assert_eq!(ledger.highest_number_from("A"), 0);
        let path = dir.join("ledger.txt");
        ledger.file = Some(path.clone());
        assert!(ledger.add(ban("A", 1, 5, "BAN", "p"), true).unwrap());
        assert_eq!(Ledger::open(path).highest_number_from("A"), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_folder_is_an_error_and_creates_nothing() {
        let dir = std::env::temp_dir().join("arsenal-share-does-not-exist");
        let config = Config {
            folder: dir.clone(),
            server_id: "S".into(),
            role: Role::Master { listen: "127.0.0.1:0".into() },
            join_code: String::new(),
            timing: FAST,
        };
        assert!(run(config, Arc::new(AtomicBool::new(false)), None).is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn a_ban_on_one_server_reaches_the_others_and_back() {
        let m = master("basic");
        let n = member("basic", "N", &m);
        let o = member("basic", "O", &m);
        m.report(ban("M", 1, 100, "BAN", "player-a"));
        n.report(ban("N", 1, 200, "BAN", "player-b"));
        assert!(n.sees("M-1") && o.sees("M-1") && o.sees("N-1") && m.sees("N-1"));
        // A change never comes back to the server it came from.
        assert!(!inbox(&n.dir).contains("player-b"));

        n.report(ban("N", 2, 300, "UNBAN", "player-b"));
        assert!(o.sees("N-2") && m.sees("N-2"));
        assert!(!inbox(&m.dir).contains("; N-1;"));

        // The code worked once.
        let list = Allowed::load(&m.dir);
        assert_eq!((list.servers.len(), list.codes.len()), (2, 0));

        // Removing a server on the master cuts it off. Its old code does not help it.
        m.command(Command::Remove("N".into()));
        assert!(wait_for(|| n.info().state == "needs code"), "{:?}", n.info());
        m.report(ban("M", 2, 400, "BAN", "player-c"));
        assert!(o.sees("M-2"));
        assert!(!inbox(&n.dir).contains("; M-2;"));
    }

    #[test]
    fn a_removed_server_joins_again_with_a_new_code() {
        let m = master("again");
        let mut n = member("again", "N", &m);
        m.command(Command::Remove("N".into()));
        assert!(wait_for(|| n.info().state == "needs code"));
        n.stop();
        n.config.join_code = new_code(&m, "N");
        n.start();
        assert!(wait_for(|| n.info().state == "connected"), "{:?}", n.info());
    }

    #[test]
    fn nobody_joins_or_connects_without_a_valid_code() {
        let m = master("guess");
        let real = new_code(&m, "N");
        let me = temp_folder("guess-key");
        fs::create_dir_all(share_dir(&me)).unwrap();
        let me = Identity::load_or_create(&me).unwrap();
        let master_key = Saved::load(&m.dir).group.unwrap().master.key;

        // A server that never joined is not on the list.
        let mut conn = SecureConn::dial(&m.addr, &me, &master_key).unwrap();
        conn.send("HAVE\tN\t1").unwrap();
        conn.send("READY").unwrap();
        assert!(conn.wait().unwrap().starts_with("DENIED"));
        // A server with another key than expected is noticed.
        assert!(SecureConn::dial(&m.addr, &me, &me.public).is_err());

        for _ in 0..5 {
            let err = SecureConn::join(&m.addr, &me, "N", "AAAA-AAAA-AAAA").err().unwrap();
            assert_eq!(err.to_string(), BAD_CODE);
        }
        // Even the right code is refused during the wait.
        let err = SecureConn::join(&m.addr, &me, "N", &real).err().unwrap();
        assert!(err.to_string().contains("Too many"), "{err}");
        assert!(Allowed::load(&m.dir).servers.is_empty());
    }

    /// Passes a connection on and keeps a copy of everything. `open` false: goes silent.
    fn listen_in(target: String) -> (String, Arc<Mutex<Vec<u8>>>, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicBool::new(true));
        let (log, gate) = (Arc::clone(&seen), Arc::clone(&open));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Ok(out) = TcpStream::connect(&target) else { continue };
                for (mut a, mut b) in
                    [(stream.try_clone().unwrap(), out.try_clone().unwrap()), (out, stream)]
                {
                    let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
                    thread::spawn(move || {
                        let mut chunk = [0u8; 4096];
                        while let Ok(n) = a.read(&mut chunk) {
                            if n == 0 {
                                let _ = b.shutdown(std::net::Shutdown::Both);
                                return;
                            }
                            if gate.load(Ordering::Relaxed) {
                                log.lock().unwrap().extend_from_slice(&chunk[..n]);
                                if b.write_all(&chunk[..n]).is_err() {
                                    return;
                                }
                            }
                        }
                    });
                }
            }
        });
        (addr, seen, open)
    }

    #[test]
    fn nothing_on_the_network_is_readable() {
        let m = master("wire");
        let (addr, seen, _) = listen_in(m.addr.clone());
        let code = new_code(&m, "N");
        let n = server("wire", "N", Role::Member { master: addr }, code.clone());
        n.report(ban("N", 1, 100, "BAN", "player-a"));
        m.report(ban("M", 1, 200, "BAN", "player-b"));
        assert!(m.sees("N-1") && n.sees("M-1"));
        let bytes = seen.lock().unwrap().clone();
        assert!(bytes.len() > 500);
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        for secret in ["player", "change", "ready", &code.to_lowercase(), &normalize_code(&code).to_lowercase()] {
            assert!(!text.contains(secret), "{secret} is readable");
        }
    }

    #[test]
    fn a_connection_that_goes_silent_counts_as_lost() {
        let m = master("silent");
        let (addr, _, open) = listen_in(m.addr.clone());
        let code = new_code(&m, "N");
        let n = server("silent", "N", Role::Member { master: addr }, code);
        assert!(wait_for(|| n.info().state == "connected"));
        // An idle connection stays up.
        thread::sleep(FAST.silence + Duration::from_secs(1));
        assert_eq!(n.info().state, "connected");
        open.store(false, Ordering::Relaxed);
        assert!(wait_for(|| n.info().state == "disconnected"), "{:?}", n.info());
        open.store(true, Ordering::Relaxed);
        assert!(wait_for(|| n.info().state == "connected"), "{:?}", n.info());
    }

    #[test]
    fn changes_made_while_the_master_is_offline_arrive_when_it_returns() {
        let mut m = master("offline");
        let n = member("offline", "N", &m);
        let o = member("offline", "O", &m);
        m.stop();
        n.report(ban("N", 1, 500, "BAN", "player-x"));
        assert!(!inbox(&o.dir).contains("; N-1;"));
        m.start();
        assert!(o.sees("N-1") && m.sees("N-1"));
    }

    #[test]
    fn a_master_restored_from_an_old_backup_gets_everything_again() {
        let mut m = master("restored");
        let mut n = member("restored", "N", &m);
        let o = member("restored", "O", &m);
        m.report(ban("M", 1, 10, "BAN", "player-1"));
        n.report(ban("N", 1, 20, "BAN", "player-2"));
        m.report(ban("M", 2, 30, "BAN", "player-3"));
        assert!(n.sees("M-2") && o.sees("M-2") && o.sees("N-1"));
        m.stop();
        n.stop();
        // The master lost everything it had stored, and N, which made one of the bans, is offline.
        fs::remove_file(share_dir(&m.dir).join("ledger.txt")).unwrap();
        fs::remove_file(m.dir.join(INBOX)).unwrap();
        m.start();
        assert!(m.sees("N-1"));
        // Its own numbers go on where they were.
        assert!(wait_for(|| inbox(&m.dir).contains("Received; 2\n")));
        m.report(ban("M", 3, 40, "BAN", "player-4"));
        n.start();
        assert!(o.sees("M-3") && n.sees("M-3"));
    }

    #[test]
    fn a_large_ledger_arrives_whole() {
        let mut m = master("large");
        m.stop();
        let mut text = String::new();
        for i in 1..=3000 {
            text.push_str(&format!("{i}\t{}\n", ban("M", i, i as i64, "BAN", &format!("p{i}")).to_line()));
        }
        fs::write(share_dir(&m.dir).join("ledger.txt"), text).unwrap();
        m.start();
        let n = member("large", "N", &m);
        assert!(wait_for(|| inbox(&n.dir).matches("\nBan; ").count() == 3000));
    }

    #[test]
    fn the_backup_master_passes_changes_on_while_the_master_is_offline() {
        let mut m = master("backup");
        let b = member("backup", "B", &m);
        let n = member("backup", "N", &m);
        let o = member("backup", "O", &m);
        m.report(ban("M", 1, 10, "BAN", "player-1"));
        choose_backup(&m, &b, &[&n, &o]);
        // Only public keys were copied, and no join codes.
        let copy = fs::read_to_string(share_dir(&b.dir).join("servers.txt")).unwrap();
        for s in [&m, &n, &o] {
            let key = fs::read_to_string(share_dir(&s.dir).join("identity.key")).unwrap();
            let mut lines = key.lines();
            assert!(!copy.contains(lines.next().unwrap()));
            assert!(copy.contains(lines.next().unwrap()));
        }

        m.stop();
        n.report(ban("N", 1, 20, "BAN", "player-2"));
        assert!(o.sees("N-1") && b.sees("N-1"));
        assert!(wait_for(|| o.info().message.contains("Backup Master B")));
        b.report(ban("B", 1, 30, "BAN", "player-3"));
        assert!(o.sees("B-1") && n.sees("B-1"));
        // It passes changes on, but it does not change the list, and nobody was promoted.
        b.command(Command::Add("X".into()));
        thread::sleep(Duration::from_millis(500));
        assert!(Allowed::load(&b.dir).codes.is_empty());
        assert_eq!(b.info().role, "backup");

        // A server that starts now finds the Backup Master too.
        m.start();
        assert!(m.sees("N-1") && m.sees("B-1"));
        for s in [&n, &o] {
            assert!(wait_for(|| s.info().state == "connected" && !s.info().message.contains("Backup")));
        }
        m.report(ban("M", 2, 40, "UNBAN", "player-2"));
        assert!(n.sees("M-2") && o.sees("M-2") && b.sees("M-2"));
    }

    #[test]
    fn an_old_master_that_returns_after_a_promotion_becomes_a_member() {
        let mut m = master("promote");
        let mut b = member("promote", "B", &m);
        let n = member("promote", "N", &m);
        choose_backup(&m, &b, &[&n]);
        m.stop();
        // The old master has a ban that nobody else received.
        write_outbox(&m.dir, &[ban("M", 1, 10, "BAN", "player-1")]);
        b.command(Command::Promote);
        assert!(wait_for(|| b.info().role == "master"));
        assert!(b.info().message.contains("M does not know"));
        assert!(wait_for(|| n.info().master == "B" && n.info().state == "connected"), "{:?}", n.info());
        n.report(ban("N", 1, 20, "BAN", "player-2"));
        assert!(b.sees("N-1"));

        // It returns with its old settings and finds the higher number.
        m.start();
        assert!(wait_for(|| m.info().role == "member" && m.info().state == "connected"), "{:?}", m.info());
        assert!(m.sees("N-1") && b.sees("M-1") && n.sees("M-1"));
        assert!(wait_for(|| !b.info().message.contains("does not know")));

        // The roles stay after a restart, and the new master runs the list.
        m.stop();
        b.stop();
        b.start();
        m.start();
        assert!(wait_for(|| m.info().role == "member" && m.info().state == "connected"));
        assert_eq!(b.info().role, "master");
        b.command(Command::Add("X".into()));
        assert!(wait_for(|| Allowed::load(&b.dir).codes.len() == 1));

        // The old master can become the Backup Master, and the master again.
        b.command(Command::Backup("M".into(), m.addr.clone()));
        assert!(wait_for(|| m.info().role == "backup" && Allowed::load(&m.dir).servers.len() == 2));
        m.command(Command::Promote);
        assert!(wait_for(|| m.info().role == "master" && b.info().role == "member"), "{:?}", b.info());
        assert!(wait_for(|| n.info().master == "M" && n.info().state == "connected"), "{:?}", n.info());
    }

    #[test]
    fn a_promotion_while_the_master_runs_leaves_one_master() {
        let m = master("live");
        let b = member("live", "B", &m);
        let n = member("live", "N", &m);
        // Only the Backup Master can be promoted.
        n.command(Command::Promote);
        choose_backup(&m, &b, &[&n]);
        b.command(Command::Promote);
        for s in [&m, &n] {
            assert!(wait_for(|| s.info().role == "member" && s.info().master == "B" && s.info().state == "connected"),
                "{:?}", s.info());
        }
        assert_eq!(b.info().role, "master");
        m.report(ban("M", 1, 10, "BAN", "player-1"));
        assert!(n.sees("M-1"));
    }

    #[test]
    fn a_plain_member_cannot_name_itself_the_master() {
        let m = master("forge");
        let mut n = member("forge", "N", &m);
        n.stop();
        let me = Identity::load_or_create(&n.dir).unwrap();
        let mut forged = Group::new("N", &me.public);
        forged.term = 9;
        let key = Saved::load(&n.dir).group.unwrap().master.key;
        let mut conn = SecureConn::dial(&m.addr, &me, &key).unwrap();
        conn.send(&format!("GROUP\t{}", forged.to_line())).unwrap();
        conn.send("READY").unwrap();
        let answer = conn.wait().unwrap();
        // The master overrules it with a higher number.
        assert!(answer.starts_with("GROUP\t10\t0\t0\tM\t"), "{answer}");
        assert_eq!(m.info().role, "master");
    }

    /// B and C are both promoted while the master is offline: B was the Backup Master before C.
    fn twins(test: &str, first: usize) {
        let mut m = master(test);
        let mut b = member(test, "B", &m);
        let c = member(test, "C", &m);
        let n = member(test, "N", &m);
        choose_backup(&m, &b, &[&c, &n]);
        b.stop();
        choose_backup(&m, &c, &[&n]);
        m.stop();
        b.start();
        assert!(wait_for(|| b.info().role == "backup"));
        for s in [&b, &c] {
            s.command(Command::Promote);
            assert!(wait_for(|| s.info().role == "master"));
        }
        // Only one of them reaches the returning master first.
        let mut two = [b, c];
        two[1 - first].stop();
        m.start();
        assert!(wait_for(|| {
            m.info().master == two[first].info().master && two[first].info().state != "starting"
        }));
        two[1 - first].start();
        let all = [&m, &two[0], &two[1], &n];
        let is_settled = || {
            let one = all.iter().filter(|s| s.info().role == "master").count() == 1;
            let name = m.info().master;
            let working = |s: &&Server| s.info().role == "master" || s.info().state == "connected";
            one && all.iter().all(|s| s.info().master == name) && all.iter().all(working)
        };
        assert!(wait_for(is_settled), "{:#?}", all.map(|s| s.info()));
        n.report(ban("N", 1, 10, "BAN", "player-1"));
        assert!(m.sees("N-1") && two[0].sees("N-1") && two[1].sees("N-1"));
    }

    #[test]
    fn two_promotions_apart_end_with_one_master_when_the_earlier_choice_is_first() {
        twins("twins-b", 0);
    }

    #[test]
    fn two_promotions_apart_end_with_one_master_when_the_later_choice_is_first() {
        twins("twins-c", 1);
    }

    #[test]
    fn an_old_master_learns_about_two_promotions_in_a_row() {
        let mut m = master("chain");
        let b = member("chain", "B", &m);
        let c = member("chain", "C", &m);
        choose_backup(&m, &b, &[&c]);
        m.stop();
        b.command(Command::Promote);
        assert!(wait_for(|| c.info().master == "B" && c.info().state == "connected"));
        // B hands over to C before the first master is back.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        b.command(Command::Backup("C".into(), format!("127.0.0.1:{port}")));
        assert!(wait_for(|| c.info().role == "backup" && Allowed::load(&c.dir).servers.len() == 2));
        c.command(Command::Promote);
        assert!(wait_for(|| b.info().master == "C" && b.info().state == "connected"), "{:?}", b.info());
        m.start();
        assert!(wait_for(|| m.info().master == "C" && m.info().state == "connected"), "{:?}", m.info());
    }

    #[test]
    fn the_log_shows_replication_both_ways_and_problems() {
        let log_of = |s: &Server| {
            fs::read_to_string(crate::log::file_for_today(&s.dir)).unwrap_or_default()
        };
        let mut m = master("log");
        let n = member("log", "N", &m);
        n.report(ban("N", 1, 10, "BAN", "player-1"));
        m.report(ban("M", 1, 20, "UNBAN", "player-2"));
        assert!(m.sees("N-1") && n.sees("M-1"));
        for (server, texts) in [
            (&m, ["Received from N; Type: Ban;", "Sent to N; Type: Un-ban;", "Connected; Server: N;"]),
            (&n, ["Sent to M; Type: Ban;", "Received from M; Type: Un-ban;", "Connected to the master; Server: M;"]),
        ] {
            for text in texts.iter().chain(&["Sharing started;", "Up to date;", "New on this server;", "Given to Pesticide;"]) {
                assert!(wait_for(|| log_of(server).contains(&format!("INFO: {text}"))), "{text}\n{}", log_of(server));
            }
        }
        // One line for each, not one for every connection or try.
        assert_eq!(log_of(&n).matches("Sent to M;").count(), 1);
        m.stop();
        assert!(wait_for(|| log_of(&n).contains("WARNING: Not connected; Reason: M at")));
        thread::sleep(Duration::from_secs(3));
        assert!(log_of(&n).matches("WARNING").count() <= 3, "{}", log_of(&n));
        m.start();
        assert!(wait_for(|| log_of(&n).matches("Connected to the master").count() == 2));
        // Join codes are secrets.
        assert!(!log_of(&m).contains(&n.config.join_code));
        assert!(log_of(&m).contains("Join code created; Server: N"));
    }

    #[test]
    fn sharing_starts_again_after_an_error() {
        let dir = temp_folder("again-error");
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            folder: dir.clone(),
            server_id: "M".into(),
            role: Role::Master { listen: taken.local_addr().unwrap().to_string() },
            join_code: String::new(),
            timing: FAST,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = thread::spawn(move || keep_running(config, flag));
        let state = || StatusInfo::read(&dir).unwrap_or_default().state;
        assert!(wait_for(|| state() == "error"));
        drop(taken);
        assert!(wait_for(|| state() == "listening"));
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        assert_eq!(state(), "stopped");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_join_says_what_is_wrong() {
        let m = master("why");
        let code = new_code(&m, "N");
        // The name on the member is not the one the code was created for. That does not matter.
        let role = Role::Member { master: m.addr.clone() };
        let n = server("why", "Other", role.clone(), code.clone());
        assert!(wait_for(|| n.info().state == "connected"), "{:?}", n.info());
        assert_eq!(Allowed::load(&m.dir).servers[0].name, "Other");
        // The code was used, and there is no other.
        let p = server("why", "P", role.clone(), code.clone());
        assert!(wait_for(|| p.info().state == "needs code"));
        assert!(p.info().message.contains("no active join code"), "{:?}", p.info());
        // A name can be there only once.
        let q = server("why2", "Other", role.clone(), new_code(&m, "Q"));
        assert!(wait_for(|| q.info().state == "needs code"));
        assert!(q.info().message.contains("already named Other"), "{:?}", q.info());
        let r = server("why", "R", role, "AAAA-AAAA-AAAA".into());
        assert!(wait_for(|| r.info().message.contains("The join code is wrong")), "{:?}", r.info());
        let log = fs::read_to_string(crate::log::file_for_today(&m.dir)).unwrap();
        assert!(log.contains("Reached by another computer; Address: 127.0.0.1"), "{log}");
        assert!(log.contains("Join refused; Server: R;"), "{log}");
        // A wrong port is no refusal by the master.
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let o = server("why", "N", Role::Member { master: free.to_string() }, code);
        assert!(wait_for(|| o.info().state == "disconnected"));
        assert!(o.info().message.contains(&format!("port {}", free.port())), "{:?}", o.info());
    }

    #[test]
    fn sync_now_compares_everything_with_every_server() {
        let mut m = master("sync");
        m.command(Command::Sync);
        assert!(wait_for(|| m.info().synced.contains("No servers on the list")), "{:?}", m.info());
        let mut n = member("sync", "N", &m);
        let o = member("sync", "O", &m);
        m.report(ban("M", 1, 100, "BAN", "player-a"));
        // The game writes the outbox, and Sync Now is clicked right after it.
        write_outbox(&n.dir, &[ban("N", 1, 110, "BAN", "player-b")]);
        n.command(Command::Sync);
        assert!(wait_for(|| n.info().synced.starts_with("Synchronized; With: M;")), "{:?}", n.info());
        let ledger = |s: &Server| fs::read_to_string(share_dir(&s.dir).join("ledger.txt")).unwrap_or_default();
        assert!(ledger(&m).contains("N-1") && inbox(&n.dir).contains("; M-1;"));
        write_outbox(&n.dir, &[]);

        m.command(Command::Sync);
        assert!(wait_for(|| m.info().synced.starts_with("Synchronized; With: N, O;")), "{:?}", m.info());
        assert!(ledger(&o).contains("N-1"));
        let first = m.info().synced;

        n.stop();
        m.command(Command::Sync);
        assert!(wait_for(|| m.info().synced.starts_with("!Synchronized; With: O;")), "{:?}", m.info());
        assert!(m.info().synced.ends_with("Not connected: N") && m.info().synced != first);

        m.stop();
        o.command(Command::Sync);
        assert!(wait_for(|| o.info().synced == "!Not synchronized; No connection to the master"));
        m.start();
        assert!(wait_for(|| o.info().state == "connected"));
        o.command(Command::Sync);
        assert!(wait_for(|| o.info().synced.starts_with("Synchronized; With: M;")), "{:?}", o.info());
    }

    #[test]
    fn sync_now_sends_nothing_twice() {
        let m = master("syncgap");
        let n = member("syncgap", "N", &m);
        for number in 1..=3 {
            m.report(ban("M", number, number as i64, "BAN", &format!("player-{number}")));
        }
        assert!(n.sees("M-3"));
        m.command(Command::Sync);
        assert!(wait_for(|| m.info().synced.starts_with("Synchronized; With: N;")), "{:?}", m.info());
        // Nothing was sent or stored twice.
        let text = fs::read_to_string(share_dir(&n.dir).join("ledger.txt")).unwrap();
        assert_eq!(text.lines().count(), 3);
    }

    /// A change that Pesticide reports with the time of its own clock.
    fn time_of(dir: &Path, id: &str) -> i64 {
        let text = inbox(dir);
        let line = text.lines().find(|l| l.contains(&format!("; {id};"))).unwrap_or_default();
        line.split(';').nth(2).and_then(|t| t.trim().parse().ok()).unwrap_or(0)
    }

    fn write_ledger(dir: &Path, changes: &[Change]) {
        let text: String = changes.iter().map(|c| format!("1\t{}\n", c.to_line())).collect();
        fs::write(share_dir(dir).join("ledger.txt"), text).unwrap();
    }

    #[test]
    fn changes_missing_in_between_are_filled_in_on_both_sides() {
        let mut m = master("gaps");
        let mut n = member("gaps", "N", &m);
        let o = member("gaps", "O", &m);
        n.stop();
        m.stop();
        let c = |number| ban("X", number, number as i64, "BAN", &format!("player-{number}"));
        write_ledger(&m.dir, &[c(1), c(4), c(5)]);
        write_ledger(&n.dir, &[c(2), c(3), c(5)]);
        m.start();
        n.start();
        for number in 1..=5 {
            let id = format!("X-{number}");
            assert!(m.sees(&id) && n.sees(&id) && o.sees(&id), "{id}");
        }
        // Nothing was stored twice.
        for s in [&m, &n, &o] {
            let text = fs::read_to_string(share_dir(&s.dir).join("ledger.txt")).unwrap();
            assert_eq!(text.lines().count(), 5);
        }
    }

    #[test]
    fn an_old_backup_does_not_bring_back_a_removed_ban() {
        let mut m = master("restore");
        let mut n = member("restore", "N", &m);
        m.report(ban("M", 1, 100, "BAN", "player-a"));
        n.report(ban("N", 1, 110, "BAN", "player-b"));
        assert!(m.sees("N-1") && n.sees("M-1"));
        // Before the day's backup, which has only the first change at most.
        for old in backup::list(&m.dir) {
            fs::remove_file(backup::backups_dir(&m.dir).join(old.name)).unwrap();
        }
        m.command(Command::Save);
        assert!(wait_for(|| m.info().saved == "Backup created; Changes: 2"));
        let name = backup::list(&m.dir)[0].name.clone();
        n.report(ban("N", 2, 200, "UNBAN", "player-b"));
        assert!(m.sees("N-2"));

        m.command(Command::Restore(name.clone()));
        assert!(wait_for(|| m.info().saved == "Restored; Nothing was missing"), "{:?}", m.info());
        assert!(m.sees("N-2") && !inbox(&m.dir).contains("; N-1;"));

        // Every server loses its changes. The restored ones reach a server that is connected.
        n.stop();
        m.stop();
        for s in [&m, &n] {
            fs::remove_file(share_dir(&s.dir).join("ledger.txt")).unwrap();
            fs::remove_file(s.dir.join(INBOX)).unwrap();
        }
        m.start();
        n.start();
        m.report(ban("M", 3, 300, "BAN", "player-c"));
        assert!(n.sees("M-3"));
        m.command(Command::Restore(name));
        assert!(wait_for(|| m.info().saved == "Restored; Changes added: 2"), "{:?}", m.info());
        assert!(n.sees("M-1") && m.sees("N-1"));
        // Pesticide gets this server's own bans back too.
        assert!(m.sees("M-1") && n.sees("N-1"));

        m.command(Command::Restore("Pesticide_Sharing_Backup_010101_01012020.txt".into()));
        assert!(wait_for(|| m.info().saved.starts_with("!Restore failed")));
    }

    #[test]
    fn only_the_master_creates_a_daily_backup() {
        let mut m = master("daily");
        let n = member("daily", "N", &m);
        m.report(ban("M", 1, 100, "BAN", "player-a"));
        assert!(n.sees("M-1"));
        m.stop();
        let _ = fs::remove_dir_all(backup::backups_dir(&m.dir));
        m.start();
        assert!(wait_for(|| backup::list(&m.dir).len() == 1));
        assert!(backup::list(&n.dir).is_empty());
        m.stop();
        m.start();
        thread::sleep(Duration::from_millis(600));
        assert_eq!(backup::list(&m.dir).len(), 1);
    }

    #[test]
    fn each_pesticide_gets_the_times_of_its_own_clock() {
        let mut m = master("clock");
        m.stop();
        // The master's group is two hours ahead of this computer's clock.
        fs::write(share_dir(&m.dir).join("clock.txt"), "OFFSET\t7200\n").unwrap();
        m.start();
        let n = member("clock", "N", &m);
        assert!(wait_for(|| Clock::load(&n.dir).offset() >= 7195));
        assert!((Clock::load(&n.dir).offset() - 7200).abs() < 5);
        m.report(ban("M", 1, 100, "BAN", "player-a"));
        assert!(n.sees("M-1"));
        assert!((time_of(&n.dir, "M-1") - 1_798_000_100).abs() < 5);
        n.report(ban("N", 1, 200, "UNBAN", "player-a"));
        assert!(m.sees("N-1"));
        assert!((time_of(&m.dir, "N-1") - 1_798_000_200).abs() < 5);
        let text = fs::read_to_string(share_dir(&m.dir).join("ledger.txt")).unwrap();
        assert!(text.contains("\t1798007300\t"), "{text}");
        let log = fs::read_to_string(crate::log::file_for_today(&n.dir)).unwrap();
        assert!(log.contains("Clock difference, corrected"), "{log}");
    }

    #[test]
    fn a_master_clock_that_was_ahead_and_is_set_right_does_not_hide_new_changes() {
        let mut m = master("ahead");
        let n = member("ahead", "N", &m);
        m.stop();
        let now = now_seconds() as i64;
        let mut old = ban("M", 1, 0, "BAN", "player-a");
        old.time = now + 7200;
        write_ledger(&m.dir, &[old]);
        m.start();
        // Pesticide skips a ban that is more than one hour ahead of its clock.
        assert!(n.sees("M-1"));
        assert!(wait_for(|| time_of(&n.dir, "M-1") <= now_seconds() as i64 + 5));
        let mut new = ban("N", 1, 0, "UNBAN", "player-a");
        new.time = now_seconds() as i64 + 6;
        n.report(new);
        assert!(m.sees("N-1"));
        assert!(!inbox(&n.dir).contains("; M-1;"));
    }
}
