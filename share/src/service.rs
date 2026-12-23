//! The master and the member.
//!
//! Both work from the same two files in the server's Pesticide folder. The master also keeps
//! the ledger: every change it has accepted, in the order it received them. A member keeps its own
//! changes, because Pesticide deletes them from the outbox once they are confirmed.

use std::collections::HashSet;
use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::allowed::Allowed;
use crate::change::Change;
use crate::commands::{self, Command};
use crate::files::{append_line, inbox_text, read_outbox, share_dir, write_inbox, INBOX};
use crate::net::LineConn;
use crate::status::{now_seconds, Status, StatusInfo};

#[derive(Clone, Debug)]
pub enum Role {
    /// Collects every change. `listen` is an address such as `0.0.0.0:7420`.
    Master { listen: String },
    /// Connects to the master at `master`, such as `192.168.1.10:7420`.
    Member { master: String },
}

#[derive(Clone, Debug)]
pub struct Config {
    pub folder: PathBuf,
    pub server_id: String,
    pub role: Role,
    /// Member only: the one-time code from the master. Used once, when there is no key yet.
    pub join_code: String,
}

impl Role {
    fn name(&self) -> &'static str {
        match self {
            Role::Master { .. } => "master",
            Role::Member { .. } => "member",
        }
    }
}

/// Every change the master has accepted, each with its position (`seq`).
#[derive(Default)]
struct Ledger {
    entries: Vec<(u64, Change)>,
    ids: HashSet<String>,
    file: Option<PathBuf>,
}

impl Ledger {
    fn open(path: PathBuf) -> Ledger {
        let mut ledger = Ledger::default();
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some((_, rest)) = line.split_once('\t') {
                    if let Some(change) = Change::parse(rest) {
                        let _ = ledger.insert(change, false);
                    }
                }
            }
        }
        ledger.file = Some(path);
        ledger
    }

    /// Adds a change, unless it is already here. With `save` it is on the disk first.
    fn insert(&mut self, change: Change, save: bool) -> std::io::Result<Option<u64>> {
        if self.ids.contains(&change.id()) {
            return Ok(None);
        }
        let seq = self.entries.len() as u64 + 1;
        if save {
            if let Some(path) = &self.file {
                append_line(path, &format!("{seq}\t{}", change.to_line()))?;
            }
        }
        self.ids.insert(change.id());
        self.entries.push((seq, change));
        Ok(Some(seq))
    }

    fn add(&mut self, change: Change) -> std::io::Result<Option<u64>> {
        self.insert(change, true)
    }

    fn max_seq(&self) -> u64 {
        self.entries.len() as u64
    }

    fn since(&self, seq: u64) -> Vec<(u64, Change)> {
        self.entries.iter().filter(|(s, _)| *s > seq).cloned().collect()
    }

    fn highest_number_from(&self, server: &str) -> u64 {
        self.entries
            .iter()
            .filter(|(_, c)| c.server == server)
            .map(|(_, c)| c.number)
            .max()
            .unwrap_or(0)
    }

    fn changes_not_from(&self, server: &str) -> Vec<Change> {
        self.entries
            .iter()
            .filter(|(_, c)| c.server != server)
            .map(|(_, c)| c.clone())
            .collect()
    }
}

/// Runs until `stop` is set or a stop file appears. `bound` receives the address the master
/// listens on, which is useful when the port is 0.
pub fn run(
    config: Config,
    stop: Arc<AtomicBool>,
    bound: Option<Sender<SocketAddr>>,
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
        if info.is_fresh() && info.pid != std::process::id() {
            return Err(format!("A service is already running (process {})", info.pid));
        }
    }

    let status = Status::new(&config.folder, config.role.name(), &config.server_id);
    status.write("starting", "");
    let result = match config.role.clone() {
        Role::Master { listen } => run_master(&config, &listen, &stop, &status, bound),
        Role::Member { master } => run_member(&config, &master, &stop, &status),
    };
    match &result {
        Ok(()) => status.write("stopped", ""),
        Err(err) => status.write("error", err),
    }
    result
}

