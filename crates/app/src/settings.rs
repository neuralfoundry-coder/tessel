//! The settings window. Changes to the general page go straight to the config file, which
//! every window watches; environment variables are saved with a button.

use egui::{Align2, Key, RichText, TextEdit, vec2};
use tessel_app::config::{CloseButton, Config, Style};
use tessel_app::keymap::Action;

use crate::chrome::{Command, Output, pressed};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Environment,
}

struct Var {
    name: String,
    value: String,
    visible: bool,
}

pub struct Settings {
    page: Page,
    vars: Vec<Var>,
    /// There are changes that the button has not saved yet.
    changed: bool,
    /// Set while the slider moves, so that the file is written once, at the end.
    font_size: Option<f32>,
}

impl Settings {
    pub fn new(vars: Vec<(String, String)>) -> Self {
        let vars = vars.into_iter().map(|(name, value)| Var {
            name,
            value,
            visible: false,
        });
        Self {
            page: Page::General,
            vars: vars.collect(),
            changed: false,
            font_size: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, config: &Config, out: &mut Output) {
        if pressed(ctx, Key::Escape) {
            out.commands.push(Command::CloseOverlay);
            return;
        }
        let area = ctx.content_rect().size();
        let size = vec2((area.x - 40.0).min(640.0), (area.y - 80.0).min(460.0));
        let response = egui::Window::new("settings")
            .title_bar(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size(size)
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.horizontal(|ui| {
                    ui.heading("설정");
                    ui.add_space(12.0);
                    ui.selectable_value(&mut self.page, Page::General, "일반");
                    ui.selectable_value(&mut self.page, Page::Environment, "환경 변수");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("닫기 (Esc)").clicked() {
                            out.commands.push(Command::CloseOverlay);
                        }
                        if ui.button("설정 파일 열기").clicked() {
                            out.commands.push(Command::Run(Action::OpenConfig));
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        Page::General => self.general(ui, config, out),
                        Page::Environment => self.environment(ui, out),
                    });
            });
        out.overlay_rect = response.map(|r| r.response.rect);
    }

    fn general(&mut self, ui: &mut egui::Ui, config: &Config, out: &mut Output) {
        let mut set = |key: &'static str, value: toml_edit::Value| {
            out.commands.push(Command::Set(key, value));
        };
        egui::Grid::new("general")
            .num_columns(2)
            .spacing([24.0, 10.0])
            .show(ui, |ui| {
                const STYLES: [(Style, &str, &str); 2] = [
                    (Style::Iterm2, "iterm2", "iTerm2 (macOS)"),
                    (Style::Windows, "windows", "Windows"),
                ];
                for (label, key, current) in [
                    ("창 모양", "appearance", config.appearance),
                    ("단축키", "shortcuts", config.shortcuts),
                ] {
                    ui.label(label);
                    ui.horizontal(|ui| {
                        for (style, id, name) in STYLES {
                            if ui.radio(current == style, name).clicked() && current != style {
                                set(key, id.into());
                            }
                        }
                    });
                    ui.end_row();
                }

                ui.label("색상 테마");
                let themes = config.themes.keys().map(String::as_str);
                if let Some(name) = choose(ui, "theme", &config.theme, themes) {
                    set("theme", name.into());
                }
                ui.end_row();

                ui.label("새 탭의 셸");
                let profiles = config.profiles.iter().map(|p| p.name.as_str());
                if let Some(name) = choose(ui, "profile", &config.default_profile, profiles) {
                    set("default_profile", name.into());
                }
                ui.end_row();

                ui.label("글자 크기");
                let mut size = self.font_size.unwrap_or(config.font.size_pt);
                let slider = ui.add(egui::Slider::new(&mut size, 8.0..=28.0).step_by(0.5));
                if slider.changed() {
                    self.font_size = Some(size);
                }
                if let Some(size) = self.font_size
                    && !slider.dragged()
                    && !slider.has_focus()
                {
                    self.font_size = None;
                    set("font.size", f64::from(size).into());
                }
                ui.end_row();

                ui.label("닫기(X) 버튼");
                ui.horizontal(|ui| {
                    for (choice, id, name) in [
                        (CloseButton::Quit, "quit", "완전히 종료"),
                        (CloseButton::Background, "background", "숨기고 계속 실행"),
                    ] {
                        let current = config.close_button == choice;
                        if ui.radio(current, name).clicked() && !current {
                            set("close_button", id.into());
                        }
                    }
                });
                ui.end_row();

                for (label, key, current, text) in [
                    (
                        "키보드",
                        "capslock_hangul",
                        config.capslock_hangul,
                        "Caps Lock으로 한/영 전환",
                    ),
                    (
                        "",
                        "win_copy_paste",
                        config.win_copy_paste,
                        "Win+C, Win+V로 복사와 붙여넣기",
                    ),
                    (
                        "마우스",
                        "copy_on_select",
                        config.copy_on_select,
                        "선택하면 바로 복사",
                    ),
                    (
                        "기록",
                        "persist_output",
                        config.persist_output,
                        "재부팅 후 복원하도록 화면 내용을 저장",
                    ),
                ] {
                    ui.label(label);
                    let mut on = current;
                    if ui.checkbox(&mut on, text).changed() {
                        set(key, on.into());
                    }
                    ui.end_row();
                }
            });
    }

