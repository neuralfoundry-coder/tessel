//! The main window: local files on the left, the server on the right, transfers below.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use anyhow::{Context as _, Result};
use egui::{Key, RichText, TextEdit, ViewportCommand, vec2};
use tessel_app::ssh::Login;

use crate::client::Client;
use crate::names;
use crate::pane::{Item, Pane, Request, Side, list_local, list_remote, size_text};
use crate::platform;
use crate::ssh::{self, Process, Target, Via};
use crate::transfer::{Cancelled, Choice, Copier, Progress, delete_remote};

/// Results of work done on other threads.
enum Event {
    Connected(u32, Result<(Client, String)>),
    Closed(u32),
    Hosts(Via, Vec<String>),
    Listed {
        side: Side,
        /// Counts the requests, to drop the answer to an older one.
        request: u64,
        path: String,
        result: Result<(Vec<Item>, usize)>,
    },
    /// Something in a folder was changed, or could not be.
    Changed(Side, Result<()>),
    Asked(Question),
    Finished(u64, Result<Vec<String>>),
}

/// A file exists already. Dropping the question cancels the transfer.
struct Question {
    job: u64,
    name: String,
    reply: Sender<(Choice, bool)>,
    always: bool,
}

enum Phase {
    Offline,
    Connecting,
    Online(Arc<Client>),
}

struct Connection {
    phase: Phase,
    /// Counts the attempts, to drop events of an earlier one.
    number: u32,
    target: Option<Target>,
    process: Process,
    cancel_file: Option<PathBuf>,
}

enum State {
    Waiting,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

struct Job {
    id: u64,
    side: Side,
    from: String,
    into: String,
    client: Arc<Client>,
    target: Target,
    state: State,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    notes: Vec<String>,
    /// When and at how many bytes the speed was last measured, and the speed.
    measured: (Instant, u64, f64),
}

enum Dialog {
    NewFolder(Side, String),
    Rename(Side, String, String),
    Delete(Side, Vec<String>),
    /// Leaving would stop transfers.
    Leave {
        quit: bool,
    },
    Notes(String, Vec<String>),
}

pub struct App {
    ctx: egui::Context,
    events: Receiver<Event>,
    sender: Sender<Event>,
    local: Pane,
    remote: Pane,
    /// Which list has the keyboard.
    active: Side,
    requests: u64,
    latest: [u64; 2],
    connection: Connection,
    form: Target,
    fresh_form: bool,
    recent: Vec<Target>,
    hosts: Vec<Target>,
    problem: Option<String>,
    jobs: Vec<Job>,
    next_job: u64,
    questions: VecDeque<Question>,
    dialog: Option<Dialog>,
    fresh_dialog: bool,
    quitting: bool,
}

const RECENT: usize = 10;

fn label(via: Via) -> &'static str {
    match via {
        Via::Windows => "Windows",
        Via::Wsl => "WSL",
    }
}

fn recent_file() -> Result<PathBuf> {
    Ok(protocol::state_dir()?.join("sftp.json"))
}

fn load_recent() -> Vec<Target> {
    let text = recent_file().ok().and_then(|path| fs::read(path).ok());
    let list = text.and_then(|text| serde_json::from_slice(&text).ok());
    list.unwrap_or_default()
}

