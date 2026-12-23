//! Visual themes. Dark is the default; "System" picks light or dark from the operating system.

use egui::{Color32, Context, Id, Ui, Visuals};

use crate::metrics::Level;

const ACCENT: Color32 = Color32::from_rgb(201, 160, 84);
const ACCENT_DIM: Color32 = Color32::from_rgb(125, 96, 48);

pub fn apply(ctx: &Context, dark: bool, highlight: [u8; 3]) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    // egui's "small" text is tiny next to the normal labels. Every hint, help line and note in
    // the app uses it, so keep it just under the body size instead.
    let body_size = style
        .text_styles
        .get(&egui::TextStyle::Body)
        .map_or(14.0, |font| font.size);
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::proportional((body_size - 1.0).max(10.0)),
    );
    ctx.set_style(style);

    let mut visuals = if dark { Visuals::dark() } else { Visuals::light() };
    if dark {
        visuals.panel_fill = Color32::from_rgb(27, 29, 33);
        visuals.window_fill = Color32::from_rgb(33, 35, 40);
        visuals.extreme_bg_color = Color32::from_rgb(18, 19, 22);
        visuals.faint_bg_color = Color32::from_rgb(34, 36, 41);
        visuals.hyperlink_color = ACCENT;
    } else {
        visuals.hyperlink_color = ACCENT_DIM;
    }
    let highlight = Color32::from_rgb(highlight[0], highlight[1], highlight[2]);
    // Text marked in a text box keeps its own color, so there the highlight is toned to it.
    visuals.selection.bg_fill = readable_behind(highlight, visuals.widgets.inactive.fg_stroke.color);
    visuals.selection.stroke.color = text_on(highlight);
    ctx.set_visuals(visuals);
    ctx.data_mut(|d| d.insert_temp(Id::new(HIGHLIGHT), highlight));
}

const HIGHLIGHT: &str = "arsenal_highlight";
/// The least contrast for text that is easy to read (WCAG AA).
const READABLE: f32 = 4.5;

/// Called where rows or choices are drawn that can be selected: they show the exact highlight
/// color, with black or white text on it.
pub fn use_highlight(ui: &mut Ui) {
    if let Some(color) = ui.data(|d| d.get_temp::<Color32>(Id::new(HIGHLIGHT))) {
        ui.visuals_mut().selection.bg_fill = color;
    }
}

/// Black or white, whichever is easier to read on this color.
pub fn text_on(fill: Color32) -> Color32 {
    if contrast(fill, Color32::WHITE) >= contrast(fill, Color32::BLACK) {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

/// The color darkened, or lightened behind dark text, until the text can be read on it.
fn readable_behind(color: Color32, text: Color32) -> Color32 {
    let end = if text_on(text) == Color32::BLACK { 0.0 } else { 255.0 };
    for step in 0..=20 {
        let t = step as f32 / 20.0;
        let mix = |c: u8| (c as f32 + (end - c as f32) * t).round() as u8;
        let toned = Color32::from_rgb(mix(color.r()), mix(color.g()), mix(color.b()));
        if contrast(toned, text) >= READABLE {
            return toned;
        }
    }
    color
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let light = |c: Color32| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

/// Green, yellow or red for a load level, readable on both the dark and the light theme.
pub fn level_color(level: Level, dark: bool) -> Color32 {
    match (level, dark) {
        (Level::Normal, dark) => ok_color(dark),
        (Level::Warning, true) => Color32::from_rgb(235, 190, 70),
        (Level::Warning, false) => Color32::from_rgb(150, 100, 0),
        (Level::Critical, true) => Color32::from_rgb(240, 90, 90),
        (Level::Critical, false) => Color32::from_rgb(190, 30, 30),
    }
}

pub fn ok_color(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(110, 200, 130)
    } else {
        Color32::from_rgb(30, 130, 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Highlight;

    #[test]
    fn text_is_readable_on_every_highlight_color_in_both_themes() {
        for custom in [[0, 0, 0], [255, 255, 255], [128, 128, 128], [0, 255, 0]] {
            for choice in Highlight::ALL {
                let [r, g, b] = choice.rgb(custom);
                let color = Color32::from_rgb(r, g, b);
                assert!(contrast(color, text_on(color)) >= READABLE, "{choice:?}");
                for theme in [Visuals::dark(), Visuals::light()] {
                    let text = theme.widgets.inactive.fg_stroke.color;
                    assert!(contrast(readable_behind(color, text), text) >= READABLE, "{choice:?}");
                }
            }
        }
    }
}