    fn environment(&mut self, ui: &mut egui::Ui, out: &mut Output) {
        ui.label("새로 여는 모든 셸(Ubuntu 포함)에 전달됩니다. 값은 이 PC의 Windows 계정으로 암호화해 저장합니다.");
        ui.weak("이름 칸에 GH_TOKEN=값 처럼 한 번에 붙여넣어도 됩니다.");
        ui.add_space(8.0);
        let mut removed = None;
        for (index, var) in self.vars.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let name = TextEdit::singleline(&mut var.name)
                    .hint_text("이름")
                    .desired_width(170.0);
                if ui.add(name).changed() {
                    self.changed = true;
                    if let Some((name, value)) = split_assignment(&var.name) {
                        (var.name, var.value) = (name, value);
                    }
                }
                let value = TextEdit::singleline(&mut var.value)
                    .hint_text("값")
                    .password(!var.visible)
                    .desired_width((ui.available_width() - 110.0).max(80.0));
                self.changed |= ui.add(value).changed();
                let label = if var.visible { "숨김" } else { "보기" };
                ui.toggle_value(&mut var.visible, label);
                if ui.button("삭제").clicked() {
                    removed = Some(index);
                }
            });
        }
        if let Some(index) = removed {
            self.vars.remove(index);
            self.changed = true;
        }
        ui.add_space(8.0);
        let problem = self.problem();
        ui.horizontal(|ui| {
            if ui.button("+ 추가").clicked() {
                self.vars.push(Var {
                    name: String::new(),
                    value: String::new(),
                    visible: false,
                });
            }
            let ready = self.changed && problem.is_none();
            if ui.add_enabled(ready, egui::Button::new("저장")).clicked() {
                let filled = self.vars.iter().filter(|v| !v.name.trim().is_empty());
                let vars = filled.map(|v| (v.name.trim().to_owned(), v.value.clone()));
                out.commands.push(Command::SaveVars(vars.collect()));
                self.changed = false;
            }
            if let Some(problem) = &problem {
                ui.label(RichText::new(problem).color(ui.visuals().error_fg_color));
            } else if self.changed {
                ui.weak("저장하지 않은 변경이 있습니다.");
            }
        });
    }

    fn problem(&self) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        for var in &self.vars {
            let name = var.name.trim();
            if name.is_empty() {
                if !var.value.is_empty() {
                    return Some("이름을 입력하세요.".into());
                }
            } else if !protocol::vars::is_valid_name(name) {
                return Some(format!(
                    "`{name}`: 이름에는 영문자, 숫자, _만 쓸 수 있습니다."
                ));
            } else if !seen.insert(name.to_ascii_uppercase()) {
                return Some(format!("`{name}`이(가) 두 번 있습니다."));
            }
        }
        None
    }
}

