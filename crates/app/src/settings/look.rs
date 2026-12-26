//! The pages for the window, the font and the colors.

use egui::{FontFamily as EguiFamily, FontId, Key, RichText, Sense, TextEdit, vec2};
use term_core::CursorShape;
use tessel_app::config::{self, Edit, LINE_HEIGHTS, OPACITIES, PADDINGS, Style, hex};

use super::{Draft, Settings, choose, grid, radio};
use crate::chrome::{Command, Output, pressed};

const SAMPLE: &str = "Aa 0Oo 1lI {}=> ";
const KOREAN_SAMPLE: &str = "Aa 0Oo 1lI {}=> 가나다";
/// Fonts with every Chinese character can be larger than all others together.
const LARGEST_SAMPLE: usize = 32 << 20;

pub fn window(ui: &mut egui::Ui, transparency: Option<bool>, draft: &mut Draft<'_>) {
    let config = draft.config;
    grid("look", ui, |ui| {
        let styles = [
            (Style::Mac, "mac", "Mac"),
            (Style::Windows, "windows", "Windows"),
        ];
        ui.label("창 모양");
        if let Some((style, id)) = radio(ui, config.appearance, &styles) {
            draft.set("appearance", id, |c| c.appearance = style);
        }
        ui.end_row();
        ui.label("기본 단축키");
        if let Some((style, id)) = radio(ui, config.shortcuts, &styles) {
            draft.set("shortcuts", id, |c| c.shortcuts = style);
        }
        ui.end_row();

        ui.label("커서 모양");
        let shapes = [
            (CursorShape::Block, "block", "블록"),
            (CursorShape::Beam, "beam", "막대"),
            (CursorShape::Underline, "underline", "밑줄"),
        ];
        if let Some((shape, id)) = radio(ui, config.cursor.shape, &shapes) {
            draft.set("cursor.shape", id, |c| c.cursor.shape = shape);
        }
        ui.end_row();
        ui.label("");
        let mut blink = config.cursor.blink;
        if ui.checkbox(&mut blink, "커서 깜빡임").changed() {
            draft.set("cursor.blink", blink, |c| c.cursor.blink = blink);
        }
        ui.end_row();

        ui.label("안쪽 여백");
        let mut padding = config.padding;
        if ui
            .add(
                egui::Slider::new(&mut padding, PADDINGS)
                    .step_by(1.0)
                    .fixed_decimals(0),
            )
            .changed()
        {
            draft.set("window.padding", f64::from(padding), |c| {
                c.padding = padding
            });
        }
        ui.end_row();

        ui.label("배경 불투명도");
        ui.vertical(|ui| {
            let supported = transparency != Some(false);
            let (min, max) = (OPACITIES.start() * 100.0, OPACITIES.end() * 100.0);
            let mut percent = (config.opacity * 100.0).round();
            let slider = egui::Slider::new(&mut percent, min..=max)
                .step_by(1.0)
                .fixed_decimals(0)
                .suffix("%");
            if ui.add_enabled(supported, slider).changed() {
                let opacity = percent / 100.0;
                let written = f64::from(percent.round()) / 100.0;
                draft.set("window.opacity", written, |c| c.opacity = opacity);
            }
            if !supported {
                ui.weak("이 그래픽 장치에서는 투명한 배경을 쓸 수 없습니다.");
            }
        });
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.weak("vim처럼 커서 모양을 직접 정하는 프로그램에서는 그 모양을 따릅니다.");
}

/// The name under which egui knows the sample of a font.
pub fn sample_name(family: &str) -> String {
    format!("sample:{family}")
}

pub fn can_sample(file: &[u8]) -> bool {
    file.len() <= LARGEST_SAMPLE
}

impl Settings {
    pub(super) fn font(&mut self, ui: &mut egui::Ui, draft: &mut Draft<'_>, out: &mut Output) {
        let config = draft.config;
        grid("font", ui, |ui| {
            ui.label("글자 크기");
            let mut size = config.font.size_pt;
            // Larger sizes can be typed.
            let slider = egui::Slider::new(&mut size, 6.0..=32.0)
                .step_by(0.5)
                .clamping(egui::SliderClamping::Never);
            if ui.add(slider).changed() {
                let size = size.clamp(*config::FONT_SIZES.start(), *config::FONT_SIZES.end());
                draft.set("font.size", f64::from(size), |c| c.font.size_pt = size);
            }
            ui.end_row();
            ui.label("줄 높이");
            let mut height = config.font.line_height;
            if ui
                .add(egui::Slider::new(&mut height, LINE_HEIGHTS).step_by(0.05))
                .changed()
            {
                let written = (f64::from(height) * 100.0).round() / 100.0;
                draft.set("font.line_height", written, |c| c.font.line_height = height);
            }
            ui.end_row();
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let search = TextEdit::singleline(&mut self.font_query)
                .hint_text("글꼴 검색")
                .desired_width(220.0);
            ui.add(search);
            ui.checkbox(&mut self.all_fonts, "고정폭이 아닌 글꼴도 보기");
        });
        let current = &config.font.family;
        if !self
            .fonts
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(current))
        {
            ui.weak(format!(
                "`{current}` 글꼴이 설치되어 있지 않아 다른 글꼴로 표시합니다."
            ));
        }
        ui.add_space(4.0);

        let query = self.font_query.trim().to_lowercase();
        let names: Vec<&str> = self
            .fonts
            .iter()
            .filter(|f| self.all_fonts || f.monospaced || f.name == *current)
            .map(|f| f.name.as_str())
            .filter(|name| name.to_lowercase().contains(&query))
            .collect();
        if names.is_empty() {
            ui.weak("일치하는 글꼴이 없습니다.");
            return;
        }
        let selected = names.iter().position(|n| n.eq_ignore_ascii_case(current));
        let mut picked = None;
        let (up, down) = (
            pressed(ui.ctx(), Key::ArrowUp),
            pressed(ui.ctx(), Key::ArrowDown),
        );
        if up || down {
            let next = match selected {
                Some(i) if up => i.saturating_sub(1),
                Some(i) => (i + 1).min(names.len() - 1),
                None => 0,
            };
            picked = Some(next);
        }

        const ROW: f32 = 28.0;
        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if let Some(row) = picked {
            // Keeps the row in the middle while the arrow keys walk through the list.
            let middle = row as f32 * ROW - ui.available_height() / 2.0;
            area = area.vertical_scroll_offset(middle.max(0.0));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        area.show_rows(ui, ROW, names.len(), |ui, rows| {
            let mut loading = false;
            for index in rows {
                let name = names[index];
                let size = vec2(ui.available_width(), ROW);
                let (rect, response) = ui.allocate_exact_size(size, Sense::CLICK);
                let active = selected == Some(index);
                let visuals = ui.visuals();
                if active {
                    ui.painter()
                        .rect_filled(rect, 4.0, visuals.selection.bg_fill);
                } else if response.hovered() {
                    ui.painter()
                        .rect_filled(rect, 4.0, visuals.widgets.hovered.bg_fill);
                }
                let color = ui.visuals().text_color();
                let painter = ui.painter().with_clip_rect(rect);
                painter.text(
                    rect.left_center() + vec2(8.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(13.0),
                    color,
                );
                let family = EguiFamily::Name(sample_name(name).into());
                let known = ui
                    .ctx()
                    .fonts(|f| f.definitions().families.contains_key(&family));
                if known {
                    let font = FontId::new(14.0, family);
                    let korean = ui.ctx().fonts_mut(|f| f.has_glyph(&font, '가'));
                    painter.text(
                        egui::pos2(rect.left() + rect.width() * 0.5, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        if korean { KOREAN_SAMPLE } else { SAMPLE },
                        font,
                        color,
                    );
                } else if !std::mem::replace(&mut loading, true) {
                    // One in each frame, to keep the list responsive.
                    out.commands.push(Command::LoadFont(name.to_owned()));
                }
                if response.clicked() {
                    picked = Some(index);
                }
            }
        });
        if let Some(name) = picked.map(|i| names[i]).filter(|n| n != current) {
            draft.set("font.family", name, |c| c.font.family = name.to_owned());
        }
    }

    pub(super) fn colors(&mut self, ui: &mut egui::Ui, draft: &mut Draft<'_>) {
        let config = draft.config;
        let name = config.theme.clone();
        let theme = config.theme();
        let builtin = config::builtin_theme(&name);
        ui.horizontal(|ui| {
            ui.label("테마");
            let themes = config.themes.keys().map(String::as_str);
            if let Some(name) = choose(ui, "theme", &name, themes) {
                draft.set("theme", name, |c| c.theme = name.to_owned());
            }
            if ui
                .button("복제")
                .on_hover_text("내 테마로 복사해 고칩니다")
                .clicked()
            {
                let copy = (1..)
                    .map(|n| match n {
                        1 => "내 테마".to_owned(),
                        n => format!("내 테마 {n}"),
                    })
                    .find(|n| !config.themes.contains_key(n))
                    .unwrap_or_default();
                let mut edits = config::theme_edits(&copy, &theme);
                edits.push(Edit::set("theme", copy.as_str()));
                let theme = theme.clone();
                draft.change(edits, |c| {
                    c.themes.insert(copy.clone(), theme);
                    c.theme = copy;
                });
            }
            match &builtin {
                Some(original) if *original != theme => {
                    if ui.button("원래 색으로").clicked() {
                        let original = original.clone();
                        draft.change(vec![Edit::at(["themes", &name], None)], |c| {
                            c.themes.insert(name.clone(), original);
                        });
                    }
                }
                None if ui.button("삭제").clicked() => {
                    let next = "Tessel Dark";
                    let edits = vec![Edit::at(["themes", &name], None), Edit::set("theme", next)];
                    draft.change(edits, |c| {
                        c.themes.remove(&name);
                        c.theme = next.to_owned();
                    });
                }
                _ => {}
            }
        });
        if builtin.is_none() {
            ui.horizontal(|ui| {
                ui.label("이름");
                let new = self.text_field(ui, "theme name", &name, 220.0);
                if let Some(new) = new.filter(|n| !n.is_empty() && !config.themes.contains_key(n)) {
                    let mut edits = config::theme_edits(&new, &theme);
                    edits.push(Edit::set("theme", new.as_str()));
                    edits.push(Edit::at(["themes", &name], None));
                    let theme = theme.clone();
                    draft.change(edits, |c| {
                        c.themes.remove(&name);
                        c.themes.insert(new.clone(), theme);
                        c.theme = new;
                    });
                }
            });
        }
        ui.add_space(8.0);

        let base = [
            ("글자", "fg", theme.fg),
            ("배경", "bg", theme.bg),
            ("커서", "cursor", theme.cursor),
            ("선택 영역", "selection", theme.selection),
            ("검색 결과", "search", theme.search),
            ("현재 검색 결과", "search_active", theme.search_active),
        ];
        egui::Grid::new("base colors")
            .num_columns(4)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                for (index, (label, key, color)) in base.into_iter().enumerate() {
                    ui.label(label);
                    if let Some(color) = self.color(ui, key, color) {
                        let mut theme = theme.clone();
                        *match key {
                            "fg" => &mut theme.fg,
                            "bg" => &mut theme.bg,
                            "cursor" => &mut theme.cursor,
                            "selection" => &mut theme.selection,
                            "search" => &mut theme.search,
                            _ => &mut theme.search_active,
                        } = color;
                        let edit = Edit::at(["themes", &name, key], Some(hex(color).into()));
                        draft.change(vec![edit], |c| _ = c.themes.insert(name.clone(), theme));
                    }
                    if index % 2 == 1 {
                        ui.end_row();
                    }
                }
            });

        ui.add_space(10.0);
        ui.label(RichText::new("ANSI 16색").strong());
        ui.add_space(4.0);
        const NAMES: [&str; 8] = [
            "검정", "빨강", "초록", "노랑", "파랑", "자홍", "청록", "흰색",
        ];
        egui::Grid::new("ansi colors")
            .num_columns(4)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for (row, label) in NAMES.into_iter().enumerate() {
                    for (index, label) in
                        [(row, label.to_owned()), (row + 8, format!("밝은 {label}"))]
                    {
                        ui.label(label);
                        let id = format!("ansi{index}");
                        if let Some(color) = self.color(ui, &id, theme.ansi[index]) {
                            let mut theme = theme.clone();
                            theme.ansi[index] = color;
                            let all: toml_edit::Array =
                                theme.ansi.iter().map(|c| hex(*c)).collect();
                            let edit = Edit::at(["themes", &name, "ansi"], Some(all.into()));
                            draft.change(vec![edit], |c| _ = c.themes.insert(name.clone(), theme));
                        }
                    }
                    ui.end_row();
                }
            });
    }

    /// A color button with its value as text; returns a new color.
    fn color(&mut self, ui: &mut egui::Ui, id: &str, current: [u8; 3]) -> Option<[u8; 3]> {
        ui.horizontal(|ui| {
            let mut color = current;
            let changed = ui.color_edit_button_srgb(&mut color).changed();
            let typed = self.text_field(ui, id, &hex(current), 68.0);
            let typed = typed.and_then(|t| config::parse_hex(&t));
            typed.or(changed.then_some(color)).filter(|c| *c != current)
        })
        .inner
    }
}
