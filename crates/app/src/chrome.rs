//! Everything drawn with egui: tab bar, pane decorations, and overlays.

use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, Pos2, Sense, Stroke, vec2};
use protocol::SessionId;
use render::{Rect, Theme};
use term_core::{BlockStatus, Frame};
use tessel_app::keymap::Action;
use tessel_app::palette::{self, PaletteCommand, PaletteItem};

/// Tab bar height in egui points.
pub const TAB_BAR: f32 = 34.0;
/// Space left of the grid for block marks, in points.
pub const GUTTER: f32 = 10.0;

pub enum Command {
    Run(Action),
    Palette(PaletteCommand),
    SelectTab(usize),
    CloseTab(usize),
    SearchChanged,
    SearchStep(bool),
    CloseOverlay,
    Confirmed,
}

pub enum Confirm {
    Paste { session: SessionId, text: String },
    CloseAll { count: usize },
}

pub enum Overlay {
    None,
    Palette {
        query: String,
        selected: usize,
        items: Vec<PaletteItem>,
        fresh: bool,
    },
    Search {
        query: String,
        case_sensitive: bool,
        total: usize,
        current: Option<usize>,
        fresh: bool,
    },
    Confirm(Confirm),
}

pub struct TabView {
    pub title: String,
    pub badge: Option<BlockStatus>,
}

/// A finished block's summary, drawn at the right end of its first row.
pub struct BlockNote {
    pub row: u16,
    pub text: String,
    pub failed: bool,
}

pub struct PaneChrome<'a> {
    pub rect: Rect,
    pub grid: Rect,
    pub frame: &'a Frame,
    pub focused: bool,
    pub selected_block: Option<u64>,
    pub notes: Vec<BlockNote>,
}

pub struct View<'a> {
    pub theme: &'a Theme,
    pub tabs: Vec<TabView>,
    pub active: usize,
    pub panes: Vec<PaneChrome<'a>>,
    pub cell: (f32, f32),
    pub toasts: Vec<String>,
    pub connecting: bool,
}

/// Screen area, in points, that the overlay covers and the panes must not react to.
#[derive(Default)]
pub struct Output {
    pub commands: Vec<Command>,
    pub overlay_rect: Option<egui::Rect>,
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> Color32 {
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

pub fn show(ui: &mut egui::Ui, view: &View<'_>, overlay: &mut Overlay) -> Output {
    let mut out = Output::default();
    tab_bar(ui, view, &mut out);
    for pane in &view.panes {
        decorate_pane(ui, view, pane);
    }
    let ctx = ui.ctx().clone();
    match overlay {
        Overlay::None => {}
        Overlay::Palette { .. } => show_palette(&ctx, view, overlay, &mut out),
        Overlay::Search { .. } => show_search(&ctx, overlay, &mut out),
        Overlay::Confirm(confirm) => show_confirm(&ctx, confirm, &mut out),
    }
    show_toasts(&ctx, view);
    out
}

fn status_color(theme: &Theme, status: BlockStatus) -> Color32 {
    match status {
        BlockStatus::Prompt => blend(theme.bg, theme.fg, 0.35),
        BlockStatus::Running => rgb(theme.ansi[4]),
        BlockStatus::Finished(Some(0)) => rgb(theme.ansi[2]),
        BlockStatus::Finished(None) => blend(theme.bg, theme.fg, 0.45),
        BlockStatus::Finished(Some(_)) => rgb(theme.ansi[1]),
    }
}

fn tab_bar(ui: &mut egui::Ui, view: &View<'_>, out: &mut Output) {
    let theme = view.theme;
    let fill = blend(theme.bg, theme.fg, 0.08);
    let bar = egui::Rect::from_min_size(Pos2::ZERO, vec2(ui.ctx().content_rect().width(), TAB_BAR));
    ui.painter().rect_filled(bar, 0.0, fill);

    const BUTTONS: f32 = 72.0;
    let count = view.tabs.len().max(1) as f32;
    let width = ((bar.width() - BUTTONS) / count).clamp(48.0, 220.0);
    let font = FontId::proportional(13.0);
    let mut x = 0.0;
    for (index, tab) in view.tabs.iter().enumerate() {
        let rect = egui::Rect::from_min_size(Pos2::new(x, 0.0), vec2(width, TAB_BAR));
        x += width;
        let id = ui.scope_id().with(("tab", index));
        let response = ui.interact(rect, id, Sense::click());
        let active = index == view.active;
        let back = if active {
            rgb(theme.bg)
        } else if response.hovered() {
            blend(theme.bg, theme.fg, 0.14)
        } else {
            fill
        };
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, back);
        if active {
            let line = egui::Rect::from_min_size(rect.min, vec2(width, 2.0));
            painter.rect_filled(line, 0.0, rgb(theme.ansi[4]));
        }
        let mut text_x = rect.left() + 10.0;
        if let Some(status) = tab.badge {
            painter.circle_filled(
                Pos2::new(text_x + 3.0, rect.center().y),
                3.0,
                status_color(theme, status),
            );
            text_x += 12.0;
        }
        let color = if active {
            rgb(theme.fg)
        } else {
            blend(theme.bg, theme.fg, 0.65)
        };
        let clip = egui::Rect::from_min_max(
            rect.min,
            Pos2::new((rect.right() - 24.0).max(rect.left()), rect.bottom()),
        );
        painter.with_clip_rect(clip).text(
            Pos2::new(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            &tab.title,
            font.clone(),
            color,
        );
        let close = egui::Rect::from_center_size(
            Pos2::new(rect.right() - 13.0, rect.center().y),
            vec2(18.0, 18.0),
        );
        let close_response = ui.interact(close, id.with("close"), Sense::click());
        if active || response.hovered() || close_response.hovered() {
            if close_response.hovered() {
                painter.rect_filled(close, 4.0, blend(theme.bg, theme.fg, 0.25));
            }
            let stroke = Stroke::new(1.2, color);
            let c = close.center();
            painter.line_segment([c + vec2(-3.5, -3.5), c + vec2(3.5, 3.5)], stroke);
            painter.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], stroke);
        }
        if close_response.clicked() || response.middle_clicked() {
            out.commands.push(Command::CloseTab(index));
        } else if response.clicked() {
            out.commands.push(Command::SelectTab(index));
        }
        response.on_hover_text(&tab.title);
    }

