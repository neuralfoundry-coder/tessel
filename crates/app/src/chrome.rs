//! Everything drawn with egui: tab bar, pane decorations, and overlays.

use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, Pos2, Sense, Stroke, vec2};
use protocol::SessionId;
use render::{Rect, Theme};
use term_core::{Block, BlockStatus, Frame};
use tessel_app::config::{Config, Style};
use tessel_app::keymap::Action;
use tessel_app::palette::{self, PaletteCommand, PaletteItem};

/// Tab bar height in egui points.
pub const TAB_BAR: f32 = 34.0;
/// Title bar and tab bar heights in the iTerm2 style.
pub const TITLE_BAR: f32 = 28.0;
pub const ITERM_TABS: f32 = 26.0;
/// Title line of each pane in a split iTerm2-style tab.
pub const PANE_TITLE: f32 = 20.0;
/// Space left of the grid for block marks, in points.
pub const GUTTER: f32 = 10.0;

pub enum Command {
    Run(Action),
    Palette(PaletteCommand),
    SelectTab(usize),
    CloseTab(usize),
    MoveTab(usize, usize),
    /// The tab was dragged off the tab bar.
    DropTab(usize),
    SearchChanged,
    SearchStep(bool),
    CloseOverlay,
    Confirmed,
    /// A setting and its new value.
    Set(&'static str, toml_edit::Value),
    SaveVars(Vec<(String, String)>),
    ClosePane(SessionId),
    Block(SessionId, u64, BlockAction),
    CloseWindow,
    DragWindow,
    Maximize,
}

#[derive(Clone, Copy)]
pub enum BlockAction {
    Jump,
    Copy,
    Rerun,
    Fold,
}

pub enum Confirm {
    Paste { session: SessionId, text: String },
    CloseAll { count: usize },
    Quit { running: usize },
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
    Settings(crate::settings::Settings),
}

pub struct TabView {
    /// Stays the same while the tab moves.
    pub id: SessionId,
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
    pub id: SessionId,
    pub title: String,
    pub rect: Rect,
    pub grid: Rect,
    pub frame: &'a Frame,
    pub focused: bool,
    pub selected_block: Option<u64>,
    /// Blocks with their first line, counted from the start of the scrollback.
    pub timeline: Vec<(Block, usize)>,
    pub notes: Vec<BlockNote>,
}

pub struct View<'a> {
    pub theme: &'a Theme,
    pub config: &'a Config,
    pub style: Style,
    /// Text of the title bar, if this window draws its own.
    pub title: Option<String>,
    pub window_focused: bool,
    /// The mouse was used last, so controls may appear under it.
    pub hover: bool,
    /// Height of everything above the panes, in points.
    pub top: f32,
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
    /// Controls drawn over the panes, whose clicks are not for the terminal.
    pub controls: Vec<egui::Rect>,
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
    match view.style {
        Style::Windows => tab_bar(ui, view, &mut out),
        Style::Iterm2 => iterm_bars(ui, view, &mut out),
    }
    if view.connecting {
        ui.painter().text(
            ui.ctx().content_rect().center(),
            Align2::CENTER_CENTER,
            "세션에 연결하는 중…",
            FontId::proportional(15.0),
            blend(view.theme.bg, view.theme.fg, 0.6),
        );
    }
    for pane in &view.panes {
        decorate_pane(ui, view, pane, &mut out);
    }
    let ctx = ui.ctx().clone();
    match overlay {
        Overlay::None => {}
        Overlay::Palette { .. } => show_palette(&ctx, view, overlay, &mut out),
        Overlay::Search { .. } => show_search(&ctx, view.top, overlay, &mut out),
        Overlay::Confirm(confirm) => show_confirm(&ctx, confirm, &mut out),
        Overlay::Settings(settings) => settings.show(&ctx, view.config, &mut out),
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
        let id = ui.scope_id().with(("tab", tab.id));
        let response = ui.interact(rect, id, Sense::click_and_drag());
        drag_tab(ui, view, &response, bar, index, width, out);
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
}

fn cross(painter: &egui::Painter, c: Pos2, r: f32, stroke: Stroke) {
    painter.line_segment([c + vec2(-r, -r), c + vec2(r, r)], stroke);
    painter.line_segment([c + vec2(-r, r), c + vec2(r, -r)], stroke);
}

/// Text centered in `rect`, or cut off at the right when it does not fit.
fn centered_text(painter: &egui::Painter, rect: egui::Rect, text: &str, size: f32, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), color);
    let x = (rect.center().x - galley.size().x / 2.0).max(rect.left());
    let y = rect.center().y - galley.size().y / 2.0;
    painter
        .with_clip_rect(rect.intersect(painter.clip_rect()))
        .galley(Pos2::new(x, y), galley, color);
}