fn save_recent(list: &[Target]) -> Result<()> {
    let path = recent_file()?;
    fs::create_dir_all(path.parent().context("no folder")?)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_vec_pretty(list)?)?;
    fs::rename(temp, path)?;
    Ok(())
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        let (sender, events) = channel();
        let recent = load_recent();
        let form = recent.first().cloned().unwrap_or_default();
        let mut app = Self {
            ctx: ctx.clone(),
            events,
            sender,
            local: Pane::new(Side::Local),
            remote: Pane::new(Side::Remote),
            active: Side::Local,
            requests: 0,
            latest: [0; 2],
            connection: Connection {
                phase: Phase::Offline,
                number: 0,
                target: None,
                process: Process::default(),
                cancel_file: None,
            },
            form,
            fresh_form: true,
            recent,
            hosts: Vec::new(),
            problem: None,
            jobs: Vec::new(),
            next_job: 0,
            questions: VecDeque::new(),
            dialog: None,
            fresh_dialog: false,
            quitting: false,
        };
        app.go(Side::Local, env::var("USERPROFILE").unwrap_or_default());
        for via in [Via::Windows, Via::Wsl] {
            app.work(move |events| {
                events.send(Event::Hosts(via, ssh::configured_hosts(via)));
            });
        }
        app
    }

    /// Runs something slow on a thread of its own.
    fn work(&self, task: impl FnOnce(&Events) + Send + 'static) {
        let events = self.reporter();
        thread::spawn(move || task(&events));
    }

    fn reporter(&self) -> Events {
        Events {
            sender: self.sender.clone(),
            ctx: self.ctx.clone(),
        }
    }

    fn pane(&mut self, side: Side) -> &mut Pane {
        match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        }
    }

    fn client(&self) -> Option<Arc<Client>> {
        match &self.connection.phase {
            Phase::Online(client) => Some(client.clone()),
            _ => None,
        }
    }

    // ---- connection ----

    /// Goes to the server that the terminal is logged in to.
    pub fn start_with(&mut self, login: Login) {
        self.form = login.target;
        if login.connect {
            self.connect();
        }
    }

    fn connect(&mut self) {
        if let Err(problem) = names::target(&self.form.host) {
            self.problem = Some(problem.to_owned());
            return;
        }
        self.disconnect();
        self.problem = None;
        self.form.host = self.form.host.trim().to_owned();
        let target = self.form.clone();
        let connection = &mut self.connection;
        connection.number += 1;
        let number = connection.number;
        let cancel_file = env::temp_dir().join(format!(
            "tessel-sftp-{}-{number}.cancel",
            std::process::id()
        ));
        // A leftover of an earlier process with the same number.
        let _ = fs::remove_file(&cancel_file);
        connection.phase = Phase::Connecting;
        connection.target = Some(target.clone());
        connection.process = Process::default();
        connection.cancel_file = Some(cancel_file.clone());
        let process = connection.process.clone();
        let on_close = self.reporter();
        self.work(move |events| {
            let result = ssh::connect(&target, &process, &cancel_file, move || {
                on_close.send(Event::Closed(number));
            });
            let result = result.and_then(|client| {
                let home = client.real_path(".")?;
                Ok((client, home))
            });
            let _ = fs::remove_file(&cancel_file);
            events.send(Event::Connected(number, result));
        });
    }

    fn disconnect(&mut self) {
        // Ends the SSH client, and with it all requests under way.
        self.connection.process.stop();
        self.connection.phase = Phase::Offline;
        self.connection.cancel_file = None;
        self.remote = Pane::new(Side::Remote);
        self.active = Side::Local;
        self.fresh_form = true;
    }

    fn on_connected(&mut self, result: Result<(Client, String)>) {
        match result {
            Ok((client, home)) => {
                self.connection.phase = Phase::Online(Arc::new(client));
                self.connection.cancel_file = None;
                if let Some(target) = self.connection.target.clone() {
                    self.recent.retain(|t| *t != target);
                    self.recent.insert(0, target);
                    self.recent.truncate(RECENT);
                    // Only a convenience.
                    let _ = save_recent(&self.recent);
                }
                self.active = Side::Remote;
                self.go(Side::Remote, home);
            }
            Err(error) => {
                self.disconnect();
                self.problem = Some(format!("{error:#}"));
            }
        }
    }

    // ---- folders ----

    fn go(&mut self, side: Side, path: String) {
        self.requests += 1;
        let request = self.requests;
        self.latest[side as usize] = request;
        self.pane(side).loading = true;
        let client = self.client();
        self.work(move |events| {
            let result = match (side, client) {
                (Side::Local, _) => list_local(&path).map(|items| (items, 0)),
                (Side::Remote, Some(client)) => list_remote(&client, &path),
                (Side::Remote, None) => return,
            };
            events.send(Event::Listed {
                side,
                request,
                path,
                result,
            });
        });
    }

    fn refresh(&mut self, side: Side) {
        if side == Side::Local || self.client().is_some() {
            let path = self.pane(side).path.clone();
            self.go(side, path);
        }
    }

    fn change(
        &self,
        side: Side,
        task: impl FnOnce(Option<&Client>) -> Result<()> + Send + 'static,
    ) {
        let client = self.client();
        self.work(move |events| events.send(Event::Changed(side, task(client.as_deref()))));
    }

    fn request(&mut self, side: Side, request: Request) {
        match request {
            Request::Go(path) if side == Side::Local => {
                // Also tidies up what was typed, such as `c:/users/..`.
                let path = match path.as_str() {
                    "" | "내 PC" => String::new(),
                    path => match std::path::absolute(path) {
                        Ok(path) => path.display().to_string(),
                        Err(_) => path.to_owned(),
                    },
                };
                self.go(side, path);
            }
            Request::Go(path) => {
                let path = match path.as_str() {
                    "" => "/".to_owned(),
                    path if path.starts_with('/') => path.to_owned(),
                    path => self.remote.child(path),
                };
                self.go(side, path);
            }
            Request::Up => {
                if let Some(path) = self.pane(side).parent() {
                    self.go(side, path);
                }
            }
            Request::Refresh => self.refresh(side),
            Request::Copy => {
                let pane = self.pane(side);
                let chosen: Vec<_> = pane.selected.iter().map(|n| pane.child(n)).collect();
                self.copy(side, chosen);
            }
            Request::NewFolder => self.ask(Dialog::NewFolder(side, "새 폴더".into())),
            Request::Rename => {
                let selected = &self.pane(side).selected;
                if let (Some(name), 1) = (selected.first().cloned(), selected.len()) {
                    self.ask(Dialog::Rename(side, name.clone(), name));
                }
            }
            Request::Delete => {
                let names: Vec<_> = self.pane(side).selected.iter().cloned().collect();
                if !names.is_empty() && !self.pane(side).path.is_empty() {
                    self.ask(Dialog::Delete(side, names));
                }
            }
        }
    }

    fn ask(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.fresh_dialog = true;
    }

    // ---- transfers ----

    /// Copies from `side` to the folder shown on the other one.
    fn copy(&mut self, side: Side, paths: Vec<String>) {
        let (Some(client), Some(target)) = (self.client(), self.connection.target.clone()) else {
            self.problem = Some("먼저 서버에 연결하세요.".into());
            return;
        };
        let into = match side {
            Side::Local => self.remote.path.clone(),
            Side::Remote => self.local.path.clone(),
        };
        if into.is_empty() {
            self.pane(match side {
                Side::Local => Side::Remote,
                Side::Remote => Side::Local,
            })
            .error = Some("받을 폴더를 먼저 여세요.".into());
            return;
        }
        for from in paths {
            self.next_job += 1;
            self.jobs.push(Job {
                id: self.next_job,
                side,
                from,
                into: into.clone(),
                client: client.clone(),
                target: target.clone(),
                state: State::Waiting,
                cancel: Default::default(),
                progress: Default::default(),
                notes: Vec::new(),
                measured: (Instant::now(), 0, 0.0),
            });
        }
        self.start_next();
    }

    fn active_jobs(&self) -> usize {
        let active = |job: &&Job| matches!(job.state, State::Waiting | State::Running);
        self.jobs.iter().filter(active).count()
    }

    /// One at a time: more would share the same connection anyway.
    fn start_next(&mut self) {
        if self.jobs.iter().any(|j| matches!(j.state, State::Running)) {
            return;
        }
        let waiting = |job: &&mut Job| matches!(job.state, State::Waiting);
        let Some(job) = self.jobs.iter_mut().find(waiting) else {
            return;
        };
        job.state = State::Running;
        job.measured = (Instant::now(), 0, 0.0);
        let (id, side, from, into) = (job.id, job.side, job.from.clone(), job.into.clone());
        let (client, cancel) = (job.client.clone(), job.cancel.clone());
        let progress = job.progress.clone();
        self.work(move |events| {
            let mut ask = |name: &str| {
                let (reply, answer) = channel();
                events.send(Event::Asked(Question {
                    job: id,
                    name: name.to_owned(),
                    reply,
                    always: false,
                }));
                answer.recv().ok()
            };
            let mut copier = Copier::new(&client, &cancel, &progress, &mut ask);
            let result = match side {
                Side::Local => copier.upload(from.as_ref(), &into),
                Side::Remote => copier.download(&from, into.as_ref()),
            };
            let skipped = std::mem::take(&mut copier.skipped);
            events.send(Event::Finished(id, result.map(|()| skipped)));
        });
    }

    fn cancel_job(&mut self, id: u64) {
        self.questions.retain(|q| q.job != id);
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.cancel.store(true, Ordering::Relaxed);
            if matches!(job.state, State::Waiting) {
                job.state = State::Cancelled;
            }
        }
    }

    fn retry(&mut self, id: u64) {
        let (client, target) = (self.client(), self.connection.target.clone());
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return;
        };
        match client {
            Some(client) if target.as_ref() == Some(&job.target) => {
                job.client = client;
                job.state = State::Waiting;
                job.cancel = Default::default();
                job.progress = Default::default();
                self.start_next();
            }
            _ => {
                let host = job.target.host.clone();
                self.problem = Some(format!("먼저 {host} 서버에 다시 연결하세요."));
            }
        }
    }

    // ---- events ----

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected(number, result) if number == self.connection.number => {
                if matches!(self.connection.phase, Phase::Connecting) {
                    self.on_connected(result);
                }
            }
            Event::Closed(number) if number == self.connection.number => {
                if matches!(self.connection.phase, Phase::Online(_)) {
                    self.disconnect();
                    self.problem = Some("서버와 연결이 끊겼습니다.".into());
                }
            }
            Event::Connected(..) | Event::Closed(_) => {}
            Event::Hosts(via, hosts) => {
                let targets = hosts.into_iter().map(|host| Target::new(via, host));
                self.hosts.extend(targets);
                self.hosts.sort_by_key(|t| (t.via, t.host.clone()));
            }
            Event::Listed {
                side,
                request,
                path,
                result,
            } if self.latest[side as usize] == request => {
                let pane = self.pane(side);
                match result {
                    Ok((items, unusable)) => {
                        pane.fill(path, items);
                        if unusable > 0 {
                            pane.error =
                                Some(format!("쓸 수 없는 이름 {unusable}개를 숨겼습니다."));
                        }
                    }
                    Err(error) => {
                        pane.loading = false;
                        pane.error = Some(format!("{error:#}"));
                    }
                }
            }
            Event::Listed { .. } => {}
            Event::Changed(side, result) => {
                self.refresh(side);
                if let Err(error) = result {
                    self.problem = Some(format!("{error:#}"));
                }
            }
            Event::Asked(question) => {
                let running = self.jobs.iter().find(|j| j.id == question.job);
                // Otherwise it was cancelled meanwhile; dropping the question ends it.
                if running.is_some_and(|j| !j.cancel.load(Ordering::Relaxed)) {
                    self.questions.push_back(question);
                }
            }
            Event::Finished(id, result) => {
                let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
                    return;
                };
                job.state = match result {
                    Ok(notes) => {
                        job.notes = notes;
                        State::Done
                    }
                    Err(error) if error.is::<Cancelled>() => State::Cancelled,
                    Err(error) => State::Failed(format!("{error:#}")),
                };
                let changed = match job.side {
                    Side::Local => Side::Remote,
                    Side::Remote => Side::Local,
                };
                self.refresh(changed);
                self.start_next();
            }
        }
    }

    // ---- drawing ----

    fn connect_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(ui.available_height() * 0.08);
        ui.vertical_centered(|ui| {
            ui.set_max_width(420.0);
            ui.heading("서버에 연결");
            ui.add_space(10.0);
        });
        let margin = ((ui.available_width() - 420.0) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| self.connect_form(ui));
        });
    }

    fn connect_form(&mut self, ui: &mut egui::Ui) {
        if matches!(self.connection.phase, Phase::Connecting) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("{}에 연결하는 중…", self.form.host));
                if ui.button("취소").clicked() {
                    self.disconnect();
                }
            });
            // The password window says through a file that the user has given up.
            let gave_up = |file: &PathBuf| file.exists();
            if self.connection.cancel_file.as_ref().is_some_and(gave_up) {
                self.disconnect();
            }
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            return;
        }
        let (mut connect, mut edited) = (false, false);
        ui.horizontal(|ui| {
            let field = TextEdit::singleline(&mut self.form.host)
                .hint_text("사용자@서버 또는 사용자@서버:포트")
                .desired_width(300.0);
            let field = ui.add(field);
            edited |= field.changed();
            if std::mem::take(&mut self.fresh_form) {
                field.request_focus();
            }
            connect |= field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            connect |= ui.button("연결").clicked();
        });
        ui.horizontal(|ui| {
            ui.label("SSH 키와 설정:");
            for via in [Via::Windows, Via::Wsl] {
                edited |= ui
                    .radio_value(&mut self.form.via, via, label(via))
                    .changed();
            }
        });
        if edited {
            // The key and the like belong to the server that was there before.
            self.form = Target::new(self.form.via, std::mem::take(&mut self.form.host));
        }
        ui.weak("비밀번호와 키 암호는 저장하지 않습니다.");
        if let Some(problem) = &self.problem {
            ui.add_space(6.0);
            ui.set_max_width(420.0);
            ui.colored_label(ui.visuals().warn_fg_color, problem);
        }
        ui.add_space(12.0);
        let known: Vec<_> = self
            .hosts
            .iter()
            .filter(|t| !self.recent.contains(t))
            .collect();
        let lists = [
            ("최근 연결", self.recent.iter().collect::<Vec<_>>()),
            ("SSH 설정에 있는 서버", known),
        ];
        let mut chosen = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (title, targets) in lists {
                    if targets.is_empty() {
                        continue;
                    }
                    ui.label(RichText::new(title).strong());
                    for target in targets {
                        let text = format!("{}  ({})", target.host, label(target.via));
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            chosen = Some(target.clone());
                        }
                    }
                    ui.add_space(8.0);
                }
            });
        if let Some(target) = chosen {
            self.form = target;
            connect = true;
        }
        if connect {
            self.connect();
        }
    }

    fn transfers(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("전송").strong());
            let active = self.active_jobs();
            if active > 0 {
                ui.weak(format!("{active}개 남음"));
            }
            let finished = self.jobs.len() > active;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(finished, egui::Button::new("끝난 항목 지우기"))
                    .clicked()
                {
                    self.jobs
                        .retain(|j| matches!(j.state, State::Waiting | State::Running));
                }
            });
        });
        let mut action = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for job in &mut self.jobs {
                    ui.horizontal(|ui| job_row(ui, job, &mut action));
                }
            });
        match action {
            Some(JobAction::Cancel(id)) => self.cancel_job(id),
            Some(JobAction::Retry(id)) => self.retry(id),
            Some(JobAction::Remove(id)) => self.jobs.retain(|j| j.id != id),
            Some(JobAction::Notes(name, notes)) => self.ask(Dialog::Notes(name, notes)),
            None => {}
        }
        if self.active_jobs() > 0 {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
    }

    fn question(&mut self, ctx: &egui::Context) {
        let Some(question) = self.questions.front_mut() else {
            return;
        };
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("question")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading("같은 이름의 파일이 있습니다");
            ui.add_space(6.0);
            ui.label(&question.name);
            ui.add_space(6.0);
            ui.checkbox(&mut question.always, "이 전송의 나머지 파일에도 적용");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (text, picked) in [
                    ("건너뛰기", Choice::Skip),
                    ("이름을 바꿔 저장", Choice::Rename),
                    ("덮어쓰기", Choice::Overwrite),
                ] {
                    if ui.button(text).clicked() {
                        choice = Some(picked);
                    }
                }
                ui.button("전송 취소").clicked()
            })
            .inner
        });
        let cancel =
            modal.inner || ctx.input_mut(|i| i.consume_key(Default::default(), Key::Escape));
        if cancel {
            let job = question.job;
            self.cancel_job(job);
        } else if let Some(choice) = choice
            && let Some(question) = self.questions.pop_front()
        {
            let _ = question.reply.send((choice, question.always));
        }
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let fresh = std::mem::take(&mut self.fresh_dialog);
        let (mut accept, mut close) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(400.0);
            let mut problem = None;
            let mut confirm = "확인";
            match &mut dialog {
                Dialog::NewFolder(side, name) | Dialog::Rename(side, _, name) => {
                    let field = ui.vertical(|ui| {
                        ui.label("이름");
                        ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY))
                    });
                    let field = field.inner;
                    if fresh {
                        field.request_focus();
                    }
                    problem = match side {
                        Side::Local => names::problem(name),
                        Side::Remote => names::remote_problem(name),
                    };
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    accept = enter && problem.is_none();
                }
                Dialog::Delete(side, names) => {
                    ui.heading(format!("{}개를 지울까요?", names.len()));
                    ui.add_space(6.0);
                    for name in names.iter().take(6) {
                        ui.label(name.as_str());
                    }
                    if names.len() > 6 {
                        ui.weak(format!("외 {}개", names.len() - 6));
                    }
                    ui.add_space(6.0);
                    ui.label(match side {
                        Side::Local => "휴지통으로 옮깁니다.",
                        Side::Remote => {
                            "서버에서는 되돌릴 수 없습니다. 폴더는 안의 파일까지 모두 지웁니다."
                        }
                    });
                    confirm = "삭제";
                }
                Dialog::Leave { quit } => {
                    ui.heading("전송이 끝나지 않았습니다");
                    ui.add_space(6.0);
                    ui.label("지금 끊으면 남은 전송이 중단됩니다.");
                    confirm = if *quit { "종료" } else { "연결 끊기" };
                }
                Dialog::Notes(name, notes) => {
                    ui.heading(format!("{name}: 건너뛴 항목 {}개", notes.len()));
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for note in notes.iter() {
                                ui.label(note.as_str());
                            }
                        });
                }
            }
            if let Some(problem) = problem {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = ui.button("취소");
                if fresh && matches!(dialog, Dialog::Delete(..) | Dialog::Leave { .. }) {
                    cancel.request_focus();
                }
                close |= cancel.clicked();
                let button = egui::Button::new(confirm);
                accept |= ui.add_enabled(problem.is_none(), button).clicked();
            });
        });
        close |= modal.should_close();
        if accept {
            self.accept(dialog);
        } else if !close {
            self.dialog = Some(dialog);
        }
    }

    fn accept(&mut self, dialog: Dialog) {
        match dialog {
            Dialog::NewFolder(side, name) => {
                let path = self.pane(side).child(&name);
                self.change(side, move |client| match (side, client) {
                    (Side::Remote, Some(client)) => client.make_dir(&path),
                    (Side::Remote, None) => Ok(()),
                    (Side::Local, _) => Ok(fs::create_dir(path)?),
                });
            }
            Dialog::Rename(side, old, new) if old != new => {
                let (from, to) = (self.pane(side).child(&old), self.pane(side).child(&new));
                self.change(side, move |client| match (side, client) {
                    (Side::Remote, Some(client)) => client.rename(&from, &to),
                    (Side::Remote, None) => Ok(()),
                    (Side::Local, _) => {
                        // A change of case only is the same file.
                        let same = old.to_lowercase() == new.to_lowercase();
                        if !same && fs::symlink_metadata(&to).is_ok() {
                            anyhow::bail!("같은 이름이 이미 있습니다");
                        }
                        Ok(fs::rename(from, to)?)
                    }
                });
            }
            Dialog::Delete(side, names) => {
                let paths: Vec<_> = names.iter().map(|n| self.pane(side).child(n)).collect();
                self.pane(side).loading = true;
                self.change(side, move |client| {
                    for path in paths {
                        match (side, client) {
                            (Side::Remote, Some(client)) => delete_remote(client, &path)?,
                            (Side::Remote, None) => {}
                            (Side::Local, _) => platform::recycle(path.as_ref())?,
                        }
                    }
                    Ok(())
                });
            }
            Dialog::Leave { quit } => {
                for job in &mut self.jobs {
                    job.cancel.store(true, Ordering::Relaxed);
                    if matches!(job.state, State::Waiting) {
                        job.state = State::Cancelled;
                    }
                }
                self.questions.clear();
                self.disconnect();
                if quit {
                    self.quitting = true;
                    self.ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Dialog::Rename(..) | Dialog::Notes(..) => {}
        }
    }
}

struct Events {
    sender: Sender<Event>,
    ctx: egui::Context,
}

impl Events {
    fn send(&self, event: Event) {
        let _ = self.sender.send(event);
        self.ctx.request_repaint();
    }
}

enum JobAction {
    Cancel(u64),
    Retry(u64),
    Remove(u64),
    Notes(String, Vec<String>),
}

fn job_row(ui: &mut egui::Ui, job: &mut Job, action: &mut Option<JobAction>) {
    let name = job.from.rsplit(['/', '\\']).find(|n| !n.is_empty());
    let name = name.unwrap_or(&job.from).to_owned();
    let arrow = if job.side == Side::Local {
        "→"
    } else {
        "←"
    };
    let cell = |ui: &mut egui::Ui, width: f32, text: &str| {
        let label = egui::Label::new(text).truncate();
        ui.allocate_ui_with_layout(
            vec2(width, 20.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(width);
                ui.add(label)
            },
        );
    };
    cell(
        ui,
        (ui.available_width() * 0.32).min(360.0),
        &format!("{arrow} {name}"),
    );
    let load = |value: &AtomicU64| value.load(Ordering::Relaxed);
    let (done, total) = (load(&job.progress.done), load(&job.progress.total));
    match &job.state {
        State::Running => {
            let (since, bytes, speed) = job.measured;
            let elapsed = since.elapsed().as_secs_f64();
            if elapsed >= 1.0 {
                let now = done.saturating_sub(bytes) as f64 / elapsed;
                // Smoothed, so that the number can be read.
                let speed = if speed == 0.0 {
                    now
                } else {
                    speed * 0.6 + now * 0.4
                };
                job.measured = (Instant::now(), done, speed);
            }
            let share = match total {
                0 => 0.0,
                total => (done as f64 / total as f64).min(1.0) as f32,
            };
            let bar = egui::ProgressBar::new(share)
                .desired_width(200.0)
                .show_percentage();
            ui.add(bar);
            ui.weak(format!(
                "{} / {}, {}/s",
                size_text(done),
                size_text(total),
                size_text(job.measured.2 as u64)
            ));
            if ui.small_button("취소").clicked() {
                *action = Some(JobAction::Cancel(job.id));
            }
        }
        State::Waiting => {
            ui.weak("기다리는 중");
            if ui.small_button("취소").clicked() {
                *action = Some(JobAction::Cancel(job.id));
            }
        }
        State::Done => {
            ui.weak(format!("완료, {}", size_text(total)));
            if !job.notes.is_empty() {
                let text = format!("건너뛴 항목 {}개", job.notes.len());
                if ui.small_button(text).clicked() {
                    *action = Some(JobAction::Notes(name, job.notes.clone()));
                }
            }
        }
        State::Failed(_) | State::Cancelled => {
            if ui.small_button("다시 시도").clicked() {
                *action = Some(JobAction::Retry(job.id));
            }
            if ui.small_button("지우기").clicked() {
                *action = Some(JobAction::Remove(job.id));
            }
            match &job.state {
                State::Failed(error) => {
                    let text = RichText::new(error).color(ui.visuals().warn_fg_color);
                    ui.add(egui::Label::new(text).truncate());
                }
                _ => _ = ui.weak("취소됨"),
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }
}

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        while let Ok(event) = self.events.try_recv() {
            self.on_event(event);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.active_jobs() > 0
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.ask(Dialog::Leave { quit: true });
        }
        let dropped: Vec<String> = ctx.input(|i| {
            let paths = i.raw.dropped_files.iter().map(|f| f.path());
            paths.filter_map(|p| p.to_str().map(String::from)).collect()
        });
        if !dropped.is_empty() {
            self.copy(Side::Local, dropped);
        }

        let blocked = self.dialog.is_some() || !self.questions.is_empty();
        let keyboard = !blocked && ctx.memory(|m| m.focused().is_none());
        if keyboard && ctx.input_mut(|i| i.consume_key(Default::default(), Key::F6)) {
            self.active = match (self.active, self.client()) {
                (Side::Local, Some(_)) => Side::Remote,
                _ => Side::Local,
            };
        }
        egui::Panel::bottom("transfers")
            .resizable(true)
            .default_size(150.0)
            .show(ui, |ui| self.transfers(ui));
        let half = ui.available_width() / 2.0;
        let mut requests = Vec::new();
        egui::Panel::left("local")
            .resizable(true)
            .default_size(half)
            .size_range(260.0..=(ui.available_width() - 300.0).max(261.0))
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("내 PC").strong());
                let focused = keyboard && self.active == Side::Local;
                let (request, touched) = self.local.show(ui, focused);
                if touched {
                    self.active = Side::Local;
                }
                requests.extend(request.map(|r| (Side::Local, r)));
            });
        egui::CentralPanel::default().show(ui, |ui| {
            if !matches!(self.connection.phase, Phase::Online(_)) {
                self.connect_page(ui);
                return;
            }
            let host = self.connection.target.as_ref().map(|t| t.host.clone());
            ui.horizontal(|ui| {
                ui.label(RichText::new(host.unwrap_or_default()).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("연결 끊기").clicked() {
                        if self.active_jobs() > 0 {
                            self.ask(Dialog::Leave { quit: false });
                        } else {
                            self.disconnect();
                        }
                    }
                });
            });
            if let Some(problem) = self.problem.clone() {
                ui.horizontal(|ui| {
                    if ui.small_button("닫기").clicked() {
                        self.problem = None;
                    }
                    ui.colored_label(ui.visuals().warn_fg_color, problem);
                });
            }
            let focused = keyboard && self.active == Side::Remote;
            let (request, touched) = self.remote.show(ui, focused);
            if touched {
                self.active = Side::Remote;
            }
            requests.extend(request.map(|r| (Side::Remote, r)));
        });
        for (side, request) in requests {
            self.request(side, request);
        }
        if self.questions.is_empty() {
            self.show_dialog(&ctx);
        } else {
            self.question(&ctx);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.connection.process.stop();
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event as Input, Modifiers};

    use super::*;

    fn frame(app: &mut App, events: Vec<Input>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1080.0, 680.0),
            )),
            events,
            ..Default::default()
        };
        let ctx = app.ctx.clone();
        let mut output = ctx.run_ui(input, |ui| app.draw(ui));
        output.textures_delta.clear();
    }

    fn press(app: &mut App, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            let event = Input::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            };
            frame(app, vec![event]);
        }
    }

    /// Lets the threads finish what they were asked to do.
    fn settle(app: &mut App) {
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(10));
            frame(app, Vec::new());
        }
    }

    #[test]
    fn folders_are_made_and_renamed_with_the_keyboard() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(&egui::Context::default());
        app.fresh_form = false;
        app.go(Side::Local, dir.path().display().to_string());
        settle(&mut app);
        for (key, name) in [
            (Key::F7, "first"),
            (Key::F7, "가나 다"),
            (Key::F2, "renamed"),
        ] {
            press(&mut app, key, Modifiers::NONE);
            press(&mut app, Key::A, Modifiers::COMMAND);
            for c in name.chars() {
                frame(&mut app, vec![Input::Text(c.to_string())]);
                frame(&mut app, Vec::new());
            }
            press(&mut app, Key::Enter, Modifiers::NONE);
            settle(&mut app);
            assert!(dir.path().join(name).is_dir(), "{name}");
            assert!(app.dialog.is_none() && app.problem.is_none());
            // For the renaming that comes next.
            press(&mut app, Key::Home, Modifiers::NONE);
        }
        assert!(!dir.path().join("first").exists());
        assert_eq!(app.local.items.len(), 2);
    }

    #[test]
    fn unfinished_transfers_hold_the_window_open() {
        let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(server.path().join("a.txt"), "new").unwrap();
        fs::write(pc.path().join("a.txt"), "old").unwrap();
        let mut app = App::new(&egui::Context::default());
        app.fresh_form = false;
        app.recent.clear();
        let client = crate::client::tests::serve(server.path(), &[], usize::MAX);
        app.connection.phase = Phase::Online(Arc::new(client));
        app.connection.target = Some(app.form.clone());
        app.go(Side::Remote, "/".into());
        app.go(Side::Local, pc.path().display().to_string());
        settle(&mut app);
        app.copy(Side::Remote, vec!["/a.txt".into()]);
        settle(&mut app);
        assert_eq!(app.questions.len(), 1);
        assert_eq!(app.active_jobs(), 1);
        // Escape cancels the transfer that asks, and nothing is lost.
        press(&mut app, Key::Escape, Modifiers::NONE);
        settle(&mut app);
        assert!(matches!(app.jobs[0].state, State::Cancelled));
        assert_eq!(fs::read(pc.path().join("a.txt")).unwrap(), b"old");

        app.retry(1);
        settle(&mut app);
        let question = app.questions.pop_front().unwrap();
        question.reply.send((Choice::Overwrite, false)).unwrap();
        settle(&mut app);
        assert!(matches!(app.jobs[0].state, State::Done));
        assert_eq!(fs::read(pc.path().join("a.txt")).unwrap(), b"new");
    }
}
