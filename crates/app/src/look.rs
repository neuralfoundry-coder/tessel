//! Colors and fonts of the parts drawn with egui.

use egui::{Color32, Stroke};
use render::Theme;
use winit::platform::windows::{Color, WindowExtWindows};
use winit::window::Window;

pub fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

pub fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> Color32 {
    let mix = |i: usize| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t) as u8;
    Color32::from_rgb(mix(0), mix(1), mix(2))
}

pub fn is_dark(theme: &Theme) -> bool {
    let [r, g, b] = theme.bg.map(f32::from);
    0.299 * r + 0.587 * g + 0.114 * b < 128.0
}

pub fn apply_theme(ctx: &egui::Context, theme: &Theme) {
    let mut visuals = if is_dark(theme) {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let panel = blend(theme.bg, theme.fg, 0.08);
    visuals.panel_fill = panel;
    visuals.window_fill = panel;
    visuals.window_stroke = Stroke::new(1.0, blend(theme.bg, theme.fg, 0.25));
    visuals.extreme_bg_color = rgb(theme.bg);
    visuals.override_text_color = Some(rgb(theme.fg));
    visuals.selection.bg_fill = rgb(theme.selection);
    ctx.set_theme(if is_dark(theme) {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.set_visuals(visuals);
}

/// egui ships no Hangul glyphs, so use the Windows UI fonts.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    for (index, file) in ["segoeui.ttf", "malgun.ttf", "seguisym.ttf"]
        .iter()
        .enumerate()
    {
        if let Ok(data) = std::fs::read(format!("{dir}\\Fonts\\{file}")) {
            let data = std::sync::Arc::new(egui::FontData::from_owned(data));
            fonts.font_data.insert((*file).to_owned(), data);
            for family in fonts.families.values_mut() {
                family.insert(index.min(family.len()), (*file).to_owned());
            }
        }
    }
    ctx.set_fonts(fonts);
}

/// Colors the title bar that Windows draws. By default Windows may paint it in the user's
/// accent color, on which the title can be hard to read.
pub fn apply_title_bar(window: &Window, theme: &Theme) {
    let color = |c: Color32| Color::from_rgb(c.r(), c.g(), c.b());
    // The buttons follow this.
    window.set_theme(Some(if is_dark(theme) {
        winit::window::Theme::Dark
    } else {
        winit::window::Theme::Light
    }));
    window.set_title_background_color(Some(color(blend(theme.bg, theme.fg, 0.13))));
    window.set_title_text_color(color(rgb(theme.fg)));
}
