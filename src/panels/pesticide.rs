//! The Pesticide tab: the Pesticide folder, this server's sharing settings, and the sharing.

use std::path::Path;

use egui::{ComboBox, Grid, RichText, TextEdit, Ui};

use crate::settings::ShareRole;
use crate::share;
use crate::state::AppState;

const NOT_RUNNING: &str = "Sharing is not running";

pub fn ui(state: &mut AppState, ui: &mut Ui) {
    let profile = state.profile_arg();
    let folder = share::effective_folder(&state.settings.share, profile.as_deref());
    state.share.poll(folder.as_deref());

    // A code works once. It is not needed any more when the server is connected.
    let is_member = state.share.info.as_ref().is_some_and(|i| i.state == "connected");
    if is_member && !state.settings.share.code.is_empty() {
        state.settings.share.code.clear();
        state.persist_settings();
    }

    let mut join = false;
    let mut changed = false;
    ui.strong("This Server");
    Grid::new("pesticide_this_server")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            let s = &mut state.settings.share;

            ui.label("Pesticide Folder");
            ui.horizontal(|ui| {
                let hint = folder
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "(not found)".to_string());
                changed |= ui
                    .add(
                        TextEdit::singleline(&mut s.folder)
                            .hint_text(hint)
                            .desired_width(320.0),
                    )
                    .changed();
                if ui.button("Browse...").clicked() {
                    let mut dialog = rfd::FileDialog::new().set_title("Select the Pesticide Folder");
                    if let Some(start) = folder.as_ref().filter(|p| p.is_dir()) {
                        dialog = dialog.set_directory(start);
                    }
                    if let Some(dir) = dialog.pick_folder() {
                        s.folder = dir.display().to_string();
                        changed = true;
                    }
                }
            });
            ui.end_row();

            ui.label("Server Name");
            changed |= ui
                .add(TextEdit::singleline(&mut s.server_id).desired_width(200.0))
                .changed();
            ui.end_row();

            ui.label("Role");
            ComboBox::from_id_source("pesticide_role")
                .selected_text(match s.role {
                    ShareRole::Master => "Master",
                    ShareRole::Member => "Member",
                })
                .show_ui(ui, |ui| {
                    crate::theme::use_highlight(ui);
                    changed |= ui.selectable_value(&mut s.role, ShareRole::Master, "Master").changed();
                    changed |= ui.selectable_value(&mut s.role, ShareRole::Member, "Member").changed();
                });
            ui.end_row();

            match s.role {
                ShareRole::Master => {
                    ui.label("Listen On");
                    changed |= address_and_port(ui, &mut s.listen, "0.0.0.0", &mut s.port);
                }
                ShareRole::Member => {
                    ui.label("Master Address");
                    changed |= address_and_port(ui, &mut s.master, "192.168.1.10", &mut s.port);
                    ui.end_row();
                    ui.label("Join Code");
                    ui.horizontal(|ui| {
                        let code = ui.add(
                            TextEdit::singleline(&mut s.code)
                                .hint_text("K7QM-4XNP-R2TB")
                                .desired_width(160.0),
                        );
                        changed |= code.changed();
                        let entered =
                            code.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let can_join = !s.code.trim().is_empty() && folder.is_some();
                        let button = ui.add_enabled(can_join, egui::Button::new("Join"));
                        join = can_join && (entered || button.clicked());
                    });
                }
            }
            ui.end_row();
        });
    // An address that was pasted with its port is split when the typing is over.
    if ui.memory(|m| m.focused().is_none()) {
        changed |= state.settings.share.split_port();
    }
    if changed {
        state.persist_settings();
    }

    if join {
        start(state, ui, folder.as_deref(), "Joining");
    }

    ui.add_space(10.0);
    ui.strong("Sharing");
    let running = state.share.is_running();
    let dark = ui.visuals().dark_mode;
    let (text, color) = match &state.share.info {
        Some(info) if info.state == "error" => ("Error".to_string(), ui.visuals().error_fg_color),
        Some(info) => {
            let color = match info.state.as_str() {
                "connected" | "listening" => crate::theme::ok_color(dark),
                _ => ui.visuals().warn_fg_color,
            };
            (format!("{} ({})", describe(&info.state), role_name(&info.role)), color)
        }
        None if running => ("Starting".to_string(), ui.visuals().warn_fg_color),
        None => ("Not Running".to_string(), ui.visuals().weak_text_color()),
    };
    ui.horizontal(|ui| {
        ui.label("State");
        ui.label(RichText::new(text).color(color).strong());
    });
    if let Some(info) = &state.share.info {
        if !info.message.is_empty() {
            // A reason why it does not work has to be easy to read.
            let text = RichText::new(&info.message);
            ui.label(match info.state.as_str() {
                "connected" | "listening" | "joining" | "joined" | "starting" => text.weak(),
                _ => text.color(ui.visuals().warn_fg_color),
            });
        }
        if !info.master.is_empty() {
            ui.label(format!("Master: {}", info.master));
        }
        if !info.backup.is_empty() {
            ui.label(format!("Backup Master: {} ({})", info.backup, info.backup_address));
        }
    }

    ui.horizontal(|ui| {
        let can_start = !running && folder.is_some();
        if ui.add_enabled(can_start, egui::Button::new("Start")).clicked() {
            start(state, ui, folder.as_deref(), "Sharing started");
        }
        if ui.add_enabled(running, egui::Button::new("Stop")).clicked() {
            state.share.stop();
            state.set_status("Sharing stopped", false);
            ui.data_mut(|d| d.remove::<String>(start_error_id()));
        }
        // Changed settings are used only after this.
        if state.share.is_outdated(&state.settings.share, folder.as_deref())
            && ui.button("Apply Changes").clicked()
        {
            start(state, ui, folder.as_deref(), "Changes applied");
        }
        let error = ui.data(|d| d.get_temp::<String>(start_error_id()));
        if let Some(error) = error.or_else(|| state.share.resume_error.clone()) {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    });

    ui.horizontal(|ui| {
        let button = ui
            .add_enabled(running, egui::Button::new("Sync Now"))
            .on_disabled_hover_text(NOT_RUNNING);
        if let (true, Some(dir)) = (button.clicked(), folder.as_deref()) {
            if let Err(err) = state.share.sync(dir) {
                state.set_status(format!("{err:#}"), true);
            }
        }
        let synced = state.share.info.as_ref().map_or("", |i| i.synced.as_str());
        match synced.strip_prefix('!') {
            Some(problem) => ui.colored_label(ui.visuals().warn_fg_color, problem),
            None => ui.label(synced),
        };
    });

    // After a promotion the role of the running sharing counts, not the one in the settings.
    let role = state
        .share
        .info
        .as_ref()
        .map(|info| info.role.clone())
        .filter(|role| !role.is_empty());
    if role.as_deref() == Some("backup") {
        ui.add_space(6.0);
        promote(state, ui, folder.as_deref());
    }
    let is_master = match role.as_deref() {
        Some(role) => role == "master",
        None => state.settings.share.role == ShareRole::Master,
    };
    if is_master {
        ui.add_space(10.0);
        allowed_servers(state, ui, folder.as_deref(), running);
        ui.add_space(10.0);
        backups(state, ui, folder.as_deref(), running);
    }
}

