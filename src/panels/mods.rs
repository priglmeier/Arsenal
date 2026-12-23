//! Mod management: the library of known mods on the left, the mods enabled on the server on the right.

use std::collections::{BTreeSet, HashSet};

use egui::{Button, Key, Modifiers, RichText, ScrollArea, TextEdit, Ui};

use crate::config::Mod;
use crate::state::{AppState, ModEditor, ModList};
use crate::workshop;

pub fn ui(state: &mut AppState, ui: &mut Ui) {
    // The lists fill the panel's height, less what the headings and buttons need, so the
    // buttons are always in view. That space is measured each frame and used on the next.
    let reserve_id = egui::Id::new("mods_panel_reserve");
    let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    let reserve = ui
        .data(|d| d.get_temp::<f32>(reserve_id))
        .unwrap_or(row * 8.0);
    let list_height = (ui.available_height() - reserve).max(row * 3.0);

    let (divider_x, top, bottom) = ui.columns(2, |cols| {
        available(state, &mut cols[0], list_height);
        enabled(state, &mut cols[1], list_height);
        // The divider sits in the middle of the gap between the two columns.
        let x = cols[0].max_rect().right() + cols[0].spacing().item_spacing.x / 2.0;
        let top = cols[0].min_rect().top();
        let bottom = cols[0].min_rect().bottom().max(cols[1].min_rect().bottom());
        (x, top, bottom)
    });
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter()
        .vline(divider_x, egui::Rangef::new(top, bottom), stroke);

    let needed = (bottom - top) - list_height;
    if (needed - reserve).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(reserve_id, needed));
        ui.ctx().request_repaint();
    }
}

fn mod_label(m: &Mod) -> String {
    let name = if m.name.is_empty() { "(unnamed)" } else { m.name.as_str() };
    format!("{} | {}", name, m.version.as_deref().unwrap_or("latest"))
}

/// The list keys pressed this frame. Nothing is read while a text box is being typed in.
#[derive(Default)]
struct ListKeys {
    up: bool,
    down: bool,
    page_up: bool,
    page_down: bool,
    home: bool,
    end: bool,
}

impl ListKeys {
    fn any(&self) -> bool {
        self.up || self.down || self.page_up || self.page_down || self.home || self.end
    }
}

/// Reads (and uses up) the list keys, but only for the list that was clicked last.
fn read_keys(state: &AppState, ui: &Ui, list: ModList) -> ListKeys {
    if state.ui.mods_key_list != Some(list) || ui.ctx().wants_keyboard_input() {
        return ListKeys::default();
    }
    ui.input_mut(|i| ListKeys {
        up: i.consume_key(Modifiers::NONE, Key::ArrowUp),
        down: i.consume_key(Modifiers::NONE, Key::ArrowDown),
        page_up: i.consume_key(Modifiers::NONE, Key::PageUp),
        page_down: i.consume_key(Modifiers::NONE, Key::PageDown),
        home: i.consume_key(Modifiers::NONE, Key::Home),
        end: i.consume_key(Modifiers::NONE, Key::End),
    })
}

/// How many rows Page Up and Page Down move: one list height, less one row.
fn rows_per_page(ui: &Ui, height: f32) -> usize {
    let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    ((height / row).floor() as usize).saturating_sub(1).max(1)
}

/// The row the arrow and page keys move to from `current` in a list of `len` rows.
/// With nothing selected, Down and Page Down start at the first row, Up and Page Up at the last.
fn step(current: Option<usize>, len: usize, keys: &ListKeys, page: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    let Some(at) = current else {
        if keys.down || keys.page_down || keys.home {
            return Some(0);
        }
        return Some(last);
    };
    let at = at.min(last);
    if keys.up {
        Some(at.saturating_sub(1))
    } else if keys.down {
        Some((at + 1).min(last))
    } else if keys.page_up {
        Some(at.saturating_sub(page))
    } else if keys.page_down {
        Some((at + page).min(last))
    } else if keys.home {
        Some(0)
    } else if keys.end {
        Some(last)
    } else {
        Some(at)
    }
}

