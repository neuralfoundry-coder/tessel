//! A list of files, for either side.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context as _, Result};
use egui::{Align2, FontId, Key, Modifiers, Sense, TextEdit, pos2, vec2};

use crate::client::{Client, FileType};
use crate::platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: Option<u64>,
    pub modified: String,
    seconds: u64,
    /// Such as `rwxr-xr-x`.
    pub mode: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Column {
    #[default]
    Name,
    Size,
    Modified,
}

/// What the user asks for.
#[derive(Debug, PartialEq)]
pub enum Request {
    /// Show another folder.
    Go(String),
    /// Open the parent folder.
    Up,
    Refresh,
    /// Copy the selection to the other side.
    Copy,
    NewFolder,
    Rename,
    Delete,
}

pub struct Pane {
    side: Side,
    /// The folder shown. Empty for the list of drives.
    pub path: String,
    pub items: Vec<Item>,
    pub selected: BTreeSet<String>,
    /// Where a range selection starts, and the row that the arrow keys move.
    cursor: usize,
    anchor: usize,
    typed: Option<String>,
    sort: (Column, bool),
    pub loading: bool,
    pub error: Option<String>,
    scroll_to_cursor: bool,
    /// Ctrl+L was pressed.
    edit_path: bool,
}

const ROW: f32 = 24.0;

fn mode_text(mode: Option<u32>) -> String {
    let Some(mode) = mode else {
        return String::new();
    };
    (0..9)
        .map(|i| match mode & (0o400 >> i) {
            0 => '-',
            _ => ['r', 'w', 'x'][i % 3],
        })
        .collect()
}

