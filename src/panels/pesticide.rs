//! The Pesticide tab: the Pesticide folder, this server's sharing settings, and the service.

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
}

fn describe(state: &str) -> &'static str {
    match state {
        "starting" => "Starting",
        "listening" => "Listening",
        "connecting" => "Connecting",
        "connected" => "Connected",
        "disconnected" => "Disconnected",
        _ => "Running",
    }
}