    let buttons = [
        ("+", Action::NewTab, "새 탭"),
        ("…", Action::CommandPalette, "명령 팔레트"),
    ];
    for (label, action, hint) in buttons {
        let rect = egui::Rect::from_min_size(Pos2::new(x + 4.0, 4.0), vec2(28.0, TAB_BAR - 8.0));
        x += 32.0;
        let response = ui.interact(rect, ui.scope_id().with(label), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, 4.0, blend(theme.bg, theme.fg, 0.2));
        }
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(17.0),
            rgb(theme.fg),
        );
        if response.on_hover_text(hint).clicked() {
            out.commands.push(Command::Run(action));
        }
    }
    if view.connecting {
        ui.painter().text(
            ui.ctx().content_rect().center(),
            Align2::CENTER_CENTER,
            "세션에 연결하는 중…",
            FontId::proportional(15.0),
            blend(theme.bg, theme.fg, 0.6),
        );
    }
}

fn decorate_pane(ui: &egui::Ui, view: &View<'_>, pane: &PaneChrome<'_>) {
    let ppp = ui.ctx().pixels_per_point();
    let theme = view.theme;
    let to_points = |r: &Rect| {
        egui::Rect::from_min_size(Pos2::new(r.x / ppp, r.y / ppp), vec2(r.w / ppp, r.h / ppp))
    };
    let rect = to_points(&pane.rect);
    let painter = ui.painter().with_clip_rect(rect);
    let (cell_w, cell_h) = (view.cell.0 / ppp, view.cell.1 / ppp);
    let top = pane.grid.y / ppp;

    let mut current = None;
    for row in 0..usize::from(pane.frame.size.rows) {
        if let Some(mark) = pane.frame.marks.get(row).copied().flatten() {
            current = Some(mark);
            let y = top + row as f32 * cell_h;
            let bar = egui::Rect::from_min_size(
                Pos2::new(rect.left() + 3.0, y + 2.0),
                vec2(3.0, (cell_h - 4.0).max(2.0)),
            );
            painter.rect_filled(bar, 1.5, status_color(theme, mark.status));
            if mark.folded {
                painter.text(
                    Pos2::new(rect.right() - 14.0, y + cell_h / 2.0),
                    Align2::RIGHT_CENTER,
                    "⋯ 접힘",
                    FontId::proportional(11.0),
                    blend(theme.bg, theme.fg, 0.6),
                );
            }
        }
        if let (Some(mark), Some(selected)) = (current, pane.selected_block)
            && mark.block == selected
        {
            let y = top + row as f32 * cell_h;
            let line = egui::Rect::from_min_size(Pos2::new(rect.left(), y), vec2(1.5, cell_h));
            painter.rect_filled(line, 0.0, rgb(theme.ansi[4]));
        }
    }

    for note in &pane.notes {
        // Skip the note when terminal text already occupies that part of the row.
        let cols = usize::from(pane.frame.size.cols);
        let needed = ((note.text.chars().count() as f32 * 7.0 + 20.0) / cell_w).ceil() as usize;
        let start = usize::from(note.row) * cols;
        let Some(cells) = pane.frame.cells.get(start..start + cols) else {
            continue;
        };
        if needed >= cols || cells[cols - needed..].iter().any(|c| c.ch != ' ') {
            continue;
        }
        let color = if note.failed {
            rgb(theme.ansi[1])
        } else {
            blend(theme.bg, theme.fg, 0.45)
        };
        painter.text(
            Pos2::new(
                rect.right() - 14.0,
                top + (f32::from(note.row) + 0.5) * cell_h,
            ),
            Align2::RIGHT_CENTER,
            &note.text,
            FontId::proportional(11.0),
            color,
        );
    }

    let (rows, history) = (
        f32::from(pane.frame.size.rows),
        pane.frame.history_len as f32,
    );
    if pane.frame.display_offset > 0 {
        let total = rows + history;
        let height = (rect.height() * rows / total).max(20.0);
        let progress = 1.0 - pane.frame.display_offset as f32 / history.max(1.0);
        let y = rect.top() + (rect.height() - height) * progress;
        let bar = egui::Rect::from_min_size(Pos2::new(rect.right() - 5.0, y), vec2(4.0, height));
        painter.rect_filled(bar, 2.0, blend(theme.bg, theme.fg, 0.4));
    }

    if view.panes.len() > 1 {
        let color = if pane.focused {
            rgb(theme.ansi[4])
        } else {
            blend(theme.bg, theme.fg, 0.15)
        };
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    }
}