fn stopping(stop: &AtomicBool, status: &Status) -> bool {
    stop.load(Ordering::Relaxed) || status.stop_requested()
}

// ----- master -----

/// Remembers recent wrong join codes, so a guesser is slowed down.
#[derive(Default)]
struct FailLog(Mutex<Vec<Instant>>);

impl FailLog {
    const WINDOW: Duration = Duration::from_secs(60);
    const LIMIT: usize = 5;

    fn blocked(&self) -> bool {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|t| t.elapsed() < Self::WINDOW);
        list.len() >= Self::LIMIT
    }

    fn add(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(Instant::now());
    }
}

fn run_master(
    config: &Config,
    listen: &str,
    stop: &Arc<AtomicBool>,
    status: &Status,
    bound: Option<Sender<SocketAddr>>,
) -> Result<(), String> {
    let listener =
        TcpListener::bind(listen).map_err(|e| format!("Could not listen on {listen}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    if let (Some(tx), Ok(addr)) = (bound, listener.local_addr()) {
        let _ = tx.send(addr);
    }

    let ledger = Arc::new(Mutex::new(Ledger::open(
        share_dir(&config.folder).join("ledger.txt"),
    )));
    let allowed = Arc::new(Mutex::new(Allowed::load(&config.folder)));
    let fails = Arc::new(FailLog::default());
    let me = config.server_id.clone();
    let mut last_inbox = String::new();
    let mut last_status = Instant::now() - Duration::from_secs(10);
    let mut last_saved = String::new();

    loop {
        if stopping(stop, status) {
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }

        match listener.accept() {
            Ok((stream, _)) => {
                let ledger = Arc::clone(&ledger);
                let allowed = Arc::clone(&allowed);
                let fails = Arc::clone(&fails);
                let stop = Arc::clone(stop);
                let folder = config.folder.clone();
                let me = me.clone();
                thread::spawn(move || {
                    let _ = serve_member(stream, &ledger, &allowed, &fails, &folder, &stop, &me);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) => return Err(format!("Listening failed: {err}")),
        }

        // Requests from Arsenal, and the saved list of allowed servers.
        {
            let mut list = allowed.lock().map_err(|_| "Allowed list lock failed".to_string())?;
            let now = now_seconds();
            for command in commands::take(&config.folder) {
                match command {
                    Command::Add(name) => {
                        // A refused name shows nowhere else, so Arsenal checks it first.
                        let _ = list.add_code(&name, now);
                    }
                    Command::Remove(name) => {
                        list.remove(&name);
                    }
                }
            }
            list.purge(now);
            let text = list.to_text();
            if text != last_saved && list.save(&config.folder).is_ok() {
                last_saved = text;
            }
        }

        // This server's own changes go straight into the ledger.
        {
            let mut ledger = ledger.lock().map_err(|_| "Ledger lock failed".to_string())?;
            let known = ledger.highest_number_from(&me);
            for change in read_outbox(&config.folder, &me) {
                // A change that could not be saved is tried again, and so are the ones after it.
                if change.number > known && ledger.add(change).is_err() {
                    break;
                }
            }
            let confirmed = ledger.highest_number_from(&me);
            let text = inbox_text(confirmed, &ledger.changes_not_from(&me));
            if text != last_inbox && write_inbox(&config.folder, &text).is_ok() {
                last_inbox = text;
            }
        }

        if last_status.elapsed() >= Duration::from_secs(2) {
            let count = ledger.lock().map(|l| l.max_seq()).unwrap_or(0);
            status.write("listening", &format!("{count} changes stored"));
            last_status = Instant::now();
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// One member's connection to the master. The member speaks first, either to join with a
/// one-time code (`JOIN`) or to start a session with its key (`HELLO`).
fn serve_member(
    stream: TcpStream,
    ledger: &Arc<Mutex<Ledger>>,
    allowed: &Arc<Mutex<Allowed>>,
    fails: &Arc<FailLog>,
    folder: &Path,
    stop: &AtomicBool,
    me: &str,
) -> std::io::Result<()> {
    let mut conn = LineConn::new(stream)?;

    let started = Instant::now();
    let first = loop {
        if stop.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(10) {
            return Ok(());
        }
        if let Some(line) = conn.recv()? {
            break line;
        }
    };
    let fields: Vec<&str> = first.split('\t').collect();

    if fields.len() == 3 && fields[0] == "JOIN" {
        let (name, code) = (fields[1], fields[2]);
        if fails.blocked() {
            return conn.send("DENIED\tToo many wrong codes. Wait a minute");
        }
        let key = {
            let mut list = allowed.lock().map_err(lock_error)?;
            let key = if name == me {
                None
            } else {
                list.redeem(code, name, now_seconds())
            };
            if key.is_some() {
                let _ = list.save(folder);
            }
            key
        };
        return match key {
            Some(key) => conn.send(&format!("JOINED\t{key}")),
            None => {
                fails.add();
                conn.send("DENIED\tThe code was not accepted")
            }
        };
    }

    if !(fields.len() == 4 && fields[0] == "HELLO") {
        return Ok(());
    }
    let (member, key) = (fields[1].to_string(), fields[3].to_string());
    let mut sent_seq = fields[2].parse::<u64>().unwrap_or(0);
    if member == me || !allowed.lock().map_err(lock_error)?.verify(&member, &key) {
        fails.add();
        return conn.send("DENIED\tThis server is not on the list");
    }

    {
        let ledger = ledger.lock().map_err(lock_error)?;
        // A member that is ahead of this master (the master came back from an old backup)
        // gets everything again. It ignores what it already has.
        if sent_seq > ledger.max_seq() {
            sent_seq = 0;
        }
        conn.send(&format!(
            "OK\t{}\t{}",
            ledger.max_seq(),
            ledger.highest_number_from(&member)
        ))?;
    }

    let mut last_check = Instant::now() - Duration::from_secs(5);
    while !stop.load(Ordering::Relaxed) {
        // Once a second: still on the list? Note that it is online.
        if last_check.elapsed() >= Duration::from_secs(1) {
            let mut list = allowed.lock().map_err(lock_error)?;
            if !list.verify(&member, &key) {
                drop(list);
                return conn.send("DENIED\tThis server was removed from the list");
            }
            list.touch(&member, now_seconds());
            last_check = Instant::now();
        }
        if let Some(line) = conn.recv()? {
            if let Some(rest) = line.strip_prefix("PUSH\t") {
                if let Some(change) = Change::parse(rest) {
                    if change.server == member {
                        let id = change.id();
                        ledger.lock().map_err(lock_error)?.add(change)?;
                        conn.send(&format!("ACK\t{id}"))?;
                    }
                }
            }
        }
        let news = ledger.lock().map_err(lock_error)?.since(sent_seq);
        for (seq, change) in news {
            if change.server != member {
                conn.send(&format!("CHANGE\t{seq}\t{}", change.to_line()))?;
            }
            sent_seq = seq;
        }
    }
    Ok(())
}

fn lock_error<T>(_: T) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Other, "lock failed")
}

// ----- member -----

fn run_member(
    config: &Config,
    master: &str,
    stop: &Arc<AtomicBool>,
    status: &Status,
) -> Result<(), String> {
    let mut received: Vec<(u64, Change)> = Vec::new();
    let mut own = read_own(&config.folder, &config.server_id);
    let mut confirmed = 0u64;
    let mut last_inbox = String::new();

    // The inbox file tells Pesticide that Arsenal is present, so it exists from the start.
    let first = inbox_text(0, &[]);
    if !config.folder.join(INBOX).exists() {
        write_inbox(&config.folder, &first).map_err(|e| format!("Could not write the inbox: {e}"))?;
        last_inbox = first;
    }

    loop {
        if stopping(stop, status) {
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }
        match read_key(&config.folder) {
            None if config.join_code.trim().is_empty() => {
                status.write("needs code", "Enter the join code from the master");
            }
            None => {
                status.write("joining", master);
                match join(master, &config.server_id, config.join_code.trim()) {
                    Ok(key) => match fs::write(key_path(&config.folder), format!("{key}\n")) {
                        Ok(()) => status.write("joined", "Joined. Connecting"),
                        Err(err) => status.write("error", &format!("Could not save the key: {err}")),
                    },
                    Err(err) => status.write("denied", &err.to_string()),
                }
            }
            Some(key) => {
                status.write("connecting", master);
                match connect(master) {
                    Ok(stream) => {
                        let outcome = member_session(
                            config,
                            &key,
                            stream,
                            stop,
                            status,
                            &mut received,
                            &mut own,
                            &mut confirmed,
                            &mut last_inbox,
                        );
                        if let Err(err) = outcome {
                            status.write("disconnected", &err.to_string());
                        }
                    }
                    Err(err) => status.write("disconnected", &format!("{master}: {err}")),
                }
            }
        }
        // Wait before trying again, but notice a stop request quickly.
        for _ in 0..15 {
            if stopping(stop, status) {
                stop.store(true, Ordering::Relaxed);
                return Ok(());
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Every change this member has sent. A master that comes back from an old backup gets them again.
fn own_path(folder: &Path) -> PathBuf {
    share_dir(folder).join("own.txt")
}

fn read_own(folder: &Path, server_id: &str) -> Vec<Change> {
    fs::read_to_string(own_path(folder))
        .unwrap_or_default()
        .lines()
        .filter_map(Change::parse)
        .filter(|c| c.server == server_id)
        .collect()
}

fn key_path(folder: &Path) -> PathBuf {
    share_dir(folder).join("member.key")
}

fn read_key(folder: &Path) -> Option<String> {
    let text = fs::read_to_string(key_path(folder)).ok()?;
    let key = text.trim().to_string();
    (!key.is_empty()).then_some(key)
}

/// Joins the group with a one-time code and returns the key the master gives this server.
fn join(master: &str, server_id: &str, code: &str) -> std::io::Result<String> {
    let mut conn = LineConn::new(connect(master)?)?;
    conn.send(&format!("JOIN\t{server_id}\t{code}"))?;
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(10) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "The master did not answer",
            ));
        }
        if let Some(line) = conn.recv()? {
            return match line.split_once('\t') {
                Some(("JOINED", key)) if !key.is_empty() => Ok(key.to_string()),
                Some(("DENIED", why)) => Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    why.to_string(),
                )),
                _ => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Unexpected answer from the master",
                )),
            };
        }
    }
}