/// The iTerm2 window top: a macOS title bar and the tab bar.
fn iterm_bars(ui: &mut egui::Ui, view: &View<'_>, out: &mut Output) {
    let theme = view.theme;
    let width = ui.ctx().content_rect().width();
    let shade = |t: f32| blend(theme.bg, theme.fg, t);
    let mut y = 0.0;
    if let Some(title) = &view.title {
        let bar = egui::Rect::from_min_size(Pos2::ZERO, vec2(width, TITLE_BAR));
        y = TITLE_BAR;
        let handle = ui.interact(bar, ui.scope_id().with("title"), Sense::click_and_drag());
        ui.painter().rect_filled(bar, 0.0, shade(0.15));
        ui.painter().hline(
            bar.x_range(),
            bar.bottom() - 0.5,
            Stroke::new(1.0, shade(0.04)),
        );
        let color = shade(if view.window_focused { 0.85 } else { 0.45 });
        centered_text(
            ui.painter(),
            bar.shrink2(vec2(76.0, 0.0)),
            title,
            13.0,
            color,
        );
        traffic_lights(ui, view, out);
        plus_button(ui, view, bar, out);
        if handle.double_clicked() {
            out.commands.push(Command::Maximize);
        } else if handle.drag_started_by(egui::PointerButton::Primary) {
            out.commands.push(Command::DragWindow);
        }
    }
    if view.tabs.is_empty() {
        return;
    }
    let bar = egui::Rect::from_min_size(Pos2::new(0.0, y), vec2(width, ITERM_TABS));
    ui.painter().rect_filled(bar, 0.0, shade(0.09));
    // Without a title bar the new-tab button needs room here.
    let room = if view.title.is_none() { 30.0 } else { 0.0 };
    if view.title.is_none() {
        plus_button(ui, view, bar, out);
    }
    let tab_width = (width - room) / view.tabs.len() as f32;
    for (index, tab) in view.tabs.iter().enumerate() {
        let rect = egui::Rect::from_min_size(
            Pos2::new(index as f32 * tab_width, y),
            vec2(tab_width, ITERM_TABS),
        );
        let id = ui.scope_id().with(("tab", tab.id));
        let response = ui.interact(rect, id, Sense::click_and_drag());
        drag_tab(ui, view, &response, bar, index, tab_width, out);
        let close = egui::Rect::from_center_size(
            Pos2::new(rect.left() + 14.0, rect.center().y),
            vec2(16.0, 16.0),
        );
        let close_response = ui.interact(close, id.with("close"), Sense::click());
        let active = index == view.active;
        let hovered = response.hovered() || close_response.hovered();
        let painter = ui.painter().with_clip_rect(rect);
        if active || hovered {
            painter.rect_filled(rect, 0.0, shade(if active { 0.24 } else { 0.14 }));
        }
        painter.vline(
            rect.right() - 0.5,
            rect.y_range(),
            Stroke::new(1.0, shade(0.02)),
        );
        let color = shade(if active { 0.95 } else { 0.55 });
        if hovered {
            if close_response.hovered() {
                painter.rect_filled(close, 3.0, shade(0.4));
            }
            cross(&painter, close.center(), 3.0, Stroke::new(1.2, color));
        } else if let Some(status) = tab.badge {
            painter.circle_filled(close.center(), 3.0, status_color(theme, status));
        }
        centered_text(
            &painter,
            rect.shrink2(vec2(28.0, 0.0)),
            &tab.title,
            12.0,
            color,
        );
        if index < 8 && tab_width > 90.0 {
            painter.text(
                Pos2::new(rect.right() - 8.0, rect.center().y),
                Align2::RIGHT_CENTER,
                format!("⌥{}", index + 1),
                FontId::proportional(11.0),
                shade(0.5),
            );
        }
        if close_response.clicked() || response.middle_clicked() {
            out.commands.push(Command::CloseTab(index));
        } else if response.clicked() {
            out.commands.push(Command::SelectTab(index));
        }
    }
}

