//! The settings window. A change is drawn at once and written to the config file when the
//! mouse button is released; environment variables are saved with a button.

mod keys;
mod look;

use egui::{Align2, Key, RichText, TextEdit, vec2};
use render::FontFamily;
use tessel_app::config::{CloseButton, Config, Edit, SCROLLBACKS, ShiftEnter};
use tessel_app::input::KeyInput;
use tessel_app::keymap::{Action, Chord, parse_chord};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};

use crate::chrome::{Command, Output, pressed};

pub use look::{can_sample, sample_name};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Look,
    Font,
    Colors,
    Keys,
    Environment,
}

const PAGES: [(Page, &str); 6] = [
    (Page::General, "일반"),
    (Page::Look, "모양"),
    (Page::Font, "글꼴"),
    (Page::Colors, "색상"),
    (Page::Keys, "단축키"),
    (Page::Environment, "환경 변수"),
];

struct Var {
    name: String,
    value: String,
    visible: bool,
}

/// What the next key press is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
    Action(Action),
    Hotkey,
}

pub struct Settings {
    page: Page,
    /// Not drawn yet.
    fresh: bool,
    vars: Vec<Var>,
    /// There are changes that the button has not saved yet.
    changed: bool,
    fonts: Vec<FontFamily>,
    font_query: String,
    all_fonts: bool,
    key_query: String,
    capture: Option<Capture>,
    captured: Option<Chord>,
    capture_problem: Option<String>,
    /// A text field being edited, by the setting it belongs to.
    text: Option<(String, String)>,
    /// Shown already, but not written yet.
    pending: Vec<Edit>,
}

/// Collects the changes of one frame.
struct Draft<'a> {
    config: &'a Config,
    changed: Option<Box<Config>>,
    edits: Vec<Edit>,
}

impl Draft<'_> {
    fn change(&mut self, edits: Vec<Edit>, apply: impl FnOnce(&mut Config)) {
        let config = self
            .changed
            .get_or_insert_with(|| Box::new(self.config.clone()));
        apply(config);
        self.edits.extend(edits);
    }

    fn set(
        &mut self,
        key: &str,
        value: impl Into<toml_edit::Value>,
        apply: impl FnOnce(&mut Config),
    ) {
        self.change(vec![Edit::set(key, value)], apply);
    }
}

impl Settings {
    pub fn new(vars: Vec<(String, String)>, fonts: Vec<FontFamily>) -> Self {
        let vars = vars.into_iter().map(|(name, value)| Var {
            name,
            value,
            visible: false,
        });
        Self {
            page: Page::General,
            fresh: true,
            vars: vars.collect(),
            changed: false,
            fonts,
            font_query: String::new(),
            all_fonts: false,
            key_query: String::new(),
            capture: None,
            captured: None,
            capture_problem: None,
            text: None,
            pending: Vec::new(),
        }
    }

    /// Whether the next key press is to be recorded instead of acted on.
    pub fn capturing(&self) -> bool {
        self.capture.is_some() && self.captured.is_none()
    }

    pub fn capture(&mut self, key: &KeyInput, mods: ModifiersState) {
        if key.logical == WinitKey::Named(NamedKey::Escape) && mods.is_empty() {
            self.stop_capture();
            return;
        }
        let Some(chord) = Chord::from_input(key, mods) else {
            return;
        };
        match parse_chord(&chord.spec()) {
            Ok(chord) => {
                self.captured = Some(chord);
                self.capture_problem = None;
            }
            Err(_) => {
                self.capture_problem =
                    Some(format!("{chord}: Ctrl, Alt, Win 중 하나와 함께 누르세요."));
            }
        }
    }

    fn stop_capture(&mut self) {
        self.capture = None;
        self.captured = None;
        self.capture_problem = None;
    }