fn choose<'a>(
    ui: &mut egui::Ui,
    id: &str,
    current: &str,
    names: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .width(220.0)
        .show_ui(ui, |ui| {
            for name in names {
                if ui.selectable_label(name == current, name).clicked() && name != current {
                    chosen = Some(name);
                }
            }
        });
    chosen
}

/// Splits `NAME=value` as found in shell scripts and `.env` files.
fn split_assignment(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    let text = text.strip_prefix("export ").unwrap_or(text);
    let (name, value) = text.split_once('=')?;
    let value = value.trim();
    let quoted = |q: char| value.strip_prefix(q).and_then(|v| v.strip_suffix(q));
    let value = quoted('"').or_else(|| quoted('\'')).unwrap_or(value);
    Some((name.trim().to_owned(), value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one frame with the given events and returns what the window asked for.
    fn frame(ctx: &egui::Context, settings: &mut Settings, events: Vec<egui::Event>) -> Output {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(900.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = Output::default();
        let config = Config::default();
        let mut full = ctx.run_ui(input, |ui| settings.show(ui.ctx(), &config, &mut out));
        full.textures_delta.clear();
        out
    }

    fn click(ctx: &egui::Context, settings: &mut Settings, label: &str) -> Output {
        // Finds the text on screen the way a person would.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(900.0, 600.0),
            )),
            ..Default::default()
        };
        let config = Config::default();
        let mut out = Output::default();
        let mut full = ctx.run_ui(input, |ui| settings.show(ui.ctx(), &config, &mut out));
        full.textures_delta.clear();
        let at = full
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label} is not shown"));
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(ctx, settings, vec![egui::Event::PointerMoved(at)]);
        frame(ctx, settings, vec![button(true)]);
        frame(ctx, settings, vec![button(false)])
    }

    #[test]
    fn a_variable_can_be_pasted_and_saved() {
        let ctx = egui::Context::default();
        let mut settings = Settings::new(Vec::new());
        frame(&ctx, &mut settings, Vec::new());
        click(&ctx, &mut settings, "환경 변수");
        assert!(settings.page == Page::Environment);
        click(&ctx, &mut settings, "+ 추가");
        click(&ctx, &mut settings, "이름");
        let paste = egui::Event::Paste("export GH_TOKEN=abc123".into());
        frame(&ctx, &mut settings, vec![paste]);
        assert_eq!(settings.vars[0].name, "GH_TOKEN");
        assert_eq!(settings.vars[0].value, "abc123");
        let out = click(&ctx, &mut settings, "저장");
        let saved = out.commands.iter().find_map(|c| match c {
            Command::SaveVars(vars) => Some(vars.clone()),
            _ => None,
        });
        assert_eq!(saved.unwrap(), [("GH_TOKEN".into(), "abc123".into())]);
    }

    #[test]
    fn a_general_setting_is_changed_with_a_click() {
        let ctx = egui::Context::default();
        let mut settings = Settings::new(Vec::new());
        frame(&ctx, &mut settings, Vec::new());
        let out = click(&ctx, &mut settings, "숨기고 계속 실행");
        assert!(out.commands.iter().any(|c| matches!(
            c,
            Command::Set("close_button", value) if value.as_str() == Some("background")
        )));
    }

    #[test]
    fn assignments_are_split() {
        let split = |text| split_assignment(text).unwrap();
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(split("GH_TOKEN=abc=="), pair("GH_TOKEN", "abc=="));
        assert_eq!(split(" export A = \"b c\" "), pair("A", "b c"));
        assert_eq!(split_assignment("GH_TOKEN"), None);
    }
}
