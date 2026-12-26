//! Asks what SSH wants to know: a password, or whether to trust a new server.
//!
//! The answer goes to SSH over the standard output and is not kept anywhere.

use std::io::Write;
use std::path::PathBuf;
use std::process::exit;

use egui::{Key, RichText, TextEdit, ViewportBuilder, ViewportCommand};

/// Names a file whose existence means that the user has given up. SSH itself would ask again.
pub const CANCEL_VAR: &str = "TESSEL_SFTP_CANCEL";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Secret,
    /// SSH expects the word.
    YesNo,
    /// SSH looks at the exit code.
    Allow,
    /// Something to do elsewhere, such as touching a security key. SSH closes it.
    Notice,
}

fn kind(question: &str, hint: Option<&str>) -> Kind {
    match hint {
        Some("confirm") => Kind::Allow,
        Some("none") => Kind::Notice,
        _ if question.contains("(yes/no") => Kind::YesNo,
        _ => Kind::Secret,
    }
}

struct Dialog {
    host: String,
    question: String,
    kind: Kind,
    answer: String,
    visible: bool,
    fresh: bool,
    cancel: Option<PathBuf>,
}

pub fn run(host: &str, question: String) -> eframe::Result {
    let cancel = std::env::var_os(CANCEL_VAR).map(PathBuf::from);
    if cancel.as_ref().is_some_and(|file| file.exists()) {
        exit(1);
    }
    let hint = std::env::var("SSH_ASKPASS_PROMPT").ok();
    let kind = kind(&question, hint.as_deref());
    let mut dialog = Dialog {
        host: host.to_owned(),
        // Part of it may come from the server.
        question: question
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect(),
        kind,
        answer: String::new(),
        visible: false,
        fresh: true,
        cancel,
    };
    dialog
        .question
        .truncate(dialog.question.floor_char_boundary(2000));
    let height = if kind == Kind::Secret { 190.0 } else { 290.0 };
    let viewport = ViewportBuilder::default()
        .with_title("Tessel SFTP")
        .with_inner_size([480.0, height])
        .with_resizable(false)
        .with_always_on_top();
    crate::open(viewport, |_| Box::new(dialog))
}

impl Dialog {
    fn reply(&self, answer: &str) -> ! {
        let mut out = std::io::stdout().lock();
        let sent = writeln!(out, "{answer}").and_then(|()| out.flush());
        exit(i32::from(sent.is_err()));
    }

    fn give_up(&self) -> ! {
        if let Some(file) = &self.cancel {
            let _ = std::fs::write(file, "");
        }
        exit(1);
    }
}

impl eframe::App for Dialog {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let closed = ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape));
        if closed {
            self.give_up();
        }
        if std::mem::take(&mut self.fresh) {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.label(RichText::new(&self.host).strong().size(16.0));
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(ui.available_height() - 76.0)
                .show(ui, |ui| ui.label(&self.question));
            ui.add_space(8.0);
            match self.kind {
                Kind::Secret => {
                    let field = TextEdit::singleline(&mut self.answer)
                        .password(!self.visible)
                        .desired_width(f32::INFINITY);
                    let field = ui.add(field);
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !field.has_focus() && !enter && ui.memory(|m| m.focused().is_none()) {
                        field.request_focus();
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("확인").clicked() || enter {
                            self.reply(&self.answer);
                        }
                        if ui.button("취소").clicked() {
                            self.give_up();
                        }
                        ui.checkbox(&mut self.visible, "입력한 글자 보기");
                    });
                }
                Kind::YesNo | Kind::Allow => {
                    if self.kind == Kind::YesNo {
                        ui.label("서버 관리자가 알려 준 지문과 같을 때만 연결하세요.");
                    }
                    ui.add_space(6.0);
                    // Neither has the focus, so a stray Enter accepts nothing.
                    ui.horizontal(|ui| {
                        if ui.button("거부").clicked() {
                            self.give_up();
                        }
                        let accept = match self.kind {
                            Kind::YesNo => "이 서버를 믿고 연결",
                            _ => "허용",
                        };
                        if ui.button(accept).clicked() {
                            self.reply("yes");
                        }
                    });
                }
                Kind::Notice => {
                    if ui.button("취소").clicked() {
                        self.give_up();
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trust_questions_get_buttons() {
        let new = "The authenticity of host 'h' can't be established.\n\
                   Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert!(kind(new, None) == Kind::YesNo);
        assert!(kind("me@h's password: ", None) == Kind::Secret);
        assert!(kind("Allow use of key?", Some("confirm")) == Kind::Allow);
        assert!(kind("Confirm user presence", Some("none")) == Kind::Notice);
    }
}
