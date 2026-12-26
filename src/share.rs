//! Sharing with other servers: starts and stops it, and reads what it is doing.
//!
//! The sharing runs in threads inside Arsenal. Once it was set up it always starts with Arsenal,
//! and it stops when Arsenal closes. Stop lasts until then. Changes from that time are sent the next time it runs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use arsenal_share::allowed::{self, Allowed};
use arsenal_share::backup::{self, Backup};
use arsenal_share::commands::{self, Command as ShareCommand};
use arsenal_share::group::{port_of, Saved};
use arsenal_share::service::{self, Config, Role, Timing};
use arsenal_share::status::StatusInfo;

use crate::settings::{ShareRole, ShareSettings};

/// The folder in `<-profile>/profile` where Pesticide keeps its files.
const PESTICIDE_DIR: &str = "Pesticide";

/// How often the status file is read.
const POLL_EVERY: Duration = Duration::from_millis(1000);

/// How often a start is tried again.
const RESUME_EVERY: Duration = Duration::from_secs(5);

/// The running sharing, and what the Pesticide tab shows about it.
#[derive(Default)]
pub struct ShareControl {
    /// The latest status, while the sharing runs.
    pub info: Option<StatusInfo>,
    /// The master's list of allowed servers and waiting join codes, as last read.
    pub servers: Allowed,
    /// The backups in the Pesticide folder, newest first.
    pub backups: Vec<Backup>,
    last_poll: Option<Instant>,
    /// The thread, and the flag that stops it.
    worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    /// The settings and folder it was started with.
    started_with: Option<(ShareSettings, PathBuf)>,
    /// Stop was clicked, so it does not start by itself until Arsenal starts again.
    is_held: bool,
    last_resume: Option<Instant>,
    /// Why it could not start by itself.
    pub resume_error: Option<String>,
}

/// The Pesticide folder: the one chosen in the tab, or `<-profile>/profile/Pesticide` when that
/// folder exists. Arsenal never creates it.
pub fn effective_folder(settings: &ShareSettings, profile_arg: Option<&Path>) -> Option<PathBuf> {
    let chosen = settings.folder.trim();
    if !chosen.is_empty() {
        return Some(PathBuf::from(chosen));
    }
    let default = profile_arg?.join("profile").join(PESTICIDE_DIR);
    default.is_dir().then_some(default)
}

impl ShareControl {
    /// Reads the status file, at most once a second.
    pub fn poll(&mut self, folder: Option<&Path>) {
        if self
            .last_poll
            .is_some_and(|at| at.elapsed() < POLL_EVERY)
        {
            return;
        }
        self.last_poll = Some(Instant::now());
        let is_running = self.is_running();
        self.info = folder
            .and_then(StatusInfo::read)
            .filter(|info| is_running && info.pid == std::process::id() && info.state != "stopped");
        self.backups = folder.map(backup::list).unwrap_or_default();
        // The file is replaced while it is read now and then; keep the last good copy then.
        if let Some(dir) = folder {
            let path = arsenal_share::files::share_dir(dir).join(allowed::SERVERS_FILE);
            if let Ok(text) = std::fs::read_to_string(path) {
                self.servers = Allowed::parse(&text);
            }
        }
    }