fn pressed(ctx: &egui::Context, key: Key) -> bool {
    ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key))
}

fn show_palette(ctx: &egui::Context, view: &View<'_>, overlay: &mut Overlay, out: &mut Output) {
    let Overlay::Palette {
        query,
        selected,
        items,
        fresh,
    } = overlay
    else {
        return;
    };
    if pressed(ctx, Key::Escape) {
        out.commands.push(Command::CloseOverlay);
        return;
    }
    let (up, down) = (pressed(ctx, Key::ArrowUp), pressed(ctx, Key::ArrowDown));
    let enter = pressed(ctx, Key::Enter);
    let width = (ctx.content_rect().width() - 40.0).clamp(200.0, 560.0);
    let response = egui::Window::new("palette")
        .title_bar(false)
        .resizable(false)
        .anchor(Align2::CENTER_TOP, vec2(0.0, TAB_BAR + 8.0))
        .fixed_size(vec2(width, 360.0))
        .show(ctx, |ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text("명령, 프로필, 열린 탭 검색")
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(fresh) {
                edit.request_focus();
            }
            if edit.changed() {
                *selected = 0;
            }
            let matches = palette::filter(query, items);
            let last = matches.len().saturating_sub(1);
            if down {
                *selected = if *selected >= last { 0 } else { *selected + 1 };
            }
            if up {
                *selected = selected.checked_sub(1).unwrap_or(last);
            }
            *selected = (*selected).min(last);
            ui.add_space(4.0);
            if matches.is_empty() {
                ui.weak("일치하는 항목이 없습니다.");
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, item) in matches.iter().enumerate() {
                        let (rect, response) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                        let active = index == *selected;
                        if active || response.hovered() {
                            let amount = if active { 0.25 } else { 0.15 };
                            let fill = blend(view.theme.bg, view.theme.fg, amount);
                            ui.painter().rect_filled(rect, 4.0, fill);
                        }
                        if active && (up || down) {
                            response.scroll_to_me(None);
                        }
                        let y = rect.center().y;
                        ui.painter().text(
                            Pos2::new(rect.left() + 8.0, y),
                            Align2::LEFT_CENTER,
                            &item.label,
                            FontId::proportional(13.5),
                            rgb(view.theme.fg),
                        );
                        if let Some(shortcut) = &item.shortcut {
                            ui.painter().text(
                                Pos2::new(rect.right() - 8.0, y),
                                Align2::RIGHT_CENTER,
                                shortcut,
                                FontId::proportional(12.0),
                                blend(view.theme.bg, view.theme.fg, 0.55),
                            );
                        }
                        if response.clicked() || (active && enter) {
                            out.commands.push(Command::Palette(item.command.clone()));
                        }
                    }
                });
        });
    out.overlay_rect = response.map(|r| r.response.rect);
}