/// Dragging a tab moves it along the bar, or away from it.
fn drag_tab(
    ui: &egui::Ui,
    view: &View<'_>,
    response: &egui::Response,
    bar: egui::Rect,
    index: usize,
    width: f32,
    out: &mut Output,
) {
    if response.drag_started() && index != view.active {
        out.commands.push(Command::SelectTab(index));
    }
    let Some(pointer) = ui.ctx().pointer_latest_pos() else {
        return;
    };
    let away = !bar.expand2(vec2(0.0, 24.0)).contains(pointer);
    if response.drag_stopped() && away {
        out.commands.push(Command::DropTab(index));
    } else if response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if !away {
            let last = view.tabs.len() - 1;
            let to = (((pointer.x - bar.left()) / width).max(0.0) as usize).min(last);
            if to != index && index == view.active {
                out.commands.push(Command::MoveTab(index, to));
            }
            return;
        }
        let layer = egui::LayerId::new(egui::Order::Tooltip, response.id);
        let painter = ui.ctx().layer_painter(layer);
        let ghost = egui::Rect::from_center_size(pointer + vec2(0.0, 14.0), vec2(230.0, 46.0));
        let shade = |t: f32| blend(view.theme.bg, view.theme.fg, t);
        painter.rect(
            ghost,
            8.0,
            shade(0.2),
            Stroke::new(1.0, shade(0.45)),
            egui::StrokeKind::Inside,
        );
        let (title, hint) = ghost.split_top_bottom_at_fraction(0.55);
        let inner = title.shrink2(vec2(10.0, 0.0));
        centered_text(&painter, inner, &view.tabs[index].title, 12.5, shade(0.95));
        centered_text(&painter, hint, "놓으면 새 창으로 분리", 10.5, shade(0.6));
    }
}

fn plus_button(ui: &egui::Ui, view: &View<'_>, bar: egui::Rect, out: &mut Output) {
    let shade = |t: f32| blend(view.theme.bg, view.theme.fg, t);
    let rect = egui::Rect::from_center_size(
        Pos2::new(bar.right() - 16.0, bar.center().y),
        vec2(22.0, 20.0),
    );
    let response = ui.interact(rect, ui.scope_id().with("plus"), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 4.0, shade(0.3));
    }
    let (c, stroke) = (rect.center(), Stroke::new(1.2, shade(0.7)));
    ui.painter()
        .line_segment([c - vec2(5.0, 0.0), c + vec2(5.0, 0.0)], stroke);
    ui.painter()
        .line_segment([c - vec2(0.0, 5.0), c + vec2(0.0, 5.0)], stroke);
    if response.on_hover_text("새 탭").clicked() {
        out.commands.push(Command::Run(Action::NewTab));
    }
}