    /// Asks the master service to create a one-time join code for a new server.
    pub fn add_server(&mut self, folder: &Path, name: &str) -> Result<()> {
        let name = name.trim();
        if name.contains(['.', ':']) {
            bail!("Enter the other server's name, not its address");
        }
        if !allowed::valid_name(name) {
            bail!("A server name may use letters, digits, dashes, and underscores");
        }
        if self.servers.servers.iter().any(|s| s.name == name) {
            bail!("{name} is already on the list");
        }
        commands::send(folder, &ShareCommand::Add(name.to_string()))
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// Takes a server off the list, or cancels its waiting join code.
    pub fn remove_server(&mut self, folder: &Path, name: &str) -> Result<()> {
        commands::send(folder, &ShareCommand::Remove(name.to_string()))
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// Chooses the Backup Master and the address the other servers reach it at.
    pub fn set_backup(&mut self, folder: &Path, name: &str, address: &str) -> Result<()> {
        if port_of(address).is_none() {
            bail!("Enter an address with a port, such as 192.168.1.11:7240");
        }
        commands::send(folder, &ShareCommand::Backup(name.to_string(), address.trim().to_string()))
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    pub fn clear_backup(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::NoBackup)
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// Asks for everything to be compared with every connected server now.
    pub fn sync(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::Sync)
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    pub fn back_up(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::Save)
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// Adds what is missing from this backup. Newer changes stay.
    pub fn restore(&mut self, folder: &Path, name: &str) -> Result<()> {
        commands::send(folder, &ShareCommand::Restore(name.to_string()))
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// Turns this Backup Master into the master.
    pub fn promote(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::Promote)
            .context("Could not send the request to the sharing")?;
        self.last_poll = None;
        Ok(())
    }

    /// True until it was asked to stop, also while it tries again after an error.
    pub fn is_running(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|(stop, thread)| !stop.load(Ordering::Relaxed) && !thread.is_finished())
    }

    /// It should run but does not, and the last try was a few seconds ago.
    pub fn is_resume_due(&self) -> bool {
        !self.is_held
            && !self.is_running()
            && self.last_resume.is_none_or(|at| at.elapsed() >= RESUME_EVERY)
    }

    /// Starts the sharing by itself when it was set up before: it was started once, or this
    /// server is in a group.
    pub fn resume(&mut self, settings: &ShareSettings, folder: Option<&Path>) {
        self.last_resume = Some(Instant::now());
        let is_set_up = settings.on || folder.is_some_and(|f| Saved::load(f).group.is_some());
        if !is_set_up {
            return;
        }
        let result = match folder {
            Some(folder) => self.start(settings, folder),
            None => Err(anyhow::anyhow!("The Pesticide folder was not found")),
        };
        let Err(err) = result else {
            return;
        };
        let text = format!("{err:#}");
        if self.resume_error.as_ref() != Some(&text) {
            if let Some(folder) = folder.filter(|f| f.is_dir()) {
                arsenal_share::log::Log::new(folder)
                    .error(&format!("Sharing did not start by itself; Reason: {text}"));
            }
            self.resume_error = Some(text);
        }
    }

    /// Asks the sharing to stop. It stops within a few seconds.
    pub fn stop(&mut self) {
        if let Some((stop, _)) = &self.worker {
            stop.store(true, Ordering::Relaxed);
        }
        self.is_held = true;
        self.last_poll = None;
    }

    /// Stops the sharing when Arsenal closes, and waits a moment so that it can finish.
    pub fn close(&mut self) {
        self.stop();
        if let Some((_, thread)) = self.worker.take() {
            let started = Instant::now();
            while !thread.is_finished() && started.elapsed() < Duration::from_secs(3) {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// Starts the sharing with these settings.
    pub fn start(&mut self, settings: &ShareSettings, folder: &Path) -> Result<()> {
        if !folder.is_dir() {
            bail!("The Pesticide folder does not exist: {}", folder.display());
        }
        if self.is_running() {
            return Ok(());
        }
        let config = share_config(settings, folder)?;
        let before = self.worker.take();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("sharing".into())
            .spawn(move || {
                // One that was just asked to stop finishes first.
                if let Some((_, thread)) = before {
                    let _ = thread.join();
                }
                service::keep_running(config, flag);
            })
            .context("Could not start the sharing")?;
        self.worker = Some((stop, thread));
        self.started_with = Some((settings.clone(), folder.to_path_buf()));
        self.is_held = false;
        self.resume_error = None;
        self.last_poll = None;
        Ok(())
    }

    /// Starts again with these settings. Nothing stops when they are not complete.
    pub fn restart(&mut self, settings: &ShareSettings, folder: &Path) -> Result<()> {
        share_config(settings, folder)?;
        self.stop();
        self.start(settings, folder)
    }

    /// It runs, but with other settings than these. The join code has its own button.
    pub fn is_outdated(&self, settings: &ShareSettings, folder: Option<&Path>) -> bool {
        let Some((old, old_folder)) = self.started_with.as_ref().filter(|_| self.is_running()) else {
            return false;
        };
        let address = |s: &ShareSettings| match s.role {
            ShareRole::Master => s.listen.trim().to_string(),
            ShareRole::Member => s.master.trim().to_string(),
        };
        Some(old_folder.as_path()) != folder
            || old.server_id.trim() != settings.server_id.trim()
            || old.role != settings.role
            || old.port.trim() != settings.port.trim()
            || address(old) != address(settings)
    }
}

/// `192.168.1.10` and `7240` become `192.168.1.10:7240`.
pub fn with_port(address: &str, port: &str) -> Result<String> {
    let (address, port) = (address.trim(), port.trim());
    if port.parse::<u16>().map_or(true, |p| p == 0) {
        bail!("Enter a port from 1 to 65535");
    }
    if address.contains(char::is_whitespace) {
        bail!("The address cannot contain spaces");
    }
    Ok(match address.contains(':') && !address.starts_with('[') {
        true => format!("[{address}]:{port}"),
        false => format!("{address}:{port}"),
    })
}

/// Checks the settings and turns them into what the sharing needs.
fn share_config(settings: &ShareSettings, folder: &Path) -> Result<Config> {
    let id = settings.server_id.trim();
    if id.is_empty() {
        bail!("Enter a name for this server first");
    }
    if !allowed::valid_name(id) {
        bail!("The server name may use letters, digits, dashes, and underscores, but no spaces");
    }
    let (role, join_code) = match settings.role {
        ShareRole::Master => {
            let listen = settings.listen.trim();
            if listen.is_empty() {
                bail!("Enter the address to listen on first");
            }
            (Role::Master { listen: with_port(listen, &settings.port)? }, String::new())
        }
        ShareRole::Member => {
            let master = settings.master.trim();
            if master.is_empty() {
                bail!("Enter the master's address first");
            }
            (Role::Member { master: with_port(master, &settings.port)? }, settings.code.trim().to_string())
        }
    };
    Ok(Config {
        folder: folder.to_path_buf(),
        server_id: id.to_string(),
        role,
        join_code,
        timing: Timing::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(role: ShareRole) -> ShareSettings {
        ShareSettings {
            folder: String::new(),
            server_id: "MSTP-1".into(),
            role,
            listen: "0.0.0.0".into(),
            master: "192.168.1.10".into(),
            port: "7240".into(),
            code: "K7QM-4XNP-R2TB".into(),
            on: false,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arsenal-share-ui-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_chosen_folder_wins_over_the_default() {
        let profile = temp_dir("chosen");
        std::fs::create_dir_all(profile.join("profile").join("Pesticide")).unwrap();
        let mut s = settings(ShareRole::Master);
        s.folder = "/somewhere/else".into();
        assert_eq!(
            effective_folder(&s, Some(&profile)),
            Some(PathBuf::from("/somewhere/else"))
        );
        std::fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn the_default_folder_is_used_only_when_it_exists() {
        let profile = temp_dir("default");
        let s = settings(ShareRole::Master);
        assert_eq!(effective_folder(&s, Some(&profile)), None);
        let pesticide = profile.join("profile").join("Pesticide");
        std::fs::create_dir_all(&pesticide).unwrap();
        assert_eq!(effective_folder(&s, Some(&profile)), Some(pesticide));
        assert_eq!(effective_folder(&s, None), None);
        std::fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn the_master_and_member_get_their_own_options() {
        let folder = Path::new("/p");
        let master = share_config(&settings(ShareRole::Master), folder).unwrap();
        assert!(matches!(master.role, Role::Master { listen } if listen == "0.0.0.0:7240"));
        assert!(master.join_code.is_empty());
        let member = share_config(&settings(ShareRole::Member), folder).unwrap();
        assert!(matches!(member.role, Role::Member { master } if master == "192.168.1.10:7240"));
        assert_eq!(member.join_code, "K7QM-4XNP-R2TB");
    }

    #[test]
    fn it_runs_inside_arsenal_and_stops_with_it() {
        let dir = temp_dir("inside");
        let mut s = settings(ShareRole::Master);
        // A port that is free right now.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        s.listen = "127.0.0.1".into();
        s.port = free.to_string();
        let mut control = ShareControl::default();
        control.start(&s, &dir).unwrap();
        let wait = |control: &mut ShareControl| {
            for _ in 0..100 {
                control.last_poll = None;
                control.poll(Some(&dir));
                if control.info.as_ref().is_some_and(|i| i.state == "listening") {
                    return true;
                }
                thread::sleep(Duration::from_millis(50));
            }
            false
        };
        assert!(wait(&mut control));
        // Stop and Start right after each other.
        control.stop();
        assert!(!control.is_running());
        control.start(&s, &dir).unwrap();
        assert!(wait(&mut control));
        // Changed settings are noticed, and used after a restart.
        assert!(!control.is_outdated(&s, Some(&dir)));
        s.server_id = "MSTP-2".into();
        assert!(control.is_outdated(&s, Some(&dir)));
        control.restart(&s, &dir).unwrap();
        assert!(!control.is_outdated(&s, Some(&dir)));
        assert!(wait(&mut control));
        control.close();
        assert_eq!(StatusInfo::read(&dir).unwrap().state, "stopped");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_starts_by_itself_as_soon_as_it_can() {
        let root = temp_dir("resume");
        let dir = root.join("Pesticide");
        let mut s = settings(ShareRole::Master);
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        s.listen = "127.0.0.1".into();
        s.port = free.to_string();
        let try_now = |control: &mut ShareControl, s: &ShareSettings| {
            control.last_resume = None;
            if control.is_resume_due() {
                control.resume(s, Some(&dir));
            }
            control.is_running()
        };
        // It was never set up.
        let mut control = ShareControl::default();
        assert!(!try_now(&mut control, &s) && control.resume_error.is_none());
        // The folder is not there yet, and later it is.
        s.on = true;
        assert!(!try_now(&mut control, &s) && control.resume_error.is_some());
        std::fs::create_dir_all(&dir).unwrap();
        assert!(try_now(&mut control, &s) && control.resume_error.is_none());
        for _ in 0..100 {
            if Saved::load(&dir).group.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        // Stop lasts until Arsenal starts again. The settings have lost that it was on.
        control.stop();
        assert!(!try_now(&mut control, &s));
        control.close();
        s.on = false;
        let mut control = ShareControl::default();
        assert!(try_now(&mut control, &s));
        control.close();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_address_in_place_of_a_name_is_refused_with_a_clear_message() {
        let mut control = ShareControl::default();
        let err = control.add_server(Path::new("/p"), "192.168.1.236:7420").unwrap_err();
        assert!(err.to_string().contains("name, not its address"));
    }

    #[test]
    fn missing_values_are_refused_with_a_clear_message() {
        let folder = Path::new("/p");
        let mut s = settings(ShareRole::Member);
        s.server_id.clear();
        assert!(share_config(&s, folder).unwrap_err().to_string().contains("name"));
        let mut s = settings(ShareRole::Member);
        s.master.clear();
        assert!(share_config(&s, folder).unwrap_err().to_string().contains("master"));
        let mut s = settings(ShareRole::Master);
        s.server_id = "has space".into();
        assert!(share_config(&s, folder).is_err());
    }

    #[test]
    fn a_missing_folder_is_not_created() {
        let mut control = ShareControl::default();
        let dir = std::env::temp_dir().join("arsenal-share-ui-missing");
        assert!(control.start(&settings(ShareRole::Master), &dir).is_err());
        assert!(!dir.exists());
    }
}
