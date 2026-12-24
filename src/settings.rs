//! Launcher settings that live outside the server config: theme, server location,
//! the mod library, known scenarios, startup parameters and the window layout.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Mod;
use crate::launch::LaunchOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    Dark,
    /// Follow the operating system's light or dark setting.
    System,
}

/// The color of what is selected: list rows, buttons that are on, and pull-down choices.
/// The colors are the ones of the Graphica apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Highlight {
    #[default]
    Blue,
    Yellow,
    Orange,
    Red,
    /// The color in `AppSettings::highlight_custom`.
    Custom,
}

impl Highlight {
    pub const ALL: [Highlight; 5] = [
        Highlight::Blue,
        Highlight::Yellow,
        Highlight::Orange,
        Highlight::Red,
        Highlight::Custom,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Highlight::Blue => "Blue",
            Highlight::Yellow => "Yellow",
            Highlight::Orange => "Orange",
            Highlight::Red => "Red",
            Highlight::Custom => "Custom",
        }
    }

    pub fn rgb(self, custom: [u8; 3]) -> [u8; 3] {
        match self {
            Highlight::Blue => [0, 92, 128],
            Highlight::Yellow => [232, 182, 71],
            Highlight::Orange => [242, 130, 24],
            Highlight::Red => [220, 40, 40],
            Highlight::Custom => custom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShareRole {
    #[default]
    Member,
    Master,
}

/// Settings for sharing Pesticide changes with other servers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareSettings {
    /// The Pesticide folder. Empty means `<-profile>/profile/Pesticide`, when that exists.
    pub folder: String,
    /// This server's name in the group, such as "MSTP-Taconite".
    pub server_id: String,
    pub role: ShareRole,
    /// Master only: which of its own addresses it listens on. 0.0.0.0 is all of them.
    pub listen: String,
    /// Member only: the master's address, without the port.
    pub master: String,
    /// The master's port, the same number on every server.
    pub port: String,
    /// Member only: the one-time join code from the master. Used once.
    pub code: String,
    /// The sharing was started once, so it starts with Arsenal from then on.
    pub on: bool,
}

pub const DEFAULT_PORT: &str = "7240";

impl ShareSettings {
    /// Moves a port that is part of an address into its own field. Settings from before have it
    /// there, and an address with a port can be pasted.
    pub fn split_port(&mut self) -> bool {
        // Both are split, but the port that counts is the one of the role in use.
        let listen = take_port(&mut self.listen);
        let master = take_port(&mut self.master);
        let port = match self.role {
            ShareRole::Master => listen,
            ShareRole::Member => master,
        };
        let found = port.is_some();
        if let Some(port) = port {
            self.port = port;
        }
        found
    }

    /// Settings from before the Port field, when the default was 7420.
    fn update(&mut self) {
        if self.split_port() && self.port == "7420" {
            self.port = DEFAULT_PORT.to_string();
        }
    }
}

/// `192.168.1.10:7240` becomes `192.168.1.10`, and the port is returned. An IPv6 address without
/// brackets has several colons and no port.
fn take_port(address: &mut String) -> Option<String> {
    let text = address.trim().to_string();
    let (host, port) = text.rsplit_once(':')?;
    let is_plain = !host.contains(':') || (host.starts_with('[') && host.ends_with(']'));
    if !is_plain || host.is_empty() || port.parse::<u16>().is_err() {
        return None;
    }
    *address = host.to_string();
    Some(port.to_string())
}

impl Default for ShareSettings {
    fn default() -> Self {
        Self {
            folder: String::new(),
            server_id: String::new(),
            role: ShareRole::Member,
            listen: "0.0.0.0".to_string(),
            master: String::new(),
            port: DEFAULT_PORT.to_string(),
            code: String::new(),
            on: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemeChoice,
    pub highlight: Highlight,
    pub highlight_custom: [u8; 3],
    /// The server install folder, or the server executable itself.
    pub server_path: Option<PathBuf>,
    /// The config file that was open when the launcher last ran.
    pub last_config: Option<PathBuf>,
    /// Mods the user has added to the library ("Mods Library").
    pub available_mods: Vec<Mod>,
    /// Scenario IDs found by the last "Reload Scenarios".
    pub scenarios: Vec<String>,
    pub launch: LaunchOptions,
    pub share: ShareSettings,
    /// Saved window layout. Kept as raw JSON so an unreadable layout never costs the other settings.
    pub dock: Option<Value>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            highlight: Highlight::default(),
            highlight_custom: Highlight::Blue.rgb([0; 3]),
            server_path: None,
            last_config: None,
            available_mods: Vec::new(),
            scenarios: Vec::new(),
            launch: LaunchOptions::default(),
            share: ShareSettings::default(),
            dock: None,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Arsenal")
        .map(|dirs| dirs.config_dir().join("settings.json"))
}

impl AppSettings {
    pub fn highlight_rgb(&self) -> [u8; 3] {
        self.highlight.rgb(self.highlight_custom)
    }

    /// Loads the saved settings, or defaults when there are none or they cannot be read.
    pub fn load() -> Self {
        let mut settings: Self = settings_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        settings.share.update();
        settings
    }

    pub fn save(&self) -> Result<()> {
        let path = settings_path().context("No settings folder is available on this system")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        // Through a temporary file, so a crash never leaves half a file.
        arsenal_share::files::replace_file(&path, &text).with_context(|| format!("Could not write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_in_an_address_moves_to_its_own_field() {
        let mut s = ShareSettings { listen: "0.0.0.0:7420".into(), role: ShareRole::Master, ..Default::default() };
        s.update();
        assert_eq!((s.listen.as_str(), s.port.as_str()), ("0.0.0.0", "7240"));
        let mut s = ShareSettings { listen: "0.0.0.0:7420".into(), ..Default::default() };
        s.master = "192.168.1.10:9000".into();
        s.split_port();
        assert_eq!((s.master.as_str(), s.port.as_str()), ("192.168.1.10", "9000"));
        s.split_port();
        assert_eq!((s.master.as_str(), s.port.as_str()), ("192.168.1.10", "9000"));
        s.master = "fe80::1".into();
        s.split_port();
        assert_eq!((s.master.as_str(), s.port.as_str()), ("fe80::1", "9000"));
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let s: AppSettings = serde_json::from_str(r#"{ "theme": "System" }"#).unwrap();
        assert_eq!(s.theme, ThemeChoice::System);
        assert_eq!(s.highlight_rgb(), [0, 92, 128]);
        assert!(s.available_mods.is_empty());
        assert_eq!(s.launch.auto_restart_time, "04:00");
    }

    #[test]
    fn dark_is_the_default_theme() {
        assert_eq!(AppSettings::default().theme, ThemeChoice::Dark);
    }

    #[test]
    fn settings_round_trip() {
        let mut s = AppSettings::default();
        s.theme = ThemeChoice::System;
        s.highlight = Highlight::Custom;
        s.highlight_custom = [1, 2, 3];
        s.scenarios.push("{ECC61978EDCC2B5A}Missions/23_Campaign.conf".into());
        let text = serde_json::to_string(&s).unwrap();
        let back: AppSettings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.theme, ThemeChoice::System);
        assert_eq!(back.scenarios, s.scenarios);
        assert_eq!(back.highlight_rgb(), [1, 2, 3]);
    }
}