/// An address and its port, side by side.
fn address_and_port(ui: &mut Ui, address: &mut String, hint: &str, port: &mut String) -> bool {
    ui.horizontal(|ui| {
        let address = TextEdit::singleline(address).hint_text(hint).desired_width(200.0);
        let mut changed = ui.add(address).changed();
        ui.label("Port");
        changed |= ui.add(TextEdit::singleline(port).desired_width(60.0)).changed();
        changed
    })
    .inner
}

/// Why Start, Join, or Apply Changes did not work. It is shown next to the buttons.
fn start_error_id() -> egui::Id {
    egui::Id::new("pesticide_start_error")
}

/// Starts the sharing, or starts it again with the current settings.
fn start(state: &mut AppState, ui: &mut Ui, folder: Option<&Path>, done: &str) {
    let Some(dir) = folder else {
        return;
    };
    match state.share.restart(&state.settings.share, dir) {
        Ok(()) => {
            state.settings.share.on = true;
            state.persist_settings();
            state.set_status(done, false);
            ui.data_mut(|d| d.remove::<String>(start_error_id()));
        }
        Err(err) => {
            if dir.is_dir() {
                arsenal_share::log::Log::new(dir)
                    .error(&format!("Sharing did not start; Reason: {err:#}"));
            }
            ui.data_mut(|d| {
                d.insert_temp(start_error_id(), format!("{err:#}"));
            });
        }
    }
}

