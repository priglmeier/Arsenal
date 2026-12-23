//! Starts, stops, and watches the sharing service (`arsenal-share`).
//!
//! The service is a separate program. Arsenal starts it detached, so closing or crashing
//! Arsenal never stops it, and a later Arsenal finds it again by reading its status file.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use arsenal_share::allowed::{self, Allowed};
use arsenal_share::commands::{self, Command as ShareCommand};
use arsenal_share::group::port_of;
use arsenal_share::status::{self, StatusInfo};

use crate::settings::{ShareRole, ShareSettings};

#[cfg(windows)]
const SERVICE_EXE: &str = "arsenal-share.exe";
#[cfg(not(windows))]
const SERVICE_EXE: &str = "arsenal-share";

/// The folder in `<-profile>/profile` where Pesticide keeps its files.
const PESTICIDE_DIR: &str = "Pesticide";

/// How often the status file is read.
const POLL_EVERY: Duration = Duration::from_millis(1000);

/// What the Pesticide tab shows about the service.
#[derive(Default)]
pub struct ShareControl {
    /// The latest status from the service, when it is running.
    pub info: Option<StatusInfo>,
    /// The master's list of allowed servers and waiting join codes, as last read.
    pub servers: Allowed,
    last_poll: Option<Instant>,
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
    /// Reads the status file, at most once a second. A service that has not updated its status
    /// lately counts as not running.
    pub fn poll(&mut self, folder: Option<&Path>) {
        if self
            .last_poll
            .is_some_and(|at| at.elapsed() < POLL_EVERY)
        {
            return;
        }
        self.last_poll = Some(Instant::now());
        self.info = folder
            .and_then(StatusInfo::read)
            .filter(|info| info.is_fresh() && info.state != "stopped" && info.state != "error");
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
        if !allowed::valid_name(name) {
            bail!("A server name may use letters, digits, dashes, and underscores");
        }
        if self.servers.servers.iter().any(|s| s.name == name) {
            bail!("{name} is already on the list");
        }
        commands::send(folder, &ShareCommand::Add(name.to_string()))
            .context("Could not send the request to the service")?;
        self.last_poll = None;
        Ok(())
    }

    /// Takes a server off the list, or cancels its waiting join code.
    pub fn remove_server(&mut self, folder: &Path, name: &str) -> Result<()> {
        commands::send(folder, &ShareCommand::Remove(name.to_string()))
            .context("Could not send the request to the service")?;
        self.last_poll = None;
        Ok(())
    }

    /// Chooses the Backup Master and the address the other servers reach it at.
    pub fn set_backup(&mut self, folder: &Path, name: &str, address: &str) -> Result<()> {
        if port_of(address).is_none() {
            bail!("Enter an address with a port, such as 192.168.1.11:7420");
        }
        commands::send(folder, &ShareCommand::Backup(name.to_string(), address.trim().to_string()))
            .context("Could not send the request to the service")?;
        self.last_poll = None;
        Ok(())
    }

    pub fn clear_backup(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::NoBackup)
            .context("Could not send the request to the service")?;
        self.last_poll = None;
        Ok(())
    }

    /// Turns this Backup Master into the master.
    pub fn promote(&mut self, folder: &Path) -> Result<()> {
        commands::send(folder, &ShareCommand::Promote)
            .context("Could not send the request to the service")?;
        self.last_poll = None;
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.info.is_some()
    }

    /// Asks the service to stop. It stops within a second or two.
    pub fn stop(&mut self, folder: &Path) -> Result<()> {
        status::request_stop(folder).context("Could not ask the service to stop")?;
        self.last_poll = None;
        Ok(())
    }

    /// Starts the service for these settings.
    pub fn start(&mut self, settings: &ShareSettings, folder: &Path) -> Result<()> {
        if !folder.is_dir() {
            bail!("The Pesticide folder does not exist: {}", folder.display());
        }
        let args = service_args(settings, folder)?;
        let exe = service_exe()?;
        let mut command = Command::new(&exe);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        detach(&mut command);
        command
            .spawn()
            .with_context(|| format!("Could not start {}", exe.display()))?;
        self.last_poll = None;
        Ok(())
    }
}

