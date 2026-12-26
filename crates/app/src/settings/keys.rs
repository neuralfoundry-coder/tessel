//! The page for keyboard shortcuts.

use egui::{RichText, TextEdit};
use tessel_app::config::Edit;
use tessel_app::keymap::{self, Action, KeyEdit, Keymap};

use super::{Capture, Draft, Settings};

fn apply(draft: &mut Draft<'_>, edits: Vec<KeyEdit>) {
    if edits.is_empty() {
        return;
    }
    let changes = edits
        .iter()
        .map(|(spec, id)| Edit::at(["keys", spec], id.as_deref().map(Into::into)))
        .collect();
    draft.change(changes, |config| {
        for (spec, id) in edits {
            match id {
                Some(id) => _ = config.keys.insert(spec, id),
                None => _ = config.keys.remove(&spec),
            }
        }
    });
}

impl Settings {
    pub(super) fn keys(&mut self, ui: &mut egui::Ui, draft: &mut Draft<'_>) {
        let config = draft.config;
        let (style, overrides) = (config.shortcuts, &config.keys);
        let keymap = Keymap::new(style, overrides).0;
        ui.horizontal(|ui| {
            let search = TextEdit::singleline(&mut self.key_query)
                .hint_text("동작이나 키 검색")
                .desired_width(220.0);
            ui.add(search);
            let reset = egui::Button::new("모두 기본값으로");
            if ui.add_enabled(!overrides.is_empty(), reset).clicked() {
                let all = overrides.keys().map(|spec| (spec.clone(), None));
                apply(draft, all.collect());
            }
        });
        ui.weak("키를 누르면 해제됩니다. `+`를 누른 다음 새 키를 입력하세요.");
        ui.add_space(4.0);

        // A free chord needs no question.
        if let (Some(Capture::Action(action)), Some(chord)) = (self.capture, self.captured)
            && keymap.action(chord).is_none_or(|taken| taken == action)
        {
            self.stop_capture();
            apply(draft, keymap::bind(style, overrides, chord, Some(action)));
        }

        let query = self.key_query.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("keys")
                    .num_columns(2)
                    .striped(true)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        for action in Action::all() {
                            let label = action.label();
                            let chords: Vec<_> = keymap.chords(action).collect();
                            let hit = |text: String| text.to_lowercase().contains(&query);
                            if !hit(label.clone()) && !chords.iter().any(|c| hit(c.to_string())) {
                                continue;
                            }
                            ui.label(label);
                            ui.horizontal_wrapped(|ui| {
                                for chord in chords {
                                    let key =
                                        ui.button(RichText::new(chord.to_string()).size(12.0));
                                    if key.on_hover_text("눌러서 해제").clicked() {
                                        let edits = keymap::bind(style, overrides, chord, None);
                                        apply(draft, edits);
                                    }
                                }
                                if self.capture == Some(Capture::Action(action)) {
                                    self.recorder(ui, draft, &keymap, action);
                                } else if ui.button("+").on_hover_text("키 추가").clicked() {
                                    self.stop_capture();
                                    self.capture = Some(Capture::Action(action));
                                }
                                let edits = keymap::reset(style, overrides, action);
                                if !edits.is_empty() && ui.button("기본값").clicked() {
                                    apply(draft, edits);
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
    }

    /// Waits for the key of an action, or asks whether to take it from another one.
    fn recorder(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut Draft<'_>,
        keymap: &Keymap,
        action: Action,
    ) {
        let Some(chord) = self.captured else {
            let hint = self.capture_problem.as_deref();
            ui.label(hint.unwrap_or("키를 누르세요 (Esc 취소)"));
            return;
        };
        let owner = keymap.action(chord).map(Action::label).unwrap_or_default();
        ui.label(
            RichText::new(format!("{chord}: `{owner}`에 쓰는 키입니다."))
                .color(ui.visuals().warn_fg_color),
        );
        if ui.button("바꾸기").clicked() {
            self.stop_capture();
            let (style, overrides) = (draft.config.shortcuts, &draft.config.keys);
            let edits = keymap::bind(style, overrides, chord, Some(action));
            apply(draft, edits);
        }
        if ui.button("취소").clicked() {
            self.stop_capture();
        }
    }
}