/// Promote To Master, with a second click to confirm it.
fn promote(state: &mut AppState, ui: &mut Ui, folder: Option<&Path>) {
    let id = egui::Id::new("pesticide_promote");
    let mut asked: bool = ui.data_mut(|d| d.get_temp(id).unwrap_or(false));
    ui.horizontal(|ui| {
        if !asked {
            asked = ui.button("Promote To Master").clicked();
            return;
        }
        if ui.button("Confirm Promote To Master").clicked() {
            asked = false;
            if let Some(dir) = folder {
                match state.share.promote(dir) {
                    Ok(()) => state.set_status("Promotion requested", false),
                    Err(err) => state.set_status(format!("{err:#}"), true),
                }
            }
        }
        if ui.button("Cancel").clicked() {
            asked = false;
        }
    });
    ui.data_mut(|d| d.insert_temp(id, asked));
}

/// The master's list of allowed servers, with Add Server, Remove, and the Backup Master.
fn allowed_servers(state: &mut AppState, ui: &mut Ui, folder: Option<&Path>, running: bool) {
    ui.strong("Allowed Servers");
    let now = arsenal_share::status::now_seconds();
    let mut remove: Option<String> = None;
    let backup = state.share.info.as_ref().map(|i| i.backup.clone()).unwrap_or_default();
    // The server that is about to become the Backup Master, and its address.
    let choice_id = egui::Id::new("pesticide_backup_choice");
    let mut choice: Option<(String, String, String)> = ui.data_mut(|d| d.get_temp(choice_id));
    let mut clear_backup = false;

    Grid::new("pesticide_allowed")
        .num_columns(5)
        .spacing([16.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for head in ["Server", "Status", "Last Seen", "", ""] {
                ui.label(RichText::new(head).strong());
            }
            ui.end_row();
            for server in &state.share.servers.servers {
                let online = running
                    && now.saturating_sub(server.last_seen) <= arsenal_share::allowed::ONLINE_SECONDS;
                ui.label(&server.name);
                if online {
                    ui.colored_label(crate::theme::ok_color(ui.visuals().dark_mode), "Online");
                } else {
                    ui.weak("Offline");
                }
                // The time counts only when it is gone.
                ui.label(if online { "Now".to_string() } else { ago(now, server.last_seen) });
                if ui.button("Remove").clicked() {
                    remove = Some(server.name.clone());
                }
                if server.name == backup {
                    ui.horizontal(|ui| {
                        ui.label("Backup Master");
                        if ui.button("Clear").clicked() {
                            clear_backup = true;
                        }
                    });
                } else if ui
                    .add_enabled(running, egui::Button::new("Set As Backup Master"))
                    .clicked()
                {
                    choice = Some((
                        server.name.clone(),
                        server.address.clone(),
                        state.settings.share.port.clone(),
                    ));
                }
                ui.end_row();
            }
            for code in &state.share.servers.codes {
                let left = code.expires.saturating_sub(now);
                ui.label(&code.name);
                ui.label(RichText::new(&code.code).monospace().strong());
                ui.weak(format!("{}:{:02} left", left / 60, left % 60));
                if ui.button("Cancel").clicked() {
                    remove = Some(code.name.clone());
                }
                ui.end_row();
            }
        });

    let mut close = false;
    if let Some((server, address, port)) = &mut choice {
        ui.horizontal(|ui| {
            ui.label(format!("Address Of {server}"));
            address_and_port(ui, address, "192.168.1.11", port);
            if ui.add_enabled(running, egui::Button::new("Set")).clicked() {
                if let Some(dir) = folder {
                    let result = crate::share::with_port(address, port)
                        .and_then(|address| state.share.set_backup(dir, server, &address));
                    match result {
                        Ok(()) => {
                            close = true;
                            state.set_status("Backup Master requested", false);
                        }
                        Err(err) => state.set_status(format!("{err:#}"), true),
                    }
                }
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    }
    if close {
        choice = None;
    }
    ui.data_mut(|d| match choice {
        Some(choice) => {
            d.insert_temp(choice_id, choice);
        }
        None => d.remove::<(String, String, String)>(choice_id),
    });

    let id = egui::Id::new("pesticide_new_server");
    let mut name: String = ui.data_mut(|d| d.get_temp::<String>(id).unwrap_or_default());
    // Why the last name was refused, next to the box until the text is changed.
    let error_id = egui::Id::new("pesticide_new_server_error");
    let mut error: String = ui.data_mut(|d| d.get_temp::<String>(error_id).unwrap_or_default());
    ui.horizontal(|ui| {
        ui.label("Server Name");
        let edit = ui.add(TextEdit::singleline(&mut name).desired_width(160.0));
        if edit.changed() {
            error.clear();
        }
        if ui
            .add_enabled(running && folder.is_some(), egui::Button::new("Add Server"))
            .clicked()
        {
            if let Some(dir) = folder {
                match state.share.add_server(dir, &name) {
                    Ok(()) => {
                        name.clear();
                        error.clear();
                        state.set_status("Join code requested", false);
                    }
                    Err(err) => error = format!("{err:#}"),
                }
            }
        }
        if !error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &error);
        }
    });
    ui.data_mut(|d| d.insert_temp(error_id, error));
    ui.data_mut(|d| d.insert_temp(id, name));

    if let (true, Some(dir)) = (clear_backup, folder) {
        if let Err(err) = state.share.clear_backup(dir) {
            state.set_status(format!("{err:#}"), true);
        }
    }
    if let (Some(name), Some(dir)) = (remove, folder) {
        if let Err(err) = state.share.remove_server(dir, &name) {
            state.set_status(format!("{err:#}"), true);
        }
    }
}

/// The master's backups: the last one, Back Up Now, and Restore with a second click.
fn backups(state: &mut AppState, ui: &mut Ui, folder: Option<&Path>, running: bool) {
    ui.strong("Backups");
    let shown = |b: &arsenal_share::backup::Backup| b.time.format("%m/%d/%Y %I:%M:%S %p").to_string();
    let choice_id = egui::Id::new("pesticide_restore_choice");
    let asked_id = egui::Id::new("pesticide_restore_asked");
    let mut choice: String = ui.data_mut(|d| d.get_temp(choice_id).unwrap_or_default());
    let mut asked: bool = ui.data_mut(|d| d.get_temp(asked_id).unwrap_or(false));
    // The newest one, unless another one was picked that is still there.
    let list = state.share.backups.clone();
    let chosen = list.iter().find(|b| b.name == choice).or(list.first()).cloned();
    let mut result = Ok(());

    Grid::new("pesticide_backups")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label("Last Backup");
            ui.horizontal(|ui| {
                ui.label(list.first().map_or("None".to_string(), shown));
                let button = ui
                    .add_enabled(running, egui::Button::new("Back Up Now"))
                    .on_disabled_hover_text(NOT_RUNNING);
                if let (true, Some(dir)) = (button.clicked(), folder) {
                    result = state.share.back_up(dir);
                }
            });
            ui.end_row();

            ui.label("Restore From");
            ui.horizontal(|ui| {
                let Some(chosen) = &chosen else {
                    ui.weak("No backups yet");
                    return;
                };
                ComboBox::from_id_source("pesticide_restore")
                    .width(180.0)
                    .selected_text(shown(chosen))
                    .show_ui(ui, |ui| {
                        crate::theme::use_highlight(ui);
                        for b in &list {
                            if ui.selectable_label(b.name == chosen.name, shown(b)).clicked() {
                                choice = b.name.clone();
                                asked = false;
                            }
                        }
                    });
                if !asked || !running {
                    asked = ui
                        .add_enabled(running, egui::Button::new("Restore"))
                        .on_disabled_hover_text(NOT_RUNNING)
                        .clicked();
                    // A new daily backup does not change what is confirmed.
                    choice = if asked { chosen.name.clone() } else { choice.clone() };
                    return;
                }
                if ui.button("Confirm Restore").clicked() {
                    asked = false;
                    if let Some(dir) = folder {
                        result = state.share.restore(dir, &chosen.name);
                    }
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    asked = false;
                }
            });
            ui.end_row();
        });

    let saved = state.share.info.as_ref().map_or("", |i| i.saved.as_str());
    match saved.strip_prefix('!') {
        Some(problem) => {
            ui.colored_label(ui.visuals().error_fg_color, problem);
        }
        None if !saved.is_empty() => {
            ui.label(saved);
        }
        None => {}
    }
    if let Err(err) = result {
        state.set_status(format!("{err:#}"), true);
    }
    ui.data_mut(|d| {
        d.insert_temp(choice_id, choice);
        d.insert_temp(asked_id, asked);
    });
}

/// "12 s ago", "3 min ago", and so on. A server never seen shows a dash.
fn ago(now: u64, then: u64) -> String {
    if then == 0 {
        return "-".to_string();
    }
    let secs = now.saturating_sub(then);
    match secs {
        0..=59 => format!("{secs} s ago"),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

fn describe(state: &str) -> &'static str {
    match state {
        "starting" => "Starting",
        "listening" => "Listening",
        "connecting" => "Connecting",
        "connected" => "Connected",
        "joining" => "Joining",
        "joined" => "Joined",
        "denied" => "Not Allowed",
        "needs code" => "Needs A Join Code",
        "disconnected" => "Not Connected",
        _ => "Running",
    }
}

fn role_name(role: &str) -> &'static str {
    match role {
        "master" => "Master",
        "backup" => "Backup Master",
        _ => "Member",
    }
}