fn show_search(ctx: &egui::Context, overlay: &mut Overlay, out: &mut Output) {
    let Overlay::Search {
        query,
        case_sensitive,
        total,
        current,
        fresh,
    } = overlay
    else {
        return;
    };
    if pressed(ctx, Key::Escape) {
        out.commands.push(Command::CloseOverlay);
        return;
    }
    // Enter moves toward older output first, since the search starts at the bottom.
    if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter)) {
        out.commands.push(Command::SearchStep(true));
    } else if pressed(ctx, Key::Enter) {
        out.commands.push(Command::SearchStep(false));
    }
    let response = egui::Window::new("search")
        .title_bar(false)
        .resizable(false)
        .anchor(Align2::RIGHT_TOP, vec2(-12.0, TAB_BAR + 8.0))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(query)
                        .hint_text("검색")
                        .desired_width(200.0),
                );
                if std::mem::take(fresh) {
                    edit.request_focus();
                }
                let case = ui
                    .selectable_label(*case_sensitive, "Aa")
                    .on_hover_text("대소문자 구분");
                if case.clicked() {
                    *case_sensitive = !*case_sensitive;
                }
                if edit.changed() || case.clicked() {
                    out.commands.push(Command::SearchChanged);
                }
                let position = current.map_or(0, |c| c + 1);
                ui.label(format!("{position}/{total}"));
                if ui.button("↑").on_hover_text("이전 (Enter)").clicked() {
                    out.commands.push(Command::SearchStep(false));
                }
                if ui.button("↓").on_hover_text("다음 (Shift+Enter)").clicked() {
                    out.commands.push(Command::SearchStep(true));
                }
                if ui.button("✕").on_hover_text("닫기 (Esc)").clicked() {
                    out.commands.push(Command::CloseOverlay);
                }
            });
        });
    out.overlay_rect = response.map(|r| r.response.rect);
}

fn show_confirm(ctx: &egui::Context, confirm: &Confirm, out: &mut Output) {
    if pressed(ctx, Key::Escape) {
        out.commands.push(Command::CloseOverlay);
        return;
    }
    if pressed(ctx, Key::Enter) {
        out.commands.push(Command::Confirmed);
        return;
    }
    egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
        ui.set_max_width(480.0);
        let action = match confirm {
            Confirm::Paste { text, .. } => {
                ui.heading(format!("{}줄을 붙여넣을까요?", text.lines().count()));
                ui.label("줄바꿈이 있으면 명령이 바로 실행될 수 있습니다.");
                let mut preview: String = text.chars().take(600).collect();
                if preview.len() < text.len() {
                    preview.push('…');
                }
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.monospace(preview);
                    });
                "붙여넣기"
            }
            Confirm::CloseAll { count } => {
                ui.heading("모든 세션을 종료할까요?");
                ui.label(format!(
                    "실행 중인 셸 {count}개와 그 안의 프로그램이 종료됩니다."
                ));
                "모두 종료"
            }
        };
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(format!("{action} (Enter)")).clicked() {
                out.commands.push(Command::Confirmed);
            }
            if ui.button("취소 (Esc)").clicked() {
                out.commands.push(Command::CloseOverlay);
            }
        });
    });
}

fn show_toasts(ctx: &egui::Context, view: &View<'_>) {
    if view.toasts.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::unique("toasts"))
        .order(egui::Order::Foreground)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-12.0, -12.0))
        .interactable(false)
        .show(ctx, |ui| {
            for toast in &view.toasts {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(toast);
                });
            }
        });
}