    /// `transparency`: whether the window can have a transparent background, once known.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        config: &Config,
        transparency: Option<bool>,
        out: &mut Output,
    ) {
        // An open list or color picker takes the key for itself.
        if !egui::Popup::is_any_open(ctx) && pressed(ctx, Key::Escape) {
            out.commands.push(Command::CloseOverlay);
            return;
        }
        let area = ctx.content_rect().size();
        let size = vec2((area.x - 32.0).min(740.0), (area.y - 72.0).min(520.0));
        let mut draft = Draft {
            config,
            changed: None,
            edits: Vec::new(),
        };
        let response = egui::Window::new("settings")
            .title_bar(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size(size)
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.horizontal(|ui| {
                    ui.heading("설정");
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
                if size.x < 560.0 {
                    ui.horizontal_wrapped(|ui| self.tabs(ui));
                    ui.separator();
                    self.page(ui, transparency, &mut draft, out);
                } else {
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(92.0);
                            ui.set_min_height(ui.available_height());
                            ui.spacing_mut().button_padding = vec2(10.0, 6.0);
                            let layout = egui::Layout::top_down_justified(egui::Align::Min);
                            ui.with_layout(layout, |ui| self.tabs(ui));
                        });
                        ui.separator();
                        ui.vertical(|ui| self.page(ui, transparency, &mut draft, out));
                    });
                }
            });
        out.overlay_rect = response.map(|r| r.response.rect);

        for edit in draft.edits {
            self.pending.retain(|e| e.path != edit.path);
            self.pending.push(edit);
        }
        if !self.pending.is_empty() && !ctx.input(|i| i.pointer.any_down()) {
            let edits = std::mem::take(&mut self.pending);
            out.commands.push(Command::Set(edits));
        } else if let Some(config) = draft.changed {
            out.commands.push(Command::Preview(config));
        }
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        for (page, name) in PAGES {
            let response = ui.selectable_value(&mut self.page, page, name);
            // Otherwise the Tab key would start at the widgets behind this window.
            if page == self.page && std::mem::take(&mut self.fresh) {
                response.request_focus();
            }
            if response.clicked() {
                self.stop_capture();
                self.text = None;
            }
        }
    }

    fn page(
        &mut self,
        ui: &mut egui::Ui,
        transparency: Option<bool>,
        draft: &mut Draft<'_>,
        out: &mut Output,
    ) {
        // These two have a list that scrolls by itself.
        match self.page {
            Page::Font => return self.font(ui, draft, out),
            Page::Keys => return self.keys(ui, draft),
            _ => {}
        }
        egui::ScrollArea::vertical()
            .id_salt(self.page as u8)
            .auto_shrink([false, false])
            .show(ui, |ui| match self.page {
                Page::Look => look::window(ui, transparency, draft),
                Page::Colors => self.colors(ui, draft),
                Page::Environment => self.environment(ui, out),
                _ => self.general(ui, draft),
            });
    }

    fn general(&mut self, ui: &mut egui::Ui, draft: &mut Draft<'_>) {
        let config = draft.config;
        grid("general", ui, |ui| {
            ui.label("새 탭의 셸");
            let profiles = config.profiles.iter().map(|p| p.name.as_str());
            if let Some(name) = choose(ui, "profile", &config.default_profile, profiles) {
                draft.set("default_profile", name, |c| c.default_profile = name.into());
            }
            ui.end_row();

            ui.label("닫기(X) 버튼");
            let choices = [
                (CloseButton::Quit, "quit", "완전히 종료"),
                (CloseButton::Background, "background", "숨기고 계속 실행"),
            ];
            if let Some((choice, id)) = radio(ui, config.close_button, &choices) {
                draft.set("close_button", id, |c| c.close_button = choice);
            }
            ui.end_row();

            ui.label("Shift+Enter");
            let choices = [
                (ShiftEnter::Auto, "auto", "자동"),
                (ShiftEnter::Newline, "newline", "항상 줄바꿈"),
                (ShiftEnter::Enter, "enter", "Enter와 같게"),
            ];
            if let Some((choice, id)) = radio(ui, config.shift_enter, &choices) {
                draft.set("shift_enter", id, |c| c.shift_enter = choice);
            }
            ui.end_row();

            ui.label("보관할 줄 수");
            ui.horizontal(|ui| {
                let mut lines = config.scrollback;
                let field = egui::DragValue::new(&mut lines)
                    .range(SCROLLBACKS)
                    .speed(100)
                    .update_while_editing(false);
                if ui.add(field).changed() {
                    draft.set("scrollback", i64::from(lines), |c| c.scrollback = lines);
                }
                ui.weak("새 탭부터 적용");
            });
            ui.end_row();

            ui.label("창 불러오기 핫키");
            self.hotkey(ui, draft);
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
                    draft.set(key, on, |_| {});
                }
                ui.end_row();
            }
        });
    }

    fn hotkey(&mut self, ui: &mut egui::Ui, draft: &mut Draft<'_>) {
        ui.horizontal(|ui| {
            if self.capture == Some(Capture::Hotkey) {
                if let Some(chord) = self.captured {
                    self.stop_capture();
                    let spec = chord.spec();
                    draft.set("hotkey", spec.as_str(), |c| c.hotkey = spec.clone());
                    return;
                }
                let hint = self.capture_problem.as_deref();
                ui.label(hint.unwrap_or("키를 누르세요 (Esc 취소)"));
                return;
            }
            let current = &draft.config.hotkey;
            let name = match parse_chord(current) {
                Ok(chord) => chord.to_string(),
                Err(_) => "사용 안 함".to_owned(),
            };
            if ui.button(name).on_hover_text("눌러서 바꾸기").clicked() {
                self.stop_capture();
                self.capture = Some(Capture::Hotkey);
            }
            if !current.is_empty() && ui.button("사용 안 함").clicked() {
                draft.set("hotkey", "", |c| c.hotkey.clear());
            }
        });
    }

    /// A text field for one setting. Returns the text once it has been entered.
    fn text_field(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        current: &str,
        width: f32,
    ) -> Option<String> {
        let mut text = match &self.text {
            Some((owner, text)) if owner == id => text.clone(),
            _ => current.to_owned(),
        };
        let field = TextEdit::singleline(&mut text)
            .id_salt(id)
            .desired_width(width)
            .min_size(vec2(width, 0.0));
        let response = ui.add(field);
        if response.changed() {
            self.text = Some((id.to_owned(), text.clone()));
        }
        if !response.lost_focus() {
            return None;
        }
        self.text.take_if(|(owner, _)| owner == id)?;
        Some(text.trim().to_owned()).filter(|t| t != current)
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

fn grid(id: &str, ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([24.0, 10.0])
        .show(ui, content);
}

/// Radio buttons in a row; returns the value and id of a newly picked one.
fn radio<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: T,
    choices: &[(T, &'static str, &str)],
) -> Option<(T, &'static str)> {
    let mut picked = None;
    ui.horizontal(|ui| {
        for (value, id, name) in choices {
            if ui.radio(current == *value, *name).clicked() && current != *value {
                picked = Some((*value, *id));
            }
        }
    });
    picked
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
        let mut full = ctx.run_ui(input, |ui| settings.show(ui.ctx(), &config, None, &mut out));
        full.textures_delta.clear();
        out
    }

    fn position(ctx: &egui::Context, settings: &mut Settings, label: &str) -> egui::Pos2 {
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
        let mut full = ctx.run_ui(input, |ui| settings.show(ui.ctx(), &config, None, &mut out));
        full.textures_delta.clear();
        full.shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label} is not shown"))
    }

    fn click(ctx: &egui::Context, settings: &mut Settings, label: &str) -> Output {
        let at = position(ctx, settings, label);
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
        let mut settings = Settings::new(Vec::new(), Vec::new());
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
        let mut settings = Settings::new(Vec::new(), Vec::new());
        frame(&ctx, &mut settings, Vec::new());
        let out = click(&ctx, &mut settings, "숨기고 계속 실행");
        assert!(out.commands.iter().any(|c| matches!(
            c,
            Command::Set(edits) if edits[0].path == ["close_button"]
                && edits[0].value.as_ref().unwrap().as_str() == Some("background")
        )));
    }

    #[test]
    fn a_dragged_value_is_shown_at_once_and_saved_on_release() {
        let ctx = egui::Context::default();
        let mut settings = Settings::new(Vec::new(), Vec::new());
        settings.page = Page::Look;
        frame(&ctx, &mut settings, Vec::new());
        // The padding slider is to the right of its label.
        let label = position(&ctx, &mut settings, "안쪽 여백");
        let at = |x| egui::pos2(label.x + x, label.y);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            &ctx,
            &mut settings,
            vec![egui::Event::PointerMoved(at(90.0))],
        );
        frame(&ctx, &mut settings, vec![button(at(90.0), true)]);
        let moved = egui::Event::PointerMoved(at(150.0));
        let out = frame(&ctx, &mut settings, vec![moved]);
        let shown = out.commands.iter().find_map(|c| match c {
            Command::Preview(config) => Some(config.padding),
            _ => None,
        });
        assert!(shown.unwrap() > 0.0);
        assert!(!out.commands.iter().any(|c| matches!(c, Command::Set(_))));
        let out = frame(&ctx, &mut settings, vec![button(at(150.0), false)]);
        let is_padding = |e: &Edit| e.path == ["window", "padding"];
        assert!(out.commands.iter().any(|c| matches!(
            c,
            Command::Set(edits) if edits.len() == 1 && is_padding(&edits[0])
        )));
    }

    #[test]
    fn a_key_is_recorded_and_a_conflict_asked_about() {
        let ctx = egui::Context::default();
        let mut settings = Settings::new(Vec::new(), Vec::new());
        settings.page = Page::Keys;
        // Rows outside the scrolled part are not drawn.
        settings.key_query = "sftp".to_owned();
        settings.capture = Some(Capture::Action(Action::OpenSftp));
        let press = |name: &str, code| {
            let key = WinitKey::Character(winit::keyboard::SmolStr::new(name));
            KeyInput::press(key, code)
        };
        // A plain letter would block typing.
        let t = press("t", winit::keyboard::KeyCode::KeyT);
        settings.capture(&t, ModifiersState::empty());
        assert!(settings.capturing() && settings.capture_problem.is_some());

        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
        settings.capture(&t, ctrl_shift);
        assert!(!settings.capturing());
        let out = frame(&ctx, &mut settings, Vec::new());
        assert!(out.commands.is_empty(), "taken by another action");
        frame(&ctx, &mut settings, Vec::new());
        let out = click(&ctx, &mut settings, "바꾸기");
        let edits = out.commands.iter().find_map(|c| match c {
            Command::Set(edits) => Some(edits.clone()),
            _ => None,
        });
        let edits = edits.unwrap();
        assert_eq!(edits[0].path, ["keys", "ctrl+shift+t"]);
        assert_eq!(edits[0].value.as_ref().unwrap().as_str(), Some("open_sftp"));

        settings.capture = Some(Capture::Action(Action::OpenSftp));
        let escape = KeyInput::press(
            WinitKey::Named(NamedKey::Escape),
            winit::keyboard::KeyCode::Escape,
        );
        settings.capture(&escape, ModifiersState::empty());
        assert!(settings.capture.is_none());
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