/// The service program sits next to Arsenal.
fn service_exe() -> Result<PathBuf> {
    let me = std::env::current_exe().context("Could not find the Arsenal program")?;
    let exe = me
        .parent()
        .map(|dir| dir.join(SERVICE_EXE))
        .filter(|path| path.is_file());
    match exe {
        Some(path) => Ok(path),
        None => bail!("{SERVICE_EXE} was not found next to Arsenal"),
    }
}

/// The command line for the service, using the long option names.
pub fn service_args(settings: &ShareSettings, folder: &Path) -> Result<Vec<String>> {
    let id = settings.server_id.trim();
    if id.is_empty() {
        bail!("Enter a name for this server first");
    }
    if id.contains(char::is_whitespace) {
        bail!("The server name cannot contain spaces");
    }
    let mut args = vec![
        "--folder".to_string(),
        folder.display().to_string(),
        "--server-id".to_string(),
        id.to_string(),
    ];
    match settings.role {
        ShareRole::Master => {
            let listen = settings.listen.trim();
            if listen.is_empty() {
                bail!("Enter the address to listen on first");
            }
            args.extend(["--role".into(), "master".into(), "--listen".into(), listen.into()]);
        }
        ShareRole::Member => {
            let master = settings.master.trim();
            if master.is_empty() {
                bail!("Enter the master's address first");
            }
            args.extend(["--role".into(), "member".into(), "--master".into(), master.into()]);
            let code = settings.code.trim();
            if !code.is_empty() {
                args.extend(["--code".into(), code.into()]);
            }
        }
    }
    Ok(args)
}

/// Keeps the service running after Arsenal closes and hides its window on Windows.
#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Puts the service in its own process group, so a Ctrl+C in Arsenal's terminal does not reach it.
#[cfg(not(windows))]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(role: ShareRole) -> ShareSettings {
        ShareSettings {
            folder: String::new(),
            server_id: "MSTP-1".into(),
            role,
            listen: "0.0.0.0:7420".into(),
            master: "192.168.1.10:7420".into(),
            code: "K7QM-4XNP-R2TB".into(),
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
        let master = service_args(&settings(ShareRole::Master), folder).unwrap();
        assert!(master.windows(2).any(|w| w == ["--listen", "0.0.0.0:7420"]));
        assert!(!master.contains(&"--master".to_string()));
        let member = service_args(&settings(ShareRole::Member), folder).unwrap();
        assert!(member.windows(2).any(|w| w == ["--master", "192.168.1.10:7420"]));
        assert!(member.windows(2).any(|w| w == ["--code", "K7QM-4XNP-R2TB"]));
        assert!(!master.contains(&"--code".to_string()));
        assert!(!member.contains(&"--listen".to_string()));
    }

    #[test]
    fn missing_values_are_refused_with_a_clear_message() {
        let folder = Path::new("/p");
        let mut s = settings(ShareRole::Member);
        s.server_id.clear();
        assert!(service_args(&s, folder).unwrap_err().to_string().contains("name"));
        let mut s = settings(ShareRole::Member);
        s.master.clear();
        assert!(service_args(&s, folder).unwrap_err().to_string().contains("master"));
        let mut s = settings(ShareRole::Master);
        s.server_id = "has space".into();
        assert!(service_args(&s, folder).is_err());
    }

    #[test]
    fn a_missing_folder_is_not_created() {
        let mut control = ShareControl::default();
        let dir = std::env::temp_dir().join("arsenal-share-ui-missing");
        assert!(control.start(&settings(ShareRole::Master), &dir).is_err());
        assert!(!dir.exists());
    }
}
