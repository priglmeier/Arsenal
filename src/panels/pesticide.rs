//! The Pesticide tab: the Pesticide folder, this server's sharing settings, and the service.

use std::path::Path;

use egui::{ComboBox, Grid, RichText, TextEdit, Ui};

use crate::settings::ShareRole;
use crate::share;
use crate::state::AppState;

pub fn ui(state: &mut AppState, ui: &mut Ui) {
    let profile = state.profile_arg();
    let folder = share::effective_folder(&state.settings.share, profile.as_deref());
    state.share.poll(folder.as_deref());

    let mut changed = false;
    ui.heading("This Server");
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
                    changed |= ui.selectable_value(&mut s.role, ShareRole::Master, "Master").changed();
                    changed |= ui.selectable_value(&mut s.role, ShareRole::Member, "Member").changed();
                });
            ui.end_row();

            match s.role {
                ShareRole::Master => {
                    ui.label("Listen On");
                    changed |= ui
                        .add(TextEdit::singleline(&mut s.listen).desired_width(200.0))
                        .changed();
                }
                ShareRole::Member => {
                    ui.label("Master Address");
                    changed |= ui
                        .add(
                            TextEdit::singleline(&mut s.master)
                                .hint_text("192.168.1.10:7420")
                                .desired_width(200.0),
                        )
                        .changed();
                    ui.end_row();
                    ui.label("Join Code");
                    changed |= ui
                        .add(
                            TextEdit::singleline(&mut s.code)
                                .hint_text("K7QM-4XNP")
                                .desired_width(120.0),
                        )
                        .changed();
                }
            }
            ui.end_row();
        });
    if changed {
        state.persist_settings();
    }

    ui.add_space(10.0);
    ui.heading("Service");
    let running = state.share.is_running();
    let (text, color) = match &state.share.info {
        Some(info) => (
            format!("{} ({})", describe(&info.state), info.role),
            crate::theme::ok_color(ui.visuals().dark_mode),
        ),
        None => ("Not Running".to_string(), ui.visuals().weak_text_color()),
    };
    ui.horizontal(|ui| {
        ui.label("State");
        ui.label(RichText::new(text).color(color).strong());
    });
    if let Some(info) = &state.share.info {
        if !info.message.is_empty() {
            ui.label(RichText::new(&info.message).weak());
        }
    }

    ui.horizontal(|ui| {
        let can_start = !running && folder.is_some();
        if ui.add_enabled(can_start, egui::Button::new("Start")).clicked() {
            if let Some(dir) = &folder {
                match state.share.start(&state.settings.share, dir) {
                    Ok(()) => state.set_status("Sharing service started", false),
                    Err(err) => state.set_status(format!("{err:#}"), true),
                }
            }
        }
        if ui.add_enabled(running, egui::Button::new("Stop")).clicked() {
            if let Some(dir) = &folder {
                match state.share.stop(dir) {
                    Ok(()) => state.set_status("Asked the sharing service to stop", false),
                    Err(err) => state.set_status(format!("{err:#}"), true),
                }
            }
        }
    });

    if state.settings.share.role == ShareRole::Master {
        ui.add_space(10.0);
        allowed_servers(state, ui, folder.as_deref(), running);
    }
}

/// The master's list of allowed servers, with Add Server and Remove.
fn allowed_servers(state: &mut AppState, ui: &mut Ui, folder: Option<&Path>, running: bool) {
    ui.heading("Allowed Servers");
    let now = arsenal_share::status::now_seconds();
    let mut remove: Option<String> = None;

    Grid::new("pesticide_allowed")
        .num_columns(4)
        .spacing([16.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for head in ["Server", "Status", "Last Seen", ""] {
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
                ui.label(ago(now, server.last_seen));
                if ui.small_button("Remove").clicked() {
                    remove = Some(server.name.clone());
                }
                ui.end_row();
            }
            for code in &state.share.servers.codes {
                let left = code.expires.saturating_sub(now);
                ui.label(&code.name);
                ui.label(RichText::new(&code.code).monospace().strong());
                ui.weak(format!("{}:{:02} left", left / 60, left % 60));
                if ui.small_button("Cancel").clicked() {
                    remove = Some(code.name.clone());
                }
                ui.end_row();
            }
        });

    let id = egui::Id::new("pesticide_new_server");
    let mut name: String = ui.data_mut(|d| d.get_temp::<String>(id).unwrap_or_default());
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(&mut name)
                .hint_text("Server Name")
                .desired_width(160.0),
        );
        if ui
            .add_enabled(running && folder.is_some(), egui::Button::new("Add Server"))
            .clicked()
        {
            if let Some(dir) = folder {
                match state.share.add_server(dir, &name) {
                    Ok(()) => {
                        name.clear();
                        state.set_status("Join code requested", false);
                    }
                    Err(err) => state.set_status(format!("{err:#}"), true),
                }
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(id, name));

    if let (Some(name), Some(dir)) = (remove, folder) {
        if let Err(err) = state.share.remove_server(dir, &name) {
            state.set_status(format!("{err:#}"), true);
        }
    }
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
        "disconnected" => "Disconnected",
        _ => "Running",
    }
}