fn traffic_lights(ui: &egui::Ui, view: &View<'_>, out: &mut Output) {
    let lights = [
        ([0xff, 0x5f, 0x57], "close"),
        ([0xfe, 0xbc, 0x2e], "minimize"),
        ([0x28, 0xc8, 0x40], "zoom"),
    ];
    let center = |i: usize| Pos2::new(20.0 + 20.0 * i as f32, TITLE_BAR / 2.0);
    let group =
        egui::Rect::from_min_max(center(0) - vec2(10.0, 10.0), center(2) + vec2(10.0, 10.0));
    // As on macOS, the symbols of all three appear together.
    let hovered = ui.rect_contains_pointer(group);
    let mark = Stroke::new(1.3, Color32::from_black_alpha(150));
    for (i, (color, name)) in lights.into_iter().enumerate() {
        let c = center(i);
        let area = egui::Rect::from_center_size(c, vec2(20.0, 20.0));
        let response = ui.interact(area, ui.scope_id().with(name), Sense::click());
        let fill = if view.window_focused || hovered {
            rgb(color)
        } else {
            blend(view.theme.bg, view.theme.fg, 0.35)
        };
        let painter = ui.painter();
        painter.circle_filled(c, 6.0, fill);
        if hovered {
            match i {
                0 => cross(painter, c, 2.5, mark),
                1 => drop(painter.line_segment([c - vec2(3.5, 0.0), c + vec2(3.5, 0.0)], mark)),
                _ => {
                    painter.line_segment([c - vec2(3.5, 0.0), c + vec2(3.5, 0.0)], mark);
                    painter.line_segment([c - vec2(0.0, 3.5), c + vec2(0.0, 3.5)], mark);
                }
            }
        }
        if response.clicked() {
            out.commands.push(match i {
                0 => Command::CloseWindow,
                1 => Command::Run(Action::Minimize),
                _ => Command::Maximize,
            });
        }
    }
}

fn duration_text(block: &Block) -> String {
    let time = block.duration_ms.map(crate::app::format_duration);
    let state = match block.status {
        BlockStatus::Prompt => "입력 대기".to_owned(),
        BlockStatus::Running => "실행 중".to_owned(),
        BlockStatus::Finished(Some(0)) => "성공".to_owned(),
        BlockStatus::Finished(Some(code)) => format!("코드 {code}"),
        BlockStatus::Finished(None) => "끝남".to_owned(),
    };
    time.map_or(state.clone(), |time| format!("{state} · {time}"))
}

fn command_text(block: &Block) -> String {
    let command = block.command.as_deref().unwrap_or("(알 수 없는 명령)");
    let line = command.lines().next().unwrap_or_default();
    let mut text: String = line.chars().take(200).collect();
    if text.len() < command.trim_end().len() {
        text.push('…');
    }
    text
}