/// Moves the selected rows to the top or the bottom of `list`, keeping their order,
/// and returns where they are now.
fn move_selected_to_end<T>(list: &mut Vec<T>, selection: &BTreeSet<usize>, to_top: bool) -> BTreeSet<usize> {
    let mut picked = Vec::new();
    let mut rest = Vec::new();
    for (i, item) in list.drain(..).enumerate() {
        if selection.contains(&i) {
            picked.push(item);
        } else {
            rest.push(item);
        }
    }
    let moved = picked.len();
    if to_top {
        picked.extend(rest);
        *list = picked;
        (0..moved).collect()
    } else {
        let start = rest.len();
        rest.extend(picked);
        *list = rest;
        (start..start + moved).collect()
    }
}

/// Stops the list keys going to a list once something outside its column is clicked.
fn release_keys_if_clicked_outside(state: &mut AppState, ui: &Ui, list: ModList) {
    if state.ui.mods_key_list != Some(list) {
        return;
    }
    let rect = ui.min_rect();
    let outside = ui.input(|i| {
        i.pointer.any_pressed() && i.pointer.interact_pos().map_or(false, |p| !rect.contains(p))
    });
    if outside {
        state.ui.mods_key_list = None;
    }
}

fn available(state: &mut AppState, ui: &mut Ui, height: f32) {
    ui.strong(format!("Mods Library ({})", state.settings.available_mods.len()));
    ui.add(
        TextEdit::singleline(&mut state.ui.mod_search)
            .hint_text("Search Mods...")
            .desired_width(f32::INFINITY),
    );

    let search = state.ui.mod_search.trim().to_lowercase();
    let enabled_ids: HashSet<String> = state
        .config
        .game
        .mods
        .iter()
        .map(|m| m.mod_id.to_ascii_uppercase())
        .collect();

    // The rows the search shows, in order: the keys move through these only.
    let shown: Vec<usize> = state
        .settings
        .available_mods
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            search.is_empty()
                || m.name.to_lowercase().contains(&search)
                || m.mod_id.to_lowercase().contains(&search)
        })
        .map(|(i, _)| i)
        .collect();
    let keys = read_keys(state, ui, ModList::Library);
    let mut scroll_to: Option<usize> = None;
    if keys.any() {
        let current = state
            .ui
            .sel_available
            .and_then(|sel| shown.iter().position(|&i| i == sel));
        if let Some(pos) = step(current, shown.len(), &keys, rows_per_page(ui, height)) {
            state.ui.sel_available = Some(shown[pos]);
            scroll_to = Some(shown[pos]);
        }
    }

    let mut clicked: Option<usize> = None;
    let mut double_clicked: Option<usize> = None;
    ScrollArea::vertical()
        .id_source("available_mods")
        .max_height(height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            crate::theme::use_highlight(ui);
            for (i, m) in state.settings.available_mods.iter().enumerate() {
                if !search.is_empty()
                    && !m.name.to_lowercase().contains(&search)
                    && !m.mod_id.to_lowercase().contains(&search)
                {
                    continue;
                }
                let mut text = RichText::new(mod_label(m));
                // Gray on the highlight color cannot be read, so a selected row keeps its full color.
                let is_selected = state.ui.sel_available == Some(i);
                if !is_selected && enabled_ids.contains(&m.mod_id.to_ascii_uppercase()) {
                    text = text.weak();
                }
                let response = ui
                    .selectable_label(is_selected, text)
                    .on_hover_text(m.mod_id.as_str());
                if scroll_to == Some(i) {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    clicked = Some(i);
                    // The list handles the arrow keys, not egui's focus moving.
                    ui.memory_mut(|mem| mem.surrender_focus(response.id));
                }
                if response.double_clicked() {
                    double_clicked = Some(i);
                }
            }
        });
    if let Some(i) = clicked {
        state.ui.sel_available = Some(i);
        state.ui.mods_key_list = Some(ModList::Library);
    }
    if let Some(i) = double_clicked {
        if let Some(m) = state.settings.available_mods.get(i).cloned() {
            state.enable_mod(m);
        }
    }

    ui.separator();

    let selected = state
        .ui
        .sel_available
        .filter(|i| *i < state.settings.available_mods.len());

    ui.horizontal_wrapped(|ui| {
        if ui.button("Add...").clicked() {
            state.ui.mod_editor = Some(ModEditor {
                index: None,
                data: Mod::default(),
                version_text: String::new(),
                workshop_link: String::new(),
            });
        }
        if ui
            .button("Browse...")
            .on_hover_text(
                "Open the Reforger Workshop in your web browser. Pick a mod, copy its page \
                 address and paste it into the Add Mod window.",
            )
            .clicked()
        {
            if let Err(err) = workshop::open_in_browser(workshop::WORKSHOP_URL) {
                state.set_status(format!("Could not open the web browser: {err}"), true);
            }
            state.ui.mod_editor = Some(ModEditor {
                index: None,
                data: Mod::default(),
                version_text: String::new(),
                workshop_link: String::new(),
            });
        }
        if ui.add_enabled(selected.is_some(), Button::new("Edit...")).clicked() {
            if let Some(i) = selected {
                let data = state.settings.available_mods[i].clone();
                state.ui.mod_editor = Some(ModEditor {
                    index: Some(i),
                    version_text: data.version.clone().unwrap_or_default(),
                    data,
                    workshop_link: String::new(),
                });
            }
        }
        if ui.add_enabled(selected.is_some(), Button::new("Remove")).clicked() {
            if let Some(i) = selected {
                state.settings.available_mods.remove(i);
                state.ui.sel_available = None;
                state.persist_settings();
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(selected.is_some(), Button::new("Enable  >")).clicked() {
            if let Some(m) = selected.and_then(|i| state.settings.available_mods.get(i).cloned()) {
                state.enable_mod(m);
            }
        }
        if ui.button("Enable All  >>").clicked() {
            let all = state.settings.available_mods.clone();
            for m in all {
                state.enable_mod(m);
            }
        }
    });
    release_keys_if_clicked_outside(state, ui, ModList::Library);
}

/// Updates a selection after a click on row `index`:
/// plain click selects just that row, Ctrl (Cmd on a Mac) adds or removes it,
/// Shift selects everything from the last clicked row, and Ctrl+Shift adds that range.
fn apply_click(
    selection: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    index: usize,
    modifiers: Modifiers,
) {
    if modifiers.shift {
        let from = anchor.unwrap_or(index);
        let (low, high) = if from <= index { (from, index) } else { (index, from) };
        if !modifiers.command {
            selection.clear();
        }
        selection.extend(low..=high);
        // The anchor stays, so the next Shift-click measures from the same row.
        anchor.get_or_insert(index);
    } else if modifiers.command {
        if !selection.remove(&index) {
            selection.insert(index);
        }
        *anchor = Some(index);
    } else {
        selection.clear();
        selection.insert(index);
        *anchor = Some(index);
    }
}

/// Removes the rows of `selection` from `list`, highest first so the indexes stay valid.
fn remove_selected<T>(list: &mut Vec<T>, selection: &BTreeSet<usize>) {
    for &index in selection.iter().rev() {
        if index < list.len() {
            list.remove(index);
        }
    }
}

fn enabled(state: &mut AppState, ui: &mut Ui, height: f32) {
    ui.strong(format!("Mods Enabled ({})", state.config.game.mods.len()));
    // Keeps this column's list level with the search box on the left.
    let spacer = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    ui.add_space(spacer);

    let count = state.config.game.mods.len();
    state.ui.sel_enabled.retain(|i| *i < count);

    let keys = read_keys(state, ui, ModList::Enabled);
    let mut scroll_to: Option<usize> = None;
    if keys.home || keys.end {
        // Home and End move the selected mods to the top or the bottom, like the buttons.
        if !state.ui.sel_enabled.is_empty() {
            let selection = std::mem::take(&mut state.ui.sel_enabled);
            let moved = move_selected_to_end(&mut state.config.game.mods, &selection, keys.home);
            scroll_to = if keys.home { moved.first().copied() } else { moved.last().copied() };
            state.ui.sel_anchor = moved.first().copied();
            state.ui.sel_enabled = moved;
        }
    } else if keys.any() {
        // The arrows and Page Up/Down move a single selection.
        let current = state
            .ui
            .sel_anchor
            .filter(|i| state.ui.sel_enabled.contains(i))
            .or_else(|| state.ui.sel_enabled.iter().next().copied());
        if let Some(row) = step(current, count, &keys, rows_per_page(ui, height)) {
            state.ui.sel_enabled = BTreeSet::from([row]);
            state.ui.sel_anchor = Some(row);
            scroll_to = Some(row);
        }
    }

    let modifiers = ui.input(|i| i.modifiers);
    let mut clicked: Option<usize> = None;
    let mut double_clicked: Option<usize> = None;
    ScrollArea::vertical()
        .id_source("enabled_mods")
        .max_height(height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            crate::theme::use_highlight(ui);
            for (i, m) in state.config.game.mods.iter().enumerate() {
                let response = ui
                    .selectable_label(state.ui.sel_enabled.contains(&i), mod_label(m))
                    .on_hover_text(m.mod_id.as_str());
                if scroll_to == Some(i) {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    clicked = Some(i);
                    // The list handles the arrow keys, not egui's focus moving.
                    ui.memory_mut(|mem| mem.surrender_focus(response.id));
                }
                if response.double_clicked() {
                    double_clicked = Some(i);
                }
            }
        });
    if let Some(i) = clicked {
        apply_click(&mut state.ui.sel_enabled, &mut state.ui.sel_anchor, i, modifiers);
        state.ui.mods_key_list = Some(ModList::Enabled);
    }
    if let Some(i) = double_clicked {
        if i < state.config.game.mods.len() {
            state.config.game.mods.remove(i);
            state.ui.sel_enabled.clear();
            state.ui.sel_anchor = None;
        }
    }

    ui.separator();

    let count = state.config.game.mods.len();
    let selected_count = state.ui.sel_enabled.len();
    // Moving works on one mod at a time.
    let single = if selected_count == 1 {
        state.ui.sel_enabled.iter().next().copied()
    } else {
        None
    };

    ui.horizontal_wrapped(|ui| {
        let label = if selected_count > 1 {
            format!("<  Disable ({selected_count})")
        } else {
            "<  Disable".to_string()
        };
        if ui
            .add_enabled(selected_count > 0, Button::new(label))
            .on_hover_text("Click selects one mod. Ctrl+click adds or removes a mod. Shift+click selects a range.")
            .clicked()
        {
            let selection = std::mem::take(&mut state.ui.sel_enabled);
            remove_selected(&mut state.config.game.mods, &selection);
            state.ui.sel_anchor = None;
        }
        if ui.add_enabled(count > 0, Button::new("<<  Disable All")).clicked() {
            state.config.game.mods.clear();
            state.ui.sel_enabled.clear();
            state.ui.sel_anchor = None;
        }
    });
    ui.horizontal_wrapped(|ui| {
        // Already at the top: the selection is the first rows. At the bottom: the last rows.
        let at_top = state.ui.sel_enabled.iter().copied().eq(0..selected_count);
        let at_bottom = state
            .ui
            .sel_enabled
            .iter()
            .copied()
            .eq(count.saturating_sub(selected_count)..count);
        let can_top = selected_count > 0 && !at_top;
        let can_bottom = selected_count > 0 && !at_bottom;
        let top = ui
            .add_enabled(can_top, Button::new("Top"))
            .on_hover_ui(|ui| shortcut_tip(ui, "Top", "Home", "Move the selected mods to the top."));
        let bottom = ui
            .add_enabled(can_bottom, Button::new("Bottom"))
            .on_hover_ui(|ui| shortcut_tip(ui, "Bottom", "End", "Move the selected mods to the bottom."));
        let to_top = if top.clicked() {
            Some(true)
        } else if bottom.clicked() {
            Some(false)
        } else {
            None
        };
        if let Some(to_top) = to_top {
            let selection = std::mem::take(&mut state.ui.sel_enabled);
            let moved = move_selected_to_end(&mut state.config.game.mods, &selection, to_top);
            state.ui.sel_anchor = moved.first().copied();
            state.ui.sel_enabled = moved;
            state.ui.mods_key_list = Some(ModList::Enabled);
        }
    });
    ui.horizontal_wrapped(|ui| {
        let can_up = single.map_or(false, |i| i > 0);
        let can_down = single.map_or(false, |i| i + 1 < count);
        if ui.add_enabled(can_up, Button::new("Move Up")).clicked() {
            if let Some(i) = single {
                state.config.game.mods.swap(i, i - 1);
                state.ui.sel_enabled = BTreeSet::from([i - 1]);
                state.ui.sel_anchor = Some(i - 1);
            }
        }
        if ui.add_enabled(can_down, Button::new("Move Down")).clicked() {
            if let Some(i) = single {
                state.config.game.mods.swap(i, i + 1);
                state.ui.sel_enabled = BTreeSet::from([i + 1]);
                state.ui.sel_anchor = Some(i + 1);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button("Import...").clicked() {
            state.import_mods_dialog();
        }
        if ui.add_enabled(count > 0, Button::new("Export...")).clicked() {
            state.export_mods_dialog();
        }
    });
    release_keys_if_clicked_outside(state, ui, ModList::Enabled);
}

/// A button tooltip: the name in bold with its shortcut key, and a short description below.
fn shortcut_tip(ui: &mut Ui, name: &str, key: &str, description: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(RichText::new(name).strong());
        ui.label(format!(" ({key})"));
    });
    ui.label(description);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Modifiers {
        Modifiers::NONE
    }
    fn ctrl() -> Modifiers {
        Modifiers::COMMAND
    }
    fn shift() -> Modifiers {
        Modifiers::SHIFT
    }

    #[test]
    fn click_ctrl_and_shift_select_like_a_file_list() {
        let mut sel = BTreeSet::new();
        let mut anchor = None;

        apply_click(&mut sel, &mut anchor, 2, plain());
        assert_eq!(sel, BTreeSet::from([2]));

        // Shift-click 5 selects 2 to 5.
        apply_click(&mut sel, &mut anchor, 5, shift());
        assert_eq!(sel, BTreeSet::from([2, 3, 4, 5]));

        // Another Shift-click measures from the same anchor and replaces the range.
        apply_click(&mut sel, &mut anchor, 0, shift());
        assert_eq!(sel, BTreeSet::from([0, 1, 2]));

        // Ctrl-click adds a separate mod, and again removes it.
        apply_click(&mut sel, &mut anchor, 8, ctrl());
        assert_eq!(sel, BTreeSet::from([0, 1, 2, 8]));
        apply_click(&mut sel, &mut anchor, 1, ctrl());
        assert_eq!(sel, BTreeSet::from([0, 2, 8]));

        // A plain click starts over.
        apply_click(&mut sel, &mut anchor, 4, plain());
        assert_eq!(sel, BTreeSet::from([4]));
    }

    #[test]
    fn shift_click_without_an_anchor_selects_one_row() {
        let mut sel = BTreeSet::new();
        let mut anchor = None;
        apply_click(&mut sel, &mut anchor, 3, shift());
        assert_eq!(sel, BTreeSet::from([3]));
    }

    #[test]
    fn top_and_bottom_move_every_selected_row_in_order() {
        let mut list = vec!['a', 'b', 'c', 'd', 'e', 'f'];
        let moved = move_selected_to_end(&mut list, &BTreeSet::from([1, 4]), true);
        assert_eq!(list, ['b', 'e', 'a', 'c', 'd', 'f']);
        assert_eq!(moved, BTreeSet::from([0, 1]));

        let moved = move_selected_to_end(&mut list, &BTreeSet::from([0, 3]), false);
        assert_eq!(list, ['e', 'a', 'd', 'f', 'b', 'c']);
        assert_eq!(moved, BTreeSet::from([4, 5]));
    }

    #[test]
    fn keys_step_through_the_list_and_stop_at_the_ends() {
        let keys = |f: fn(&mut ListKeys)| {
            let mut k = ListKeys::default();
            f(&mut k);
            k
        };
        let up = keys(|k| k.up = true);
        let down = keys(|k| k.down = true);
        let page_up = keys(|k| k.page_up = true);
        let page_down = keys(|k| k.page_down = true);
        let home = keys(|k| k.home = true);
        let end = keys(|k| k.end = true);

        assert_eq!(step(Some(3), 10, &down, 4), Some(4));
        assert_eq!(step(Some(3), 10, &up, 4), Some(2));
        assert_eq!(step(Some(0), 10, &up, 4), Some(0));
        assert_eq!(step(Some(9), 10, &down, 4), Some(9));
        assert_eq!(step(Some(3), 10, &page_down, 4), Some(7));
        assert_eq!(step(Some(8), 10, &page_down, 4), Some(9));
        assert_eq!(step(Some(2), 10, &page_up, 4), Some(0));
        assert_eq!(step(Some(5), 10, &home, 4), Some(0));
        assert_eq!(step(Some(5), 10, &end, 4), Some(9));
        // Nothing selected yet.
        assert_eq!(step(None, 10, &down, 4), Some(0));
        assert_eq!(step(None, 10, &up, 4), Some(9));
        assert_eq!(step(None, 0, &down, 4), None);
    }

    #[test]
    fn removing_a_selection_keeps_the_other_rows_in_order() {
        let mut list = vec!['a', 'b', 'c', 'd', 'e', 'f'];
        remove_selected(&mut list, &BTreeSet::from([1, 2, 4]));
        assert_eq!(list, ['a', 'd', 'f']);
    }
}