pub fn size_text(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1000.0 {
            return match unit {
                "B" => format!("{size} B"),
                _ => format!("{value:.1} {unit}"),
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

pub fn list_local(path: &str) -> Result<Vec<Item>> {
    if path.is_empty() {
        let drive = |path: std::path::PathBuf| Item {
            name: path.to_string_lossy().into_owned(),
            is_dir: true,
            is_link: false,
            size: None,
            modified: String::new(),
            seconds: 0,
            mode: String::new(),
        };
        return Ok(platform::drives().into_iter().map(drive).collect());
    }
    let mut items = Vec::new();
    for entry in fs::read_dir(path).with_context(|| format!("{path} 폴더를 열지 못했습니다"))?
    {
        let entry = entry?;
        // Such a name could not be passed on.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let is_link = entry.file_type().is_ok_and(|t| t.is_symlink());
        // Follows links; one that leads nowhere is still shown.
        let meta = fs::metadata(entry.path()).or_else(|_| entry.metadata());
        let seconds = meta.as_ref().ok().and_then(|m| m.modified().ok());
        let seconds = seconds.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let seconds = seconds.map_or(0, |d| d.as_secs());
        let is_dir = meta.as_ref().is_ok_and(|m| m.is_dir());
        items.push(Item {
            name,
            is_dir,
            is_link,
            size: meta.ok().filter(|_| !is_dir).map(|m| m.len()),
            modified: platform::local_time(seconds),
            seconds,
            mode: String::new(),
        });
    }
    Ok(items)
}

/// Also returns the number of entries whose names cannot be used.
pub fn list_remote(client: &Client, path: &str) -> Result<(Vec<Item>, usize)> {
    let (entries, unusable) = client.list(path)?;
    let mut items = Vec::new();
    for entry in entries {
        let is_link = entry.attrs.file_type() == FileType::Link;
        let mut attrs = entry.attrs;
        if is_link && let Ok(target) = client.stat(&crate::client::join(path, &entry.name)) {
            attrs = target;
        }
        let is_dir = attrs.file_type() == FileType::Dir;
        let seconds = attrs.times.map_or(0, |(_, modified)| modified.into());
        items.push(Item {
            name: entry.name,
            is_dir,
            is_link,
            size: attrs.size.filter(|_| !is_dir),
            modified: match seconds {
                0 => String::new(),
                seconds => platform::local_time(seconds),
            },
            seconds,
            mode: mode_text(attrs.mode),
        });
    }
    Ok((items, unusable))
}

impl Pane {
    pub fn new(side: Side) -> Self {
        Self {
            side,
            path: String::new(),
            items: Vec::new(),
            selected: BTreeSet::new(),
            cursor: 0,
            anchor: 0,
            typed: None,
            sort: Default::default(),
            loading: false,
            error: None,
            scroll_to_cursor: false,
            edit_path: false,
        }
    }

    /// Shows a folder that has been read.
    pub fn fill(&mut self, path: String, items: Vec<Item>) {
        let same = self.path == path;
        self.loading = false;
        self.error = None;
        self.items = items;
        self.sort();
        if same {
            let names: BTreeSet<&String> = self.items.iter().map(|i| &i.name).collect();
            self.selected.retain(|name| names.contains(name));
        } else {
            // Coming back up selects the folder that was left.
            let left = child_name(self.side, &path, &self.path);
            self.selected.clear();
            self.cursor = 0;
            if let Some(index) = left.and_then(|n| self.items.iter().position(|i| i.name == n)) {
                self.selected.insert(self.items[index].name.clone());
                self.cursor = index;
                self.scroll_to_cursor = true;
            }
            self.path = path;
            self.typed = None;
        }
        self.cursor = self.cursor.min(self.items.len().saturating_sub(1));
        self.anchor = self.cursor;
    }

    fn sort(&mut self) {
        let (column, reverse) = self.sort;
        self.items.sort_by(|a, b| {
            let name = |i: &Item| (i.name.to_lowercase(), i.name.clone());
            let order = match column {
                Column::Name => name(a).cmp(&name(b)),
                Column::Size => a.size.cmp(&b.size).then_with(|| name(a).cmp(&name(b))),
                Column::Modified => a
                    .seconds
                    .cmp(&b.seconds)
                    .then_with(|| name(a).cmp(&name(b))),
            };
            let order = if reverse { order.reverse() } else { order };
            b.is_dir.cmp(&a.is_dir).then(order)
        });
    }

    /// The path of an item.
    pub fn child(&self, name: &str) -> String {
        match self.side {
            Side::Local => Path::new(&self.path).join(name).display().to_string(),
            Side::Remote => crate::client::join(&self.path, name),
        }
    }

    pub fn parent(&self) -> Option<String> {
        match self.side {
            Side::Local if self.path.is_empty() => None,
            Side::Local => Some(
                Path::new(&self.path)
                    .parent()
                    .map_or_else(String::new, |p| p.display().to_string()),
            ),
            Side::Remote if self.path == "/" => None,
            Side::Remote => Some(crate::client::parent(&self.path).to_owned()),
        }
    }

    fn select(&mut self, index: usize, modifiers: Modifiers) {
        let Some(item) = self.items.get(index) else {
            return;
        };
        if modifiers.shift {
            let range = self.anchor.min(index)..=self.anchor.max(index);
            self.selected = self.items[range].iter().map(|i| i.name.clone()).collect();
        } else {
            if !modifiers.command {
                self.selected = BTreeSet::from([item.name.clone()]);
            } else if !self.selected.remove(&item.name) {
                self.selected.insert(item.name.clone());
            }
            self.anchor = index;
        }
        self.cursor = index;
    }

    fn keys(&mut self, ui: &egui::Ui) -> Option<Request> {
        let last = self.items.len().checked_sub(1);
        ui.input_mut(|input| {
            let mut pressed = |modifiers, key| input.consume_key(modifiers, key);
            self.edit_path = pressed(Modifiers::COMMAND, Key::L);
            if pressed(Modifiers::COMMAND, Key::A) {
                self.selected = self.items.iter().map(|i| i.name.clone()).collect();
            }
            for (key, step) in [
                (Key::ArrowUp, -1),
                (Key::ArrowDown, 1),
                (Key::PageUp, -15),
                (Key::PageDown, 15),
                (Key::Home, isize::MIN),
                (Key::End, isize::MAX),
            ] {
                for modifiers in [Modifiers::SHIFT, Modifiers::NONE] {
                    if let Some(last) = last
                        && pressed(modifiers, key)
                    {
                        // The first key only shows where the cursor is.
                        let index = match self.selected.is_empty() && step.abs_diff(0) == 1 {
                            true => self.cursor,
                            false => self.cursor.saturating_add_signed(step).min(last),
                        };
                        self.select(index, modifiers);
                        self.scroll_to_cursor = true;
                    }
                }
            }
            if pressed(Modifiers::NONE, Key::Enter)
                && let Some(item) = self.items.get(self.cursor)
                && self.selected.contains(&item.name)
            {
                return Some(match item.is_dir && self.selected.len() == 1 {
                    true => Request::Go(self.child(&item.name)),
                    false => Request::Copy,
                });
            }
            for (key, request) in [
                (Key::Backspace, Request::Up),
                (Key::F5, Request::Refresh),
                (Key::F2, Request::Rename),
                (Key::Delete, Request::Delete),
                (Key::F7, Request::NewFolder),
            ] {
                if pressed(Modifiers::NONE, key) {
                    return Some(request);
                }
            }
            None
        })
    }

    /// `focused`: the keyboard belongs to this list.
    pub fn show(&mut self, ui: &mut egui::Ui, focused: bool) -> (Option<Request>, bool) {
        let mut request = None;
        let mut touched = false;
        if focused {
            request = self.keys(ui);
        }
        ui.horizontal(|ui| {
            let up = ui.add_enabled(self.parent().is_some(), egui::Button::new("위로"));
            if up.clicked() {
                request = Some(Request::Up);
            }
            if ui.button("새로 고침").clicked() {
                request = Some(Request::Refresh);
            }
            let mut text = self
                .typed
                .clone()
                .unwrap_or_else(|| match self.path.as_str() {
                    "" => "내 PC".to_owned(),
                    path => path.to_owned(),
                });
            let field = TextEdit::singleline(&mut text)
                .id_salt("path")
                .desired_width(f32::INFINITY);
            let field = ui.add(field);
            if std::mem::take(&mut self.edit_path) {
                field.request_focus();
            }
            if field.changed() {
                self.typed = Some(text);
            }
            if field.lost_focus()
                && let Some(path) = self.typed.take()
                && ui.input(|i| i.key_pressed(Key::Enter))
            {
                request = Some(Request::Go(path.trim().to_owned()));
            }
        });
        let files = !self.path.is_empty();
        let count = self.selected.len();
        ui.horizontal(|ui| {
            let copy = match self.side {
                Side::Local => "업로드 →",
                Side::Remote => "← 다운로드",
            };
            for (text, enabled, wanted) in [
                (copy, files && count > 0, Request::Copy),
                ("새 폴더", files, Request::NewFolder),
                ("이름 변경", files && count == 1, Request::Rename),
                ("삭제", files && count > 0, Request::Delete),
            ] {
                if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
                    request = Some(wanted);
                }
            }
            if self.loading {
                ui.spinner();
            } else if count > 0 {
                let chosen = self
                    .items
                    .iter()
                    .filter(|i| self.selected.contains(&i.name));
                let size: u64 = chosen.filter_map(|i| i.size).sum();
                ui.weak(format!("{count}개 선택, {}", size_text(size)));
            } else {
                ui.weak(format!("{}개", self.items.len()));
            }
        });
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        touched |= self.list(ui, focused, &mut request);
        (request, touched)
    }

    fn list(&mut self, ui: &mut egui::Ui, focused: bool, request: &mut Option<Request>) -> bool {
        // Columns from the right; the name gets the rest.
        let width = ui.available_width();
        let with_mode = self.side == Side::Remote && width > 460.0;
        let mode = width - if with_mode { 88.0 } else { 0.0 };
        let modified = mode - 128.0;
        let size = modified - 12.0;
        let name_end = size - 72.0;
        let small = FontId::proportional(12.0);

        let (header, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
        let weak = ui.visuals().weak_text_color();
        for (column, text, from, to) in [
            (Column::Name, "이름", 0.0, name_end),
            (Column::Size, "크기", name_end, size),
            (Column::Modified, "수정한 날짜", modified, mode),
        ] {
            let rect = egui::Rect::from_min_max(
                header.min + vec2(from, 0.0),
                pos2(header.left() + to, header.bottom()),
            );
            let response = ui.interact(rect, ui.scope_id().with(text), Sense::CLICK);
            if response.clicked() {
                self.sort = (column, self.sort.0 == column && !self.sort.1);
                self.sort();
            }
            let arrow = match self.sort {
                (sorted, false) if sorted == column => " ▲",
                (sorted, true) if sorted == column => " ▼",
                _ => "",
            };
            let (at, align) = match column {
                Column::Size => (rect.right_center(), Align2::RIGHT_CENTER),
                _ => (rect.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER),
            };
            let text = format!("{text}{arrow}");
            ui.painter().text(at, align, text, small.clone(), weak);
        }
        if with_mode {
            let at = pos2(header.left() + mode + 6.0, header.center().y);
            let painter = ui.painter();
            painter.text(at, Align2::LEFT_CENTER, "권한", small.clone(), weak);
        }

        let mut touched = false;
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_cursor) {
            let middle = self.cursor as f32 * ROW - ui.available_height() / 2.0;
            area = area.vertical_scroll_offset(middle.max(0.0));
        }
        let output = area.show_rows(ui, ROW, self.items.len(), |ui, rows| {
            for index in rows {
                let item = self.items[index].clone();
                let (rect, response) = ui.allocate_exact_size(vec2(width, ROW), Sense::CLICK);
                let visuals = ui.visuals();
                if self.selected.contains(&item.name) {
                    let fill = visuals.selection.bg_fill;
                    let fill = if focused {
                        fill
                    } else {
                        fill.gamma_multiply(0.5)
                    };
                    ui.painter().rect_filled(rect, 3.0, fill);
                } else if response.hovered() {
                    let fill = visuals.widgets.hovered.bg_fill;
                    ui.painter()
                        .rect_filled(rect, 3.0, fill.gamma_multiply(0.5));
                }
                let color = visuals.text_color();
                folder_icon(ui, rect.left_center() + vec2(14.0, 0.0), item.is_dir, color);
                let name = egui::Rect::from_min_max(
                    rect.min + vec2(28.0, 0.0),
                    pos2(rect.left() + name_end, rect.bottom()),
                );
                let text = if item.is_link {
                    format!("{} ↗", item.name)
                } else {
                    item.name.clone()
                };
                ui.painter()
                    .with_clip_rect(name.intersect(ui.clip_rect()))
                    .text(
                        name.left_center(),
                        Align2::LEFT_CENTER,
                        text,
                        FontId::proportional(13.5),
                        color,
                    );
                let cells = [
                    (
                        size,
                        Align2::RIGHT_CENTER,
                        item.size.map(size_text).unwrap_or_default(),
                    ),
                    (modified + 6.0, Align2::LEFT_CENTER, item.modified.clone()),
                    (
                        mode + 6.0,
                        Align2::LEFT_CENTER,
                        if with_mode {
                            item.mode.clone()
                        } else {
                            String::new()
                        },
                    ),
                ];
                for (x, align, text) in cells {
                    let at = pos2(rect.left() + x, rect.center().y);
                    ui.painter().text(at, align, text, small.clone(), weak);
                }
                if response.clicked() {
                    touched = true;
                    self.select(index, ui.input(|i| i.modifiers));
                }
                if response.double_clicked() {
                    *request = Some(match item.is_dir {
                        true => Request::Go(self.child(&item.name)),
                        false => Request::Copy,
                    });
                }
            }
        });
        // The space below the last row.
        let content = output.inner_rect.top() + output.content_size.y;
        let empty = egui::Rect::from_min_max(
            pos2(output.inner_rect.left(), content),
            output.inner_rect.max,
        );
        if empty.is_positive()
            && ui
                .interact(empty, ui.scope_id().with("empty"), Sense::CLICK)
                .clicked()
        {
            touched = true;
            self.selected.clear();
        }
        touched
    }
}

/// The name in folder `parent` that leads to `path`, if it is directly inside.
fn child_name(side: Side, parent: &str, path: &str) -> Option<String> {
    match side {
        Side::Local if parent.is_empty() => Some(path.to_owned()),
        Side::Local => {
            let rest = Path::new(path).strip_prefix(parent).ok()?;
            let mut parts = rest.components();
            let first = parts.next()?;
            let single = parts.next().is_none();
            single.then(|| first.as_os_str().to_string_lossy().into_owned())
        }
        Side::Remote => {
            let rest = path.strip_prefix(parent)?.trim_start_matches('/');
            (!rest.is_empty() && !rest.contains('/')).then(|| rest.to_owned())
        }
    }
}

fn folder_icon(ui: &egui::Ui, center: egui::Pos2, is_dir: bool, color: egui::Color32) {
    let painter = ui.painter();
    if is_dir {
        let accent = ui.visuals().hyperlink_color;
        let body = egui::Rect::from_center_size(center + vec2(0.0, 1.0), vec2(14.0, 9.0));
        painter.rect_filled(body, 1.5, accent);
        let tab = egui::Rect::from_min_size(body.min - vec2(0.0, 2.5), vec2(6.0, 4.0));
        painter.rect_filled(tab, 1.0, accent);
    } else {
        let page = egui::Rect::from_center_size(center, vec2(9.0, 12.0));
        let stroke = egui::Stroke::new(1.0, color.gamma_multiply(0.5));
        painter.rect_stroke(page, 1.0, stroke, egui::StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, is_dir: bool, size: u64) -> Item {
        Item {
            name: name.into(),
            is_dir,
            is_link: false,
            size: (!is_dir).then_some(size),
            modified: String::new(),
            seconds: 0,
            mode: String::new(),
        }
    }

    #[test]
    fn lists_are_sorted_and_selected() {
        let mut pane = Pane::new(Side::Remote);
        let items = vec![item("b", false, 1), item("A", false, 9), item("z", true, 0)];
        pane.fill("/home/me".into(), items.clone());
        let names =
            |pane: &Pane| -> Vec<String> { pane.items.iter().map(|i| i.name.clone()).collect() };
        assert_eq!(names(&pane), ["z", "A", "b"], "folders first, then by name");
        pane.sort = (Column::Size, false);
        pane.sort();
        assert_eq!(names(&pane), ["z", "b", "A"]);

        pane.select(0, Modifiers::NONE);
        pane.select(2, Modifiers::SHIFT);
        assert_eq!(pane.selected.len(), 3);
        pane.select(1, Modifiers::COMMAND);
        assert_eq!(pane.selected.len(), 2);
        // A refresh keeps the selection, as far as the files are still there.
        pane.fill("/home/me".into(), vec![item("A", false, 9)]);
        assert_eq!(pane.selected.iter().collect::<Vec<_>>(), ["A"]);
        // Going up selects the folder that was left.
        pane.fill(
            "/home".into(),
            vec![item("me", true, 0), item("you", true, 0)],
        );
        assert_eq!(pane.selected.iter().collect::<Vec<_>>(), ["me"]);
    }

    #[test]
    fn paths_go_up_to_the_drives() {
        let mut pane = Pane::new(Side::Local);
        assert_eq!(pane.parent(), None);
        assert_eq!(pane.child(r"C:\"), r"C:\");
        pane.path = r"C:\Users".into();
        assert_eq!(pane.child("me"), r"C:\Users\me");
        assert_eq!(pane.parent().as_deref(), Some(r"C:\"));
        pane.path = r"C:\".into();
        assert_eq!(pane.parent().as_deref(), Some(""));
    }

    #[test]
    fn sizes_and_modes() {
        assert_eq!(size_text(999), "999 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(5 << 40), "5.0 TB");
        assert_eq!(mode_text(Some(0o100_754)), "rwxr-xr--");
        assert_eq!(mode_text(None), "");
    }
}