/// The command timeline at the right edge, the command pinned above its scrolled output,
/// and the buttons of the block under the mouse. Returns the row holding the buttons.
fn block_controls(
    ui: &egui::Ui,
    view: &View<'_>,
    pane: &PaneChrome<'_>,
    rect: egui::Rect,
    top: f32,
    cell_h: f32,
    out: &mut Output,
) -> Option<u16> {
    let theme = view.theme;
    let shade = |t: f32| blend(theme.bg, theme.fg, t);
    let rows = usize::from(pane.frame.size.rows);
    let first = pane.frame.history_len - pane.frame.display_offset;
    let total = (rows + pane.frame.history_len) as f32;
    let commands = || {
        let ran = |b: &Block| b.status != BlockStatus::Prompt;
        pane.timeline.iter().filter(move |(b, _)| ran(b))
    };
    let painter = ui.painter().with_clip_rect(rect);
    let pointer = ui
        .ctx()
        .pointer_latest_pos()
        .filter(|p| view.hover && rect.contains(*p));

    // Timeline: as tall as the grid, so without scrollback each tick is beside its command.
    let strip = egui::Rect::from_min_max(
        Pos2::new(rect.right() - GUTTER, top),
        Pos2::new(rect.right(), top + rows as f32 * cell_h),
    );
    let tick_y = |line: usize| strip.top() + (line as f32 + 0.5) / total * strip.height();
    if commands().next().is_some() {
        out.controls.push(strip);
        let id = ui.scope_id().with(("timeline", pane.id));
        let response = ui.interact(strip, id, Sense::click());
        let near = pointer.filter(|p| strip.contains(*p)).and_then(|p| {
            let distance = |line: usize| (tick_y(line) - p.y).abs();
            commands().min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
        });
        // Failures last, so that they stay visible in a crowded timeline.
        let failed = |b: &Block| matches!(b.status, BlockStatus::Finished(Some(c)) if c != 0);
        for pass in [false, true] {
            for (block, line) in commands().filter(|(b, _)| failed(b) == pass) {
                let active = near.is_some_and(|(b, _)| b.id == block.id);
                let size = if active {
                    vec2(9.0, 5.0)
                } else {
                    vec2(5.0, 3.0)
                };
                let at = Pos2::new(strip.right() - 1.0 - size.x / 2.0, tick_y(*line));
                let tick = egui::Rect::from_center_size(at, size);
                painter.rect_filled(tick, 1.5, status_color(theme, block.status));
            }
        }
        if let Some((block, _)) = near {
            if response.clicked() {
                let jump = Command::Block(pane.id, block.id, BlockAction::Jump);
                out.commands.push(jump);
            }
            response.on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(420.0);
                ui.monospace(command_text(block));
                ui.colored_label(status_color(theme, block.status), duration_text(block));
            });
        }
    }

    // Pinned command, only while looking back so that live output is never covered.
    let pinned = pane
        .timeline
        .iter()
        .rfind(|(_, line)| *line <= first)
        .filter(|(b, line)| {
            pane.frame.display_offset > 0 && *line < first && b.status != BlockStatus::Prompt
        });
    if let Some((block, _)) = pinned {
        let bar = egui::Rect::from_min_max(
            Pos2::new(rect.left(), top - 3.0),
            Pos2::new(strip.left(), top + cell_h + 2.0),
        );
        out.controls.push(bar);
        let id = ui.scope_id().with(("pinned", pane.id));
        let response = ui.interact(bar, id, Sense::click());
        let fill = shade(if response.hovered() { 0.22 } else { 0.16 });
        painter.rect_filled(bar, 0.0, fill);
        painter.hline(bar.x_range(), bar.bottom(), Stroke::new(1.0, shade(0.3)));
        let y = bar.center().y;
        let color = status_color(theme, block.status);
        painter.circle_filled(Pos2::new(bar.left() + 8.0, y), 3.0, color);
        let right = painter
            .text(
                Pos2::new(bar.right() - 6.0, y),
                Align2::RIGHT_CENTER,
                duration_text(block),
                FontId::proportional(11.0),
                shade(0.6),
            )
            .left();
        let room = egui::Rect::from_min_max(bar.min, Pos2::new(right - 8.0, bar.bottom()));
        painter.with_clip_rect(room.intersect(rect)).text(
            Pos2::new(bar.left() + 18.0, y),
            Align2::LEFT_CENTER,
            command_text(block),
            FontId::monospace(12.5),
            rgb(theme.fg),
        );
        if response.clicked() {
            let jump = Command::Block(pane.id, block.id, BlockAction::Jump);
            out.commands.push(jump);
        }
    }

    // Buttons at the first row of the block under the mouse.
    let p = pointer.filter(|p| p.y >= top && !strip.contains(*p))?;
    let line = first + ((p.y - top) / cell_h) as usize;
    let (block, start) = pane.timeline.iter().rfind(|(_, start)| *start <= line)?;
    if !matches!(block.status, BlockStatus::Finished(_)) {
        return None;
    }
    let row = start.checked_sub(first)?;
    let fold = if block.folded { "펼치기" } else { "접기" };
    let mut buttons = vec![(fold, BlockAction::Fold), ("출력 복사", BlockAction::Copy)];
    if block.command.is_some() {
        buttons.push(("다시 입력", BlockAction::Rerun));
    }
    let font = FontId::proportional(11.0);
    let y = top + (row as f32 + 0.5) * cell_h;
    let mut right = strip.left() - 2.0;
    for (label, action) in buttons {
        let galley = painter.layout_no_wrap(label.to_owned(), font.clone(), rgb(theme.fg));
        let width = galley.size().x + 14.0;
        let button = egui::Rect::from_center_size(
            Pos2::new(right - width / 2.0, y),
            vec2(width, (cell_h + 1.0).min(20.0)),
        );
        right -= width + 3.0;
        out.controls.push(button);
        let id = ui.scope_id().with(("block", pane.id, label));
        let response = ui.interact(button, id, Sense::click());
        let fill = shade(if response.hovered() { 0.36 } else { 0.22 });
        painter.rect_filled(button, 4.0, fill);
        painter.galley(button.center() - galley.size() / 2.0, galley, rgb(theme.fg));
        if response.clicked() {
            out.commands.push(Command::Block(pane.id, block.id, action));
        }
    }
    Some(row as u16)
}