fn connect(master: &str) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "address not found");
    for addr in master.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err,
        }
    }
    Err(last)
}

#[allow(clippy::too_many_arguments)]
fn member_session(
    config: &Config,
    key: &str,
    stream: TcpStream,
    stop: &Arc<AtomicBool>,
    status: &Status,
    received: &mut Vec<(u64, Change)>,
    own: &mut Vec<Change>,
    confirmed: &mut u64,
    last_inbox: &mut String,
) -> std::io::Result<()> {
    let mut conn = LineConn::new(stream)?;
    let last_seq = received.iter().map(|(s, _)| *s).max().unwrap_or(0);
    conn.send(&format!("HELLO\t{}\t{last_seq}\t{key}", config.server_id))?;

    let started = Instant::now();
    let mut pushed = loop {
        if stop.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(10) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "The master did not answer",
            ));
        }
        if let Some(line) = conn.recv()? {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() == 3 && fields[0] == "OK" {
                break fields[2].parse::<u64>().unwrap_or(0);
            }
            if fields[0] == "DENIED" {
                // The key no longer works, so a new join code is needed.
                let _ = fs::remove_file(key_path(&config.folder));
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    fields.get(1).copied().unwrap_or("Not allowed").to_string(),
                ));
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Unexpected answer from the master",
            ));
        }
    };
    *confirmed = (*confirmed).max(pushed);
    status.write("connected", "");
    let mut last_status = Instant::now();

    loop {
        if stopping(stop, status) {
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }

        while let Some(line) = conn.recv()? {
            let fields: Vec<&str> = line.splitn(3, '\t').collect();
            match fields.as_slice() {
                ["CHANGE", seq, rest] => {
                    if let (Ok(seq), Some(change)) = (seq.parse::<u64>(), Change::parse(rest)) {
                        if !received.iter().any(|(_, c)| c.id() == change.id()) {
                            received.push((seq, change));
                        }
                    }
                }
                ["DENIED", why] => {
                    let _ = fs::remove_file(key_path(&config.folder));
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        why.to_string(),
                    ));
                }
                ["ACK", id] => {
                    if let Some(number) = id
                        .rsplit_once('-')
                        .and_then(|(server, n)| (server == config.server_id).then_some(n))
                        .and_then(|n| n.parse::<u64>().ok())
                    {
                        *confirmed = (*confirmed).max(number);
                    }
                }
                _ => {}
            }
        }

        let saved = own.iter().map(|c| c.number).max().unwrap_or(0);
        for change in read_outbox(&config.folder, &config.server_id) {
            if change.number > saved {
                append_line(&own_path(&config.folder), &change.to_line())?;
                own.push(change);
            }
        }
        for change in own.iter() {
            if change.number > pushed {
                conn.send(&format!("PUSH\t{}", change.to_line()))?;
                pushed = change.number;
            }
        }

        let changes: Vec<Change> = received.iter().map(|(_, c)| c.clone()).collect();
        let text = inbox_text(*confirmed, &changes);
        if text != *last_inbox && write_inbox(&config.folder, &text).is_ok() {
            *last_inbox = text;
        }

        if last_status.elapsed() >= Duration::from_secs(2) {
            status.write("connected", &format!("{} changes received", received.len()));
            last_status = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::OUTBOX;
    use crate::allowed::Allowed;
    use std::path::Path;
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

    #[test]
    fn the_ledger_ignores_a_change_it_already_has() {
        let mut ledger = Ledger::default();
        assert_eq!(ledger.add(ban("A", 1, 5, "BAN", "p")).unwrap(), Some(1));
        assert_eq!(ledger.add(ban("A", 1, 5, "BAN", "p")).unwrap(), None);
        assert_eq!(ledger.add(ban("A", 2, 6, "BAN", "q")).unwrap(), Some(2));
        assert_eq!(ledger.highest_number_from("A"), 2);
        assert_eq!(ledger.since(1).len(), 1);
    }

    #[test]
    fn a_missing_folder_is_an_error_and_creates_nothing() {
        let dir = std::env::temp_dir().join("arsenal-share-does-not-exist");
        let config = Config {
            folder: dir.clone(),
            server_id: "S".into(),
            role: Role::Master { listen: "127.0.0.1:0".into() },
            join_code: String::new(),
        };
        let result = run(config, Arc::new(AtomicBool::new(false)), None);
        assert!(result.is_err());
        assert!(!dir.exists());
    }

    /// Starts a service in a thread. Returns its stop flag and handle.
    fn start(config: Config) -> (Arc<AtomicBool>, thread::JoinHandle<Result<(), String>>) {
        let stop = Arc::new(AtomicBool::new(false));
        let run_stop = Arc::clone(&stop);
        (stop, thread::spawn(move || run(config, run_stop, None)))
    }

    fn start_master(dir: &Path, listen: &str) -> (Arc<AtomicBool>, thread::JoinHandle<Result<(), String>>, SocketAddr) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let run_stop = Arc::clone(&stop);
        let config = Config {
            folder: dir.to_path_buf(),
            server_id: "M".into(),
            role: Role::Master { listen: listen.into() },
            join_code: String::new(),
        };
        let handle = thread::spawn(move || run(config, run_stop, Some(tx)));
        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        (stop, handle, addr)
    }

    fn join_member(master_dir: &Path, member_dir: &Path, name: &str, addr: SocketAddr)
        -> (Arc<AtomicBool>, thread::JoinHandle<Result<(), String>>)
    {
        commands::send(master_dir, &Command::Add(name.into())).unwrap();
        assert!(wait_for(|| Allowed::load(master_dir).codes.iter().any(|c| c.name == name)));
        let code = Allowed::load(master_dir)
            .codes
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .code
            .clone();
        start(Config {
            folder: member_dir.to_path_buf(),
            server_id: name.into(),
            role: Role::Member { master: addr.to_string() },
            join_code: code,
        })
    }

    #[test]
    fn changes_made_while_the_master_is_offline_arrive_when_it_returns() {
        let master_dir = temp_folder("off-master");
        let member_dir = temp_folder("off-member");
        let other_dir = temp_folder("off-other");

        let (m_stop, m_handle, addr) = start_master(&master_dir, "127.0.0.1:0");
        let (n_stop, n_handle) = join_member(&master_dir, &member_dir, "N", addr);
        let (o_stop, o_handle) = join_member(&master_dir, &other_dir, "O", addr);
        assert!(wait_for(|| inbox(&member_dir).starts_with("Version; ")));

        // The master goes offline. Server N bans a player in the meantime.
        m_stop.store(true, Ordering::Relaxed);
        m_handle.join().unwrap().unwrap();
        write_outbox(&member_dir, &[ban("N", 1, 500, "BAN", "player-x")]);
        thread::sleep(Duration::from_millis(500));
        assert!(!inbox(&other_dir).contains("player-x"));

        // The master returns on the same address. Everyone gets the ban.
        let (m2_stop, m2_handle, _) = start_master(&master_dir, &addr.to_string());
        assert!(wait_for(|| inbox(&other_dir).contains("player-x")), "other: {}", inbox(&other_dir));
        assert!(wait_for(|| inbox(&master_dir).contains("player-x")));

        for stop in [&m2_stop, &n_stop, &o_stop] {
            stop.store(true, Ordering::Relaxed);
        }
        m2_handle.join().unwrap().unwrap();
        n_handle.join().unwrap().unwrap();
        o_handle.join().unwrap().unwrap();
        for dir in [master_dir, member_dir, other_dir] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_master_restored_from_an_old_backup_still_reaches_everyone() {
        let master_dir = temp_folder("old-master");
        let member_dir = temp_folder("old-member");

        write_outbox(&master_dir, &[ban("M", 1, 10, "BAN", "player-1"), ban("M", 2, 20, "BAN", "player-2")]);
        let (m_stop, m_handle, addr) = start_master(&master_dir, "127.0.0.1:0");
        let (n_stop, n_handle) = join_member(&master_dir, &member_dir, "N", addr);
        assert!(wait_for(|| inbox(&member_dir).contains("player-2")));

        // The master goes down and its ledger is put back to an older copy with one change fewer.
        m_stop.store(true, Ordering::Relaxed);
        m_handle.join().unwrap().unwrap();
        let ledger_path = master_dir.join("Share").join("ledger.txt");
        let first_line = fs::read_to_string(&ledger_path).unwrap().lines().next().unwrap().to_string();
        fs::write(&ledger_path, format!("{first_line}\n")).unwrap();

        // A new change is made on the master. It takes the place the member already has.
        write_outbox(&master_dir, &[ban("M", 2, 20, "BAN", "player-2"), ban("M", 3, 30, "BAN", "player-3")]);
        let (m2_stop, m2_handle, _) = start_master(&master_dir, &addr.to_string());
        assert!(wait_for(|| inbox(&member_dir).contains("player-3")), "member: {}", inbox(&member_dir));

        m2_stop.store(true, Ordering::Relaxed);
        n_stop.store(true, Ordering::Relaxed);
        m2_handle.join().unwrap().unwrap();
        n_handle.join().unwrap().unwrap();
        fs::remove_dir_all(master_dir).unwrap();
        fs::remove_dir_all(member_dir).unwrap();
    }

    #[test]
    fn a_restored_master_gets_changes_pesticide_has_already_deleted() {
        let master_dir = temp_folder("gone-master");
        let member_dir = temp_folder("gone-member");
        let (m_stop, m_handle, addr) = start_master(&master_dir, "127.0.0.1:0");
        let (n_stop, n_handle) = join_member(&master_dir, &member_dir, "N", addr);
        write_outbox(&member_dir, &[ban("N", 1, 10, "BAN", "player-1"), ban("N", 2, 20, "BAN", "player-2")]);
        assert!(wait_for(|| inbox(&member_dir).contains("Received; 2\n")));

        // Pesticide deletes what is confirmed. Then everything goes down, and the master loses both.
        write_outbox(&member_dir, &[]);
        for stop in [&m_stop, &n_stop] {
            stop.store(true, Ordering::Relaxed);
        }
        m_handle.join().unwrap().unwrap();
        n_handle.join().unwrap().unwrap();
        fs::remove_file(master_dir.join("Share").join("ledger.txt")).unwrap();
        fs::remove_file(master_dir.join(INBOX)).unwrap();

        let (m_stop, m_handle, addr) = start_master(&master_dir, "127.0.0.1:0");
        let (n_stop, n_handle) = start(Config {
            folder: member_dir.clone(),
            server_id: "N".into(),
            role: Role::Member { master: addr.to_string() },
            join_code: String::new(),
        });
        assert!(wait_for(|| {
            let text = inbox(&master_dir);
            text.contains("Ban; N-1;") && text.contains("Ban; N-2;")
        }));

        m_stop.store(true, Ordering::Relaxed);
        n_stop.store(true, Ordering::Relaxed);
        m_handle.join().unwrap().unwrap();
        n_handle.join().unwrap().unwrap();
        fs::remove_dir_all(master_dir).unwrap();
        fs::remove_dir_all(member_dir).unwrap();
    }

    #[test]
    fn a_change_that_cannot_be_saved_is_not_accepted() {
        let dir = temp_folder("nosave");
        // A folder in place of the file cannot be written to.
        let mut ledger = Ledger { file: Some(dir.clone()), ..Ledger::default() };
        assert!(ledger.add(ban("A", 1, 5, "BAN", "p")).is_err());
        assert_eq!(ledger.highest_number_from("A"), 0);
        ledger.file = Some(dir.join("ledger.txt"));
        assert_eq!(ledger.add(ban("A", 1, 5, "BAN", "p")).unwrap(), Some(1));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_wrong_code_is_refused_and_five_wrong_codes_slow_a_guesser() {
        let master_dir = temp_folder("guess-master");
        let member_dir = temp_folder("guess-member");
        let (m_stop, m_handle, addr) = start_master(&master_dir, "127.0.0.1:0");
        commands::send(&master_dir, &Command::Add("N".into())).unwrap();
        assert!(wait_for(|| !Allowed::load(&master_dir).codes.is_empty()));
        let real = Allowed::load(&master_dir).codes[0].code.clone();

        let at = addr.to_string();
        for _ in 0..5 {
            let err = join(&at, "N", "AAAA-AAAA").unwrap_err();
            assert!(err.to_string().contains("not accepted"), "{err}");
        }
        // Even the right code is refused during the wait.
        let err = join(&at, "N", &real).unwrap_err();
        assert!(err.to_string().contains("Too many"), "{err}");
        // And a code for another name never works.
        assert!(Allowed::load(&master_dir).servers.is_empty());
        m_stop.store(true, Ordering::Relaxed);
        m_handle.join().unwrap().unwrap();
        fs::remove_dir_all(master_dir).unwrap();
        fs::remove_dir_all(member_dir).unwrap();
    }

    #[test]
    fn a_ban_on_one_server_reaches_the_other_and_back() {
        let master_dir = temp_folder("master");
        let member_dir = temp_folder("member");
        let stop = Arc::new(AtomicBool::new(false));

        // The master and the member each have a ban waiting in their outbox.
        write_outbox(&master_dir, &[ban("M", 1, 100, "BAN", "player-a")]);
        write_outbox(&member_dir, &[ban("N", 1, 200, "BAN", "player-b")]);

        let (tx, rx) = mpsc::channel();
        let master_config = Config {
            folder: master_dir.clone(),
            server_id: "M".into(),
            role: Role::Master { listen: "127.0.0.1:0".into() },
            join_code: String::new(),
        };
        let master_stop = Arc::clone(&stop);
        let master = thread::spawn(move || run(master_config, master_stop, Some(tx)));
        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // The master creates a one-time code for N, the way Arsenal asks for it.
        commands::send(&master_dir, &Command::Add("N".into())).unwrap();
        assert!(wait_for(|| !Allowed::load(&master_dir).codes.is_empty()));
        let code = Allowed::load(&master_dir).codes[0].code.clone();

        let member_config = Config {
            folder: member_dir.clone(),
            server_id: "N".into(),
            role: Role::Member { master: addr.to_string() },
            join_code: code.clone(),
        };
        let member_stop = Arc::new(AtomicBool::new(false));
        let member_stop_run = Arc::clone(&member_stop);
        let member = thread::spawn(move || run(member_config, member_stop_run, None));

        assert!(
            wait_for(|| inbox(&member_dir).contains("player-a")),
            "member inbox: {}",
            inbox(&member_dir)
        );
        assert!(
            wait_for(|| inbox(&master_dir).contains("player-b")),
            "master inbox: {}",
            inbox(&master_dir)
        );
        // The master confirms the member's change, so Pesticide can drop it from its outbox.
        assert!(wait_for(|| inbox(&member_dir).contains("Received; 1\n")));
        // A change never comes back to the server it came from.
        assert!(!inbox(&member_dir).contains("player-b"));
        assert!(!inbox(&master_dir).contains("player-a"));

        // A later un-ban from the member replaces the master's view of that ban.
        let unban = ban("N", 2, 300, "UNBAN", "player-b");
        write_outbox(&member_dir, &[ban("N", 1, 200, "BAN", "player-b"), unban.clone()]);
        assert!(wait_for(|| {
            let text = inbox(&master_dir);
            text.contains("Un-ban; N-2;") && !text.contains("\nBan; ")
        }));

        // The code worked once: the server is on the list, online, and the code is gone.
        let list = Allowed::load(&master_dir);
        assert_eq!(list.servers.len(), 1);
        assert!(list.codes.is_empty());
        assert!(member_dir.join("Share").join("member.key").is_file());

        // Removing the server on the master cuts it off and deletes its key.
        commands::send(&master_dir, &Command::Remove("N".into())).unwrap();
        assert!(wait_for(|| !member_dir.join("Share").join("member.key").exists()));
        assert!(wait_for(|| {
            StatusInfo::read(&member_dir).is_some_and(|i| i.state == "denied" || i.state == "disconnected" || i.state == "needs code" || i.state == "joining")
        }));
        assert!(Allowed::load(&master_dir).servers.is_empty());

        stop.store(true, Ordering::Relaxed);
        member_stop.store(true, Ordering::Relaxed);
        assert!(master.join().unwrap().is_ok());
        assert!(member.join().unwrap().is_ok());
        fs::remove_dir_all(master_dir).unwrap();
        fs::remove_dir_all(member_dir).unwrap();
    }
}
