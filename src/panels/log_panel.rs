//! Live server output: the server's own log files, and what Arsenal captured from the process.

use egui::{RichText, TextEdit, Ui};

use crate::logfiles::FILES;
use crate::logfilter::Filter;
use crate::server::{LineKind, LogLine};
use crate::state::{AppState, LogCacheKey, LogView};

/// The server marks its lines like `SCRIPT (W):`, `RESOURCES (E):` and `ENGINE (F):`.
fn is_error(line: &LogLine) -> bool {
    line.kind == LineKind::Err
        || line.text.contains("ERROR")
        || line.text.contains("(E)")
        || line.text.contains("(F)")
}

fn is_warning(line: &LogLine) -> bool {
    line.text.contains("WARNING") || line.text.contains("(W)")
}

fn is_problem(line: &LogLine) -> bool {
    is_error(line) || is_warning(line)
}

pub fn ui(state: &mut AppState, ui: &mut Ui) {
    // Which log is shown.
    ui.horizontal(|ui| {
        crate::theme::use_highlight(ui);
        for view in LogView::ALL {
            ui.selectable_value(&mut state.ui.log_view, view, view.label());
        }
    });

    let view = state.ui.log_view;

    // Parse the filter text once per change (a regular expression is compiled here).
    if state.ui.log_cache.parsed.is_none() || state.ui.log_cache.parsed_text != state.ui.log_filter {
        state.ui.log_cache.parsed = Some(Filter::parse(&state.ui.log_filter));
        state.ui.log_cache.parsed_text = state.ui.log_filter.clone();
    }
    let filter_error = state
        .ui
        .log_cache
        .parsed
        .as_ref()
        .and_then(|f| f.error().map(str::to_string));

    let mut copy = false;
    let mut clear = false;
    ui.horizontal_wrapped(|ui| {
        let response = ui.add(
            TextEdit::singleline(&mut state.ui.log_filter)
                .hint_text("Filter...")
                .desired_width(200.0),
        );
        let response = response.on_hover_text(FILTER_HELP);
        if let Some(reason) = &filter_error {
            let color = ui.visuals().error_fg_color;
            ui.painter()
                .rect_stroke(response.rect, 3.0, egui::Stroke::new(1.5_f32, color));
            response.on_hover_text(format!("Invalid regular expression: {reason}"));
        }
        ui.checkbox(&mut state.ui.log_problems_only, "Warnings and Errors Only");
        ui.checkbox(&mut state.ui.log_autoscroll, "Auto-scroll")
            .on_hover_text("Follow new lines. Scrolling up pauses it; scroll back to the end to follow again.");
        copy = ui.button("Copy").clicked();
        clear = ui.button("Clear Log").clicked();
    });

    // Which file is being followed, so a wrong logs folder is easy to spot.
    match view.file_index() {
        Some(index) => match state.logfiles.file_path(index) {
            Some(path) => {
                ui.weak(path.display().to_string());
            }
            None => match state.logfiles.root() {
                Some(root) => {
                    ui.weak(format!("Waiting for {} in {}", FILES[index].1, root.display()));
                }
                None => {
                    ui.weak("Logs folder not set. Set the server folder or the Profile in Launch Options.");
                }
            },
        },
        None if view == LogView::Pesticide => match state.sharing_log.path() {
            Some(path) => {
                ui.weak(path.display().to_string());
            }
            None => {
                ui.weak("Pesticide folder not set. Set it on the Pesticide tab.");
            }
        },
        None => {
            ui.weak("Arsenal's own messages and anything the server prints to its console pipe.");
        }
    }
    ui.separator();

    let source = match view.file_index() {
        Some(index) => state.logfiles.lines(index),
        None if view == LogView::Pesticide => state.sharing_log.lines(),
        None => &state.server.log,
    };

    if copy {
        let text = source.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
        ui.output_mut(|o| o.copied_text = text);
    }

    let problems_only = state.ui.log_problems_only;
    let key = LogCacheKey {
        view,
        filter: state.ui.log_filter.clone(),
        problems_only,
        len: source.len(),
        first: source.front().map(|l| l.text.clone()).unwrap_or_default(),
        last: source.back().map(|l| l.text.clone()).unwrap_or_default(),
    };
    if state.ui.log_cache.key.as_ref() != Some(&key) {
        let parsed = state.ui.log_cache.parsed.take().unwrap_or(Filter::Empty);
        let indices: Vec<usize> = source
            .iter()
            .enumerate()
            .filter(|(_, l)| !problems_only || is_problem(l))
            .filter(|(_, l)| parsed.matches(&l.text))
            .map(|(i, _)| i)
            .collect();
        state.ui.log_cache.parsed = Some(parsed);
        state.ui.log_cache.indices = indices;
        state.ui.log_cache.key = Some(key);
    }
    let indices = &state.ui.log_cache.indices;

    let error_color = ui.visuals().error_fg_color;
    let warn_color = ui.visuals().warn_fg_color;
    let system_color = ui.visuals().hyperlink_color;
    let autoscroll = state.ui.log_autoscroll;

    if indices.is_empty() {
        ui.weak("Nothing to show.");
    } else {
        // The toolbar above stays put; only the lines below scroll. With Auto-scroll on, the
        // view follows new lines until you scroll up, and follows again when you scroll back to
        // the end. Only the rows on screen are built, so the whole history can be scrolled while
        // the server is running.
        let row_height =
            ui.text_style_height(&egui::TextStyle::Monospace) + ui.spacing().item_spacing.y;
        egui::ScrollArea::both()
            .id_source(("log_scroll", view.label()))
            .auto_shrink([false, false])
            .stick_to_bottom(autoscroll)
            .show_rows(ui, row_height, indices.len(), |ui, range| {
                for &index in &indices[range] {
                    let line = &source[index];
                    let mut text = RichText::new(&line.text).monospace();
                    if line.kind == LineKind::System {
                        text = text.color(system_color);
                    } else if is_error(line) {
                        text = text.color(error_color);
                    } else if is_warning(line) {
                        text = text.color(warn_color);
                    }
                    ui.add(egui::Label::new(text).wrap(false));
                }
            });
    }

    if clear {
        match view.file_index() {
            Some(index) => state.logfiles.clear(index),
            None if view == LogView::Pesticide => state.sharing_log.clear(),
            None => state.server.clear_log(),
        }
    }
}

const FILTER_HELP: &str = "Words must all appear (AND). Use | or OR for either, -word or NOT word to exclude,\n\"quotes\" for a phrase, and /regex/ for a regular expression. Not case-sensitive.";