/// Dims unfocused panes, separates them with a line, and titles each one.
fn iterm_split(
    ui: &egui::Ui,
    view: &View<'_>,
    pane: &PaneChrome<'_>,
    rect: egui::Rect,
    out: &mut Output,
) {
    let theme = view.theme;
    let shade = |t: f32| blend(theme.bg, theme.fg, t);
    if !pane.focused {
        let [r, g, b] = theme.bg;
        let veil = Color32::from_rgba_unmultiplied(r, g, b, 100);
        ui.painter().rect_filled(rect, 0.0, veil);
    }
    let head = egui::Rect::from_min_size(rect.min, vec2(rect.width(), PANE_TITLE));
    out.controls.push(head);
    ui.painter()
        .rect_filled(head, 0.0, shade(if pane.focused { 0.2 } else { 0.1 }));
    let color = shade(if pane.focused { 0.85 } else { 0.5 });
    centered_text(
        ui.painter(),
        head.shrink2(vec2(24.0, 0.0)),
        &pane.title,
        11.0,
        color,
    );
    let close = egui::Rect::from_center_size(
        Pos2::new(head.left() + 12.0, head.center().y),
        vec2(16.0, 16.0),
    );
    let id = ui.scope_id().with(("close pane", pane.id));
    let response = ui.interact(close, id, Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(close, 3.0, shade(0.35));
    }
    cross(ui.painter(), close.center(), 3.0, Stroke::new(1.1, color));
    if response.clicked() {
        out.commands.push(Command::ClosePane(pane.id));
    }

    let window = ui.ctx().content_rect();
    let line = Stroke::new(1.0, shade(0.3));
    if rect.right() < window.right() - 2.0 {
        ui.painter().vline(rect.right() + 2.0, rect.y_range(), line);
    }
    if rect.bottom() < window.bottom() - 2.0 {
        ui.painter()
            .hline(rect.x_range(), rect.bottom() + 2.0, line);
    }
}

fn decorate_pane(ui: &egui::Ui, view: &View<'_>, pane: &PaneChrome<'_>, out: &mut Output) {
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
            if view.style == Style::Iterm2 {
                // iTerm2 marks prompts with a blue triangle, red after a failure.
                let color = match mark.status {
                    BlockStatus::Finished(Some(0)) => Color32::from_rgb(0x4c, 0x9a, 0xff),
                    other => status_color(theme, other),
                };
                let (x, mid) = (rect.left() + 1.5, y + cell_h / 2.0);
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        Pos2::new(x, mid - 5.0),
                        Pos2::new(x + 7.0, mid),
                        Pos2::new(x, mid + 5.0),
                    ],
                    color,
                    Stroke::NONE,
                ));
            } else {
                painter.rect_filled(bar, 1.5, status_color(theme, mark.status));
            }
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

    let hovered = block_controls(ui, view, pane, rect, top, cell_h, out);
    for note in pane.notes.iter().filter(|n| Some(n.row) != hovered) {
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

    if view.panes.len() > 1 && view.style == Style::Iterm2 {
        iterm_split(ui, view, pane, rect, out);
    } else if view.panes.len() > 1 {
        let color = if pane.focused {
            rgb(theme.ansi[4])
        } else {
            blend(theme.bg, theme.fg, 0.15)
        };
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    }
}

pub fn pressed(ctx: &egui::Context, key: Key) -> bool {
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
        .anchor(Align2::CENTER_TOP, vec2(0.0, view.top + 8.0))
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

fn show_search(ctx: &egui::Context, top: f32, overlay: &mut Overlay, out: &mut Output) {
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
        .anchor(Align2::RIGHT_TOP, vec2(-12.0, top + 8.0))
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
            Confirm::Quit { running } => {
                ui.heading("창을 닫을까요?");
                ui.label(format!("실행 중인 명령 {running}개가 종료됩니다."));
                "종료"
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
