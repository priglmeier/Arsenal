//! The master and the member.
//!
//! Both work from the same two files in the server's Pesticide folder. The master also keeps
//! the ledger: every change it has accepted, in the order it received them.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::change::Change;
use crate::files::{inbox_text, read_outbox, share_dir, write_inbox, INBOX};
use crate::net::LineConn;
use crate::status::{Status, StatusInfo};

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
                        ledger.insert(change, false);
                    }
                }
            }
        }
        ledger.file = Some(path);
        ledger
    }

    fn insert(&mut self, change: Change, save: bool) -> Option<u64> {
        if !self.ids.insert(change.id()) {
            return None;
        }
        let seq = self.entries.len() as u64 + 1;
        if save {
            if let Some(path) = &self.file {
                if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(file, "{seq}\t{}", change.to_line());
                }
            }
        }
        self.entries.push((seq, change));
        Some(seq)
    }

    fn add(&mut self, change: Change) -> Option<u64> {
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
    let me = config.server_id.clone();
    let mut last_inbox = String::new();
    let mut last_status = Instant::now() - Duration::from_secs(10);

    loop {
        if stopping(stop, status) {
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }

        match listener.accept() {
            Ok((stream, _)) => {
                let ledger = Arc::clone(&ledger);
                let stop = Arc::clone(stop);
                let me = me.clone();
                thread::spawn(move || {
                    let _ = serve_member(stream, &ledger, &stop, &me);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) => return Err(format!("Listening failed: {err}")),
        }

        // This server's own changes go straight into the ledger.
        {
            let mut ledger = ledger.lock().map_err(|_| "Ledger lock failed".to_string())?;
            let known = ledger.highest_number_from(&me);
            for change in read_outbox(&config.folder) {
                if change.server == me && change.number > known {
                    ledger.add(change);
                }
            }
            let confirmed = ledger.highest_number_from(&me);
            let text = inbox_text(confirmed, ledger.max_seq(), &ledger.changes_not_from(&me));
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

/// One member's connection to the master.
fn serve_member(
    stream: TcpStream,
    ledger: &Arc<Mutex<Ledger>>,
    stop: &AtomicBool,
    me: &str,
) -> std::io::Result<()> {
    let mut conn = LineConn::new(stream)?;

    // The member speaks first.
    let started = Instant::now();
    let (member, mut sent_seq) = loop {
        if stop.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(10) {
            return Ok(());
        }
        if let Some(line) = conn.recv()? {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() == 3 && fields[0] == "HELLO" && !fields[1].is_empty() {
                break (fields[1].to_string(), fields[2].parse::<u64>().unwrap_or(0));
            }
            return Ok(());
        }
    };
    if member == me {
        return Ok(());
    }

    {
        let ledger = ledger.lock().map_err(lock_error)?;
        conn.send(&format!(
            "OK\t{}\t{}",
            ledger.max_seq(),
            ledger.highest_number_from(&member)
        ))?;
    }

    while !stop.load(Ordering::Relaxed) {
        if let Some(line) = conn.recv()? {
            if let Some(rest) = line.strip_prefix("PUSH\t") {
                if let Some(change) = Change::parse(rest) {
                    if change.server == member {
                        let id = change.id();
                        ledger.lock().map_err(lock_error)?.add(change);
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
    let mut confirmed = 0u64;
    let mut last_inbox = String::new();

    // The inbox file tells Pesticide that Arsenal is present, so it exists from the start.
    let first = inbox_text(0, 0, &[]);
    if !config.folder.join(INBOX).exists() {
        write_inbox(&config.folder, &first).map_err(|e| format!("Could not write the inbox: {e}"))?;
        last_inbox = first;
    }

    loop {
        if stopping(stop, status) {
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }
        status.write("connecting", master);
        match connect(master) {
            Ok(stream) => {
                let outcome = member_session(
                    config,
                    stream,
                    stop,
                    status,
                    &mut received,
                    &mut confirmed,
                    &mut last_inbox,
                );
                if let Err(err) = outcome {
                    status.write("disconnected", &err.to_string());
                }
            }
            Err(err) => status.write("disconnected", &format!("{master}: {err}")),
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

fn member_session(
    config: &Config,
    stream: TcpStream,
    stop: &Arc<AtomicBool>,
    status: &Status,
    received: &mut Vec<(u64, Change)>,
    confirmed: &mut u64,
    last_inbox: &mut String,
) -> std::io::Result<()> {
    let mut conn = LineConn::new(stream)?;
    let last_seq = received.iter().map(|(s, _)| *s).max().unwrap_or(0);
    conn.send(&format!("HELLO\t{}\t{last_seq}", config.server_id))?;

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
                        if !received.iter().any(|(s, _)| *s == seq) {
                            received.push((seq, change));
                        }
                    }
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

        for change in read_outbox(&config.folder) {
            if change.server == config.server_id && change.number > pushed {
                conn.send(&format!("PUSH\t{}", change.to_line()))?;
                pushed = change.number;
            }
        }

        let seq = received.iter().map(|(s, _)| *s).max().unwrap_or(0);
        let changes: Vec<Change> = received.iter().map(|(_, c)| c.clone()).collect();
        let text = inbox_text(*confirmed, seq, &changes);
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
            time,
            kind: kind.into(),
            player_id: player.into(),
            player_name: "N".into(),
            admin: "A".into(),
            reason: "R".into(),
            length: "0".into(),
        }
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
        assert_eq!(ledger.add(ban("A", 1, 5, "BAN", "p")), Some(1));
        assert_eq!(ledger.add(ban("A", 1, 5, "BAN", "p")), None);
        assert_eq!(ledger.add(ban("A", 2, 6, "BAN", "q")), Some(2));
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
        };
        let result = run(config, Arc::new(AtomicBool::new(false)), None);
        assert!(result.is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn a_ban_on_one_server_reaches_the_other_and_back() {
        let master_dir = temp_folder("master");
        let member_dir = temp_folder("member");
        let stop = Arc::new(AtomicBool::new(false));

        // The master and the member each have a ban waiting in their outbox.
        fs::write(
            master_dir.join(OUTBOX),
            format!("{}\n", ban("M", 1, 100, "BAN", "player-a").to_line()),
        )
        .unwrap();
        fs::write(
            member_dir.join(OUTBOX),
            format!("{}\n", ban("N", 1, 200, "BAN", "player-b").to_line()),
        )
        .unwrap();

        let (tx, rx) = mpsc::channel();
        let master_config = Config {
            folder: master_dir.clone(),
            server_id: "M".into(),
            role: Role::Master { listen: "127.0.0.1:0".into() },
        };
        let master_stop = Arc::clone(&stop);
        let master = thread::spawn(move || run(master_config, master_stop, Some(tx)));
        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let member_config = Config {
            folder: member_dir.clone(),
            server_id: "N".into(),
            role: Role::Member { master: addr.to_string() },
        };
        let member_stop = Arc::clone(&stop);
        let member = thread::spawn(move || run(member_config, member_stop, None));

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
        assert!(wait_for(|| inbox(&member_dir).contains("#CONFIRMED\t1")));
        // A change never comes back to the server it came from.
        assert!(!inbox(&member_dir).contains("player-b"));
        assert!(!inbox(&master_dir).contains("player-a"));

        // A later un-ban from the member replaces the master's view of that ban.
        let unban = ban("N", 2, 300, "UNBAN", "player-b");
        fs::write(
            member_dir.join(OUTBOX),
            format!(
                "{}\n{}\n",
                ban("N", 1, 200, "BAN", "player-b").to_line(),
                unban.to_line()
            ),
        )
        .unwrap();
        assert!(wait_for(|| {
            let text = inbox(&master_dir);
            text.contains("UNBAN") && !text.contains("\tBAN\tplayer-b")
        }));

        stop.store(true, Ordering::Relaxed);
        assert!(master.join().unwrap().is_ok());
        assert!(member.join().unwrap().is_ok());
        fs::remove_dir_all(master_dir).unwrap();
        fs::remove_dir_all(member_dir).unwrap();
    }
}
