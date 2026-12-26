//! The window: routes input, tracks sessions and tabs, and paints.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use protocol::{Client, ClientMsg, HostMsg, PROTOCOL_VERSION, SessionId, SessionInfo, SpawnSpec};
use render::{FontConfig, PaneView, Rect, Theme};
use term_core::{
    BlockStatus, Cursor, CursorShape, Event, Frame, Scroll, SelectionKind, Size, Terminal,
    ViewPoint,
};
use tessel_app::config::{self, CloseButton, Config, Profile, Style};
use tessel_app::hotkey::{self, HotkeyGuard};
use tessel_app::input::{self, KeyInput, MouseButton, MouseInput};
use tessel_app::keymap::{Action, Keymap};
use tessel_app::layout::{Axis, CloseOutcome, Direction, DividerId, PaneTree};
use tessel_app::look;
use tessel_app::palette::{self, PaletteCommand, PaletteItem};
use tessel_app::ssh;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::windows::{
    CornerPreference, IconExtWindows, WindowAttributesExtWindows, WindowExtWindows,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Icon, ResizeDirection, Window, WindowId, WindowLevel};

use crate::chrome::{
    self, BlockAction, BlockNote, Command, Confirm, Overlay, PaneChrome, TabView, View,
};
use crate::gfx::{Gfx, Painted};
use crate::keys::{self, Clipboard};
use crate::platform;
use crate::settings::{self, Settings};
use crate::windows::{self, Dropped, Placement, Saved, Slot, Tab};

/// Messages buffered before the pipe reader blocks and pushes back on the host.
/// Each can hold 128 KB. Enough for the shell to keep running while a frame waits for
/// the display, yet small, because everything queued delays the effect of Ctrl+C.
const QUEUE: usize = 32;
/// Longest time spent on shell output between two frames.
const DRAIN_BUDGET: Duration = Duration::from_millis(12);
const PANE_GAP: f32 = 4.0;
const BLINK: Duration = Duration::from_millis(530);
/// Stop blinking after this long without input, so an idle window costs nothing.
const BLINK_LIMIT: Duration = Duration::from_secs(10);
/// Longest wait for a program to finish a synchronized screen update.
const SYNC_LIMIT: Duration = Duration::from_millis(150);
const TOAST: Duration = Duration::from_secs(6);
const WHEEL_LINES: f32 = 3.0;

pub enum UserEvent {
    /// Messages are waiting in the queue.
    Wake,
    Connected(u64, Result<Client>),
    Config(Result<Config>),
    Hotkey,
    Show,
    /// Win+C or Win+V.
    Clipboard(Clipboard),
}

struct Session {
    term: Terminal,
    /// `None` until the first snapshot arrives.
    seq: Option<u64>,
    info: SessionInfo,
    /// Size last requested from the host.
    requested: Size,
    exited: bool,
    /// Block picked with the previous/next block commands.
    block: Option<u64>,
    last_frame: Option<Rc<Frame>>,
    sync_since: Option<Instant>,
}

impl Session {
    /// The frame to draw; the previous one while the program is mid-update.
    fn frame(&mut self) -> Rc<Frame> {
        if self.term.synchronized() {
            let since = *self.sync_since.get_or_insert_with(Instant::now);
            if let Some(frame) = &self.last_frame
                && since.elapsed() < SYNC_LIMIT
                && frame.size == self.term.size()
            {
                return frame.clone();
            }
        } else {
            self.sync_since = None;
        }
        let frame = Rc::new(self.term.frame());
        self.last_frame = Some(frame.clone());
        frame
    }
}

enum Pending {
    Tab,
    Split {
        target: SessionId,
        axis: Axis,
    },
    /// Replaces a session whose process did not survive a reboot.
    Restore {
        old: SessionId,
    },
}

enum Drag {
    None,
    Select(SessionId),
    /// Buttons captured by a program that asked for mouse events.
    Report(SessionId, MouseButton),
    Divider(DividerId, Axis),
}

struct Mouse {
    /// Moved since the last key, so controls may appear under it.
    active: bool,
    x: f32,
    y: f32,
    drag: Drag,
    last_cell: Option<(SessionId, ViewPoint)>,
    last_click: Option<(Instant, SessionId, ViewPoint, u8)>,
    wheel: f32,
}

struct Pane {
    id: SessionId,
    rect: Rect,
    grid: Rect,
    size: Size,
}

pub struct App {
    proxy: EventLoopProxy<UserEvent>,
    slot: Slot,
    config: Config,
    /// The settings as saved, while `config` shows ones that are still being changed.
    saved_config: Option<Config>,
    theme: Theme,
    keymap: Keymap,
    font_delta: f32,
    _watcher: Option<config::Watcher>,
    hotkey: Option<HotkeyGuard>,
    keys: Option<keys::Guard>,

    window: Option<Arc<Window>>,
    /// The window must be made anew to get a transparent background.
    reopen: bool,
    gfx: Option<Gfx>,
    egui: egui::Context,
    egui_state: Option<egui_winit::State>,
    visible: bool,
    focused: bool,
    dropdown: bool,
    saved_placement: Option<Placement>,

    client: Option<Client>,
    generation: u64,
    queue: Option<Receiver<HostMsg>>,
    waking: Arc<AtomicBool>,
    last_connect: Option<Instant>,
    listed: Option<Vec<SessionInfo>>,
    saved_layout: Option<Option<String>>,
    ready: bool,

    sessions: HashMap<SessionId, Session>,
    tabs: Vec<Tab>,
    active: usize,
    pending: HashMap<u64, Pending>,
    next_req: u64,
    layout_dirty: bool,

    overlay: Overlay,
    overlay_rect: Option<egui::Rect>,
    controls: Vec<egui::Rect>,
    toasts: Vec<(String, Instant)>,
    preedit: Option<String>,
    mods: ModifiersState,
    mouse: Mouse,
    last_input: Instant,
    repaint_at: Option<Instant>,
}

impl App {
    pub fn new(proxy: EventLoopProxy<UserEvent>, slot: Slot) -> Self {
        let mut toasts = Vec::new();
        let config = Config::load().unwrap_or_else(|error| {
            toasts.push((
                format!("설정을 읽지 못해 기본값을 사용합니다.\n{error:#}"),
                Instant::now(),
            ));
            Config::default()
        });
        let (keymap, problems) = Keymap::new(config.shortcuts, &config.keys);
        let problems = problems.into_iter().chain(config.warnings.iter().cloned());
        toasts.extend(problems.map(|p| (p, Instant::now())));
        let events = proxy.clone();
        let watcher = config::watch(move |result| {
            let _ = events.send_event(UserEvent::Config(result));
        });
        if let Err(error) = &watcher {
            toasts.push((
                format!("설정 변경을 감지할 수 없습니다: {error:#}"),
                Instant::now(),
            ));
        }
        let mut app = Self {
            proxy,
            slot,
            theme: config.theme(),
            config,
            saved_config: None,
            keymap,
            font_delta: 0.0,
            _watcher: watcher.ok(),
            hotkey: None,
            keys: None,
            window: None,
            reopen: false,
            gfx: None,
            egui: egui::Context::default(),
            egui_state: None,
            visible: true,
            focused: true,
            dropdown: false,
            saved_placement: None,
            client: None,
            generation: 0,
            queue: None,
            waking: Arc::new(AtomicBool::new(false)),
            last_connect: None,
            listed: None,
            saved_layout: None,
            ready: false,
            sessions: HashMap::new(),
            tabs: Vec::new(),
            active: 0,
            pending: HashMap::new(),
            next_req: 1,
            layout_dirty: false,
            overlay: Overlay::None,
            overlay_rect: None,
            controls: Vec::new(),
            toasts,
            preedit: None,
            mods: ModifiersState::empty(),
            mouse: Mouse {
                active: false,
                x: 0.0,
                y: 0.0,
                drag: Drag::None,
                last_cell: None,
                last_click: None,
                wheel: 0.0,
            },
            last_input: Instant::now(),
            repaint_at: None,
        };
        app.register_hotkey(true);
        app
    }

    fn toast(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.toasts.retain(|(text, _)| *text != message);
        self.toasts.push((message, Instant::now()));
        self.redraw();
    }

    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// Only one window can own the hotkey; the others try again when they get the focus.
    fn register_hotkey(&mut self, report: bool) {
        // The old registration must go first or the same key reports a conflict.
        self.hotkey = None;
        if self.config.hotkey.is_empty() {
            return;
        }
        let proxy = self.proxy.clone();
        match hotkey::register(&self.config.hotkey, move || {
            let _ = proxy.send_event(UserEvent::Hotkey);
        }) {
            Ok(guard) => self.hotkey = Some(guard),
            Err(error) if report && !windows::others_running(self.slot.number) => {
                self.toast(format!("{error:#}"));
            }
            Err(_) => {}
        }
    }

    /// The hook exists only while it is wanted, so other programs never pay for it.
    fn update_keys(&mut self) {
        let options = keys::Options {
            capslock_hangul: self.config.capslock_hangul,
            win_copy_paste: self.config.win_copy_paste,
        };
        let wanted = self.focused && (options.capslock_hangul || options.win_copy_paste);
        if wanted && self.keys.as_ref().is_some_and(|k| k.options == options) {
            return;
        }
        // The old hook must be gone before a new one shares its state.
        self.keys = None;
        if wanted {
            let proxy = self.proxy.clone();
            self.keys = keys::Guard::new(options, move |command| {
                let _ = proxy.send_event(UserEvent::Clipboard(command));
            });
        }
    }

    fn on_clipboard_key(&mut self, command: Clipboard) {
        if matches!(self.overlay, Overlay::None) {
            match command {
                Clipboard::Copy => self.copy_selection(),
                Clipboard::Paste => self.paste(),
            }
        } else if let Some(state) = &mut self.egui_state {
            // Text fields belong to egui.
            let event = match command {
                Clipboard::Copy => Some(egui::Event::Copy),
                Clipboard::Paste => state.clipboard_text().map(egui::Event::Paste),
            };
            state.egui_input_mut().events.extend(event);
        }
        self.redraw();
    }

    // ---- host connection ----

    fn connect(&mut self) {
        self.generation += 1;
        self.client = None;
        self.queue = None;
        self.listed = None;
        self.saved_layout = None;
        self.ready = false;
        self.sessions.clear();
        self.tabs.clear();
        self.pending.clear();
        self.last_connect = Some(Instant::now());

        let (sender, receiver): (SyncSender<HostMsg>, _) = sync_channel(QUEUE);
        self.queue = Some(receiver);
        let (proxy, waking, generation) =
            (self.proxy.clone(), self.waking.clone(), self.generation);
        std::thread::spawn(move || {
            let events = proxy.clone();
            let on_msg = move |msg| {
                // Fails only once this connection has been replaced.
                if sender.send(msg).is_ok() && !waking.swap(true, Ordering::AcqRel) {
                    let _ = events.send_event(UserEvent::Wake);
                }
            };
            let result = std::env::current_exe()
                .context("실행 파일 위치를 찾지 못했습니다.")
                .and_then(|exe| {
                    Client::connect_or_spawn(&exe.with_file_name("tessel-host.exe"), on_msg)
                });
            let _ = proxy.send_event(UserEvent::Connected(generation, result));
        });
    }

    fn send(&mut self, msg: ClientMsg) {
        if let Some(client) = &self.client
            && let Err(error) = client.send(msg)
        {
            self.toast(format!("세션 호스트로 전송하지 못했습니다: {error:#}"));
        }
    }

    /// Handles queued messages; returns true if some are left.
    fn drain(&mut self) -> bool {
        self.waking.store(false, Ordering::Release);
        let start = Instant::now();
        while start.elapsed() < DRAIN_BUDGET {
            let Some(Ok(msg)) = self.queue.as_ref().map(Receiver::try_recv) else {
                return false;
            };
            self.on_host(msg);
        }
        true
    }

    fn on_host(&mut self, msg: HostMsg) {
        match msg {
            HostMsg::Hello { version, .. } => {
                if version != PROTOCOL_VERSION {
                    self.toast("실행 중인 세션 호스트의 버전이 다릅니다.");
                }
            }
            HostMsg::Sessions(list) => {
                if !self.ready {
                    self.listed = Some(list);
                    self.restore();
                }
            }
            HostMsg::Layout { json } => {
                if !self.ready {
                    self.saved_layout = Some(json);
                    self.restore();
                }
            }
            HostMsg::Created { req, info } => self.on_created(req, info),
            HostMsg::Snapshot {
                id,
                seq,
                cols,
                rows,
                data,
            } => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    let scrollback = session.info.spec.scrollback as usize;
                    session.term = Terminal::new(Size { cols, rows }, scrollback);
                    let cursor = self.config.cursor;
                    session.term.set_default_cursor(cursor.shape, cursor.blink);
                    // Old events, such as clipboard writes, must not fire again.
                    for event in session.term.advance(&data) {
                        match event {
                            Event::Title(title) => session.info.title = title,
                            Event::Cwd(cwd) => session.info.cwd = Some(cwd),
                            _ => {}
                        }
                    }
                    session.seq = Some(seq);
                    session.requested = Size { cols, rows };
                }
            }
            HostMsg::Output { id, seq, data } => {
                if self.in_sequence(id, seq) {
                    let events = match self.sessions.get_mut(&id) {
                        Some(session) => session.term.advance(&data),
                        None => return,
                    };
                    for event in events {
                        self.on_term_event(id, event);
                    }
                }
            }
            HostMsg::Resized {
                id,
                seq,
                cols,
                rows,
            } => {
                if self.in_sequence(id, seq)
                    && let Some(session) = self.sessions.get_mut(&id)
                {
                    session.term.resize(Size { cols, rows });
                }
            }
            HostMsg::Exited { id, code } => self.on_exited(id, code),
            HostMsg::Error { req, message, .. } => {
                let failed = req.and_then(|req| self.pending.remove(&req));
                if let Some(Pending::Restore { old }) = failed {
                    self.drop_pane(old);
                }
                self.toast(message);
                if self.ready && self.tabs.is_empty() && self.pending.is_empty() {
                    self.toast("셸을 시작하지 못했습니다. 설정의 프로필을 확인하세요.");
                }
            }
            HostMsg::Disconnected => {
                let repeated = self
                    .last_connect
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
                if repeated {
                    self.client = None;
                    self.toast("세션 호스트와 연결이 계속 끊깁니다. Tessel을 다시 실행해 주세요.");
                } else {
                    self.toast("세션 호스트와 연결이 끊겨 다시 연결합니다.");
                    self.connect();
                }
            }
        }
    }

    /// Checks the stream order; a gap asks the host for a new snapshot.
    fn in_sequence(&mut self, id: SessionId, seq: u64) -> bool {
        let Some(session) = self.sessions.get_mut(&id) else {
            return false;
        };
        match session.seq {
            Some(last) if seq == last + 1 => {
                session.seq = Some(seq);
                true
            }
            Some(last) if seq > last + 1 => {
                session.seq = None;
                self.send(ClientMsg::Attach { id });
                false
            }
            // Already in the snapshot, or the snapshot is still on its way.
            _ => false,
        }
    }

    fn on_term_event(&mut self, id: SessionId, event: Event) {
        match event {
            Event::Title(title) => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.info.title = title;
                }
            }
            Event::Cwd(cwd) => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.info.cwd = Some(cwd);
                }
            }
            Event::ClipboardStore(text) => self.set_clipboard(text),
            Event::Bell => {
                if let (false, Some(window)) = (self.focused, &self.window) {
                    window.request_user_attention(Some(
                        winit::window::UserAttentionType::Informational,
                    ));
                }
            }
            // The host answers terminal queries.
            Event::PtyWrite(_) | Event::BlocksChanged => {}
        }
    }

    fn add_session(&mut self, info: SessionInfo) {
        let size = Size {
            cols: info.spec.cols.max(1),
            rows: info.spec.rows.max(1),
        };
        let id = info.id;
        self.sessions.insert(
            id,
            Session {
                term: Terminal::new(size, info.spec.scrollback as usize),
                seq: None,
                info,
                requested: size,
                exited: false,
                block: None,
                last_frame: None,
                sync_since: None,
            },
        );
        self.send(ClientMsg::Attach { id });
    }

    /// Rebuilds the tabs once both the session list and the layout have arrived.
    fn restore(&mut self) {
        let (Some(list), Some(json)) = (&self.listed, &self.saved_layout) else {
            return;
        };
        let number = self.slot.number;
        let claimed = windows::claimed_by_others(number);
        // The other windows know better what to do with sessions that no file mentions.
        let alone = !windows::others_running(number);
        let mut list = list.clone();
        list.retain(|info| !claimed.contains(&info.id));
        let mut saved = windows::load(number).unwrap_or_default();
        if saved.tabs.is_empty() && alone {
            // Versions with a single window kept the layout in the host.
            let old = json.as_deref().and_then(|j| serde_json::from_str(j).ok());
            saved = old.unwrap_or(saved);
        }
        self.ready = true;
        let (mut tabs, active) = (saved.tabs, saved.active);
        let had_tabs = !tabs.is_empty();

        for tab in &mut tabs {
            for id in tab.tree.sessions() {
                if !list.iter().any(|s| s.id == id) && tab.tree.close(id) == CloseOutcome::LastPane
                {
                    // Nothing in this tab exists any more; filtered out below.
                    break;
                }
            }
            if !tab.tree.contains(tab.focus) {
                tab.focus = tab.tree.sessions()[0];
            }
        }
        tabs.retain(|tab| {
            let known = |id: &SessionId| list.iter().any(|s| s.id == *id);
            tab.tree.sessions().iter().any(known)
        });
        // Sessions missing from the layout still get a tab, so none is ever lost.
        for info in &list {
            if alone && info.alive && !tabs.iter().any(|t| t.tree.contains(info.id)) {
                tabs.push(Tab {
                    tree: PaneTree::new(info.id),
                    focus: info.id,
                    zoomed: false,
                });
            }
        }
        self.tabs = tabs;
        self.active = active.min(self.tabs.len().saturating_sub(1));
        for info in list {
            if !self.tabs.iter().any(|t| t.tree.contains(info.id)) {
                if alone {
                    self.send(ClientMsg::Close { id: info.id });
                }
            } else if info.alive {
                self.add_session(info);
            } else {
                let mut spec = info.spec.clone();
                spec.restore_from = Some(info.id);
                spec.cwd = info.cwd.filter(|c| is_local_dir(c)).or(spec.cwd);
                self.create(spec, Pending::Restore { old: info.id });
            }
        }
        self.layout_dirty = true;
        self.receive_tabs();
        // A window whose sessions are all gone closes again, unless it is the only one.
        if self.tabs.is_empty() && (alone || !had_tabs) {
            self.new_tab(None);
        }
        self.redraw();
    }

    /// Adds tabs that were dropped on this window.
    fn receive_tabs(&mut self) {
        if !self.ready {
            return;
        }
        for Dropped { tab, sessions } in windows::receive_tabs(self.slot.number) {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
            self.layout_dirty = true;
            for info in sessions {
                self.add_session(info);
            }
        }
    }

    /// Moves a tab to the window under the mouse, or to a new one. Its shells keep
    /// running, because they belong to the host.
    fn move_tab_out(&mut self, index: usize) {
        let Some((x, y)) = platform::cursor_position() else {
            return;
        };
        let target = windows::drop_target(x, y).filter(|n| *n != self.slot.number);
        // Alone in its window, a tab can only join another one.
        if index >= self.tabs.len() || target.is_none() && self.tabs.len() < 2 {
            return;
        }
        let tab = self.tabs.remove(index);
        let ids = tab.tree.sessions();
        let infos = |app: &Self| {
            let sessions = ids.iter().filter_map(|id| app.sessions.get(id));
            sessions.map(|s| s.info.clone()).collect()
        };
        let (result, tab) = if let Some(number) = target {
            let sessions = infos(self);
            let dropped = Dropped { tab, sessions };
            (windows::send_tab(number, &dropped), dropped.tab)
        } else {
            let scale = self.scale();
            let placement = self.placement().map(|p| Placement {
                x: x - (120.0 * scale) as i32,
                y: y - (chrome::MAC_BAR / 2.0 * scale) as i32,
                maximized: false,
                ..p
            });
            let mut saved = Saved {
                placement,
                tabs: vec![tab],
                active: 0,
            };
            (windows::open(&saved), saved.tabs.remove(0))
        };
        if let Err(error) = result {
            self.tabs.insert(index, tab);
            self.toast(format!("탭을 옮기지 못했습니다: {error:#}"));
            return;
        }
        for id in ids {
            self.sessions.remove(&id);
            self.send(ClientMsg::Detach { id });
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.layout_dirty = true;
        self.redraw();
    }

    fn new_window(&mut self) {
        let offset = (30.0 * self.scale()) as i32;
        let placement = self
            .placement()
            .filter(|p| !p.maximized)
            .map(|p| Placement {
                x: p.x + offset,
                y: p.y + offset,
                ..p
            });
        let saved = Saved {
            placement,
            ..Saved::default()
        };
        if let Err(error) = windows::open(&saved) {
            self.toast(format!("{error:#}"));
        }
    }

    /// Closes the window and its shells, asking first if a command is running.
    fn quit_all(&mut self, event_loop: &ActiveEventLoop) {
        let is_running = |s: &&Session| {
            let last = s.term.blocks().last().map(|b| b.status);
            !s.exited && last == Some(BlockStatus::Running)
        };
        let running = self.sessions.values().filter(is_running).count();
        if running > 0 {
            self.close_overlay();
            self.overlay = Overlay::Confirm(Confirm::Quit { running });
            self.redraw();
        } else {
            self.close_sessions();
            self.quit(event_loop);
        }
    }

    fn close_sessions(&mut self) {
        for tab in std::mem::take(&mut self.tabs) {
            for id in tab.tree.sessions() {
                self.send(ClientMsg::Close { id });
            }
        }
        self.sessions.clear();
        self.active = 0;
        self.layout_dirty = true;
    }

    fn create(&mut self, spec: SpawnSpec, pending: Pending) {
        let req = self.next_req;
        self.next_req += 1;
        self.pending.insert(req, pending);
        self.send(ClientMsg::Create { req, spec });
    }

    fn on_created(&mut self, req: u64, info: SessionInfo) {
        let id = info.id;
        let Some(pending) = self.pending.remove(&req) else {
            return;
        };
        match pending {
            Pending::Restore { old } => {
                let Some(tab) = self.tabs.iter_mut().find(|t| t.tree.contains(old)) else {
                    self.send(ClientMsg::Close { id });
                    return;
                };
                tab.tree.replace(old, id);
                if tab.focus == old {
                    tab.focus = id;
                }
                // The new session now carries the old output.
                self.send(ClientMsg::Close { id: old });
            }
            Pending::Split { target, axis }
                if self.tabs.iter().any(|t| t.tree.contains(target)) =>
            {
                for tab in &mut self.tabs {
                    if tab.tree.split(target, id, axis) {
                        tab.focus = id;
                        tab.zoomed = false;
                    }
                }
            }
            // The pane to split may have closed in the meantime; use a tab then.
            Pending::Split { .. } | Pending::Tab => {
                self.tabs.push(Tab {
                    tree: PaneTree::new(id),
                    focus: id,
                    zoomed: false,
                });
                self.active = self.tabs.len() - 1;
            }
        }
        self.add_session(info);
        self.layout_dirty = true;
        self.redraw();
    }

    fn on_exited(&mut self, id: SessionId, code: Option<u32>) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        session.exited = true;
        if code == Some(0) {
            self.close_pane(id);
            return;
        }
        let code = code.map_or_else(|| "알 수 없음".into(), |c| (c as i32).to_string());
        let text = format!("\r\n\x1b[0;2m[셸이 종료되었습니다. 코드 {code}. Enter로 닫기]\x1b[0m");
        session.term.advance(text.as_bytes());
        self.redraw();
    }

    // ---- tabs and panes ----

    fn focused_id(&self) -> Option<SessionId> {
        self.tabs.get(self.active).map(|t| t.focus)
    }

    fn focused_session(&mut self) -> Option<&mut Session> {
        let id = self.focused_id()?;
        self.sessions.get_mut(&id)
    }

    fn spec(&self, profile: &Profile) -> SpawnSpec {
        let size = self
            .panes()
            .first()
            .map_or(Size { cols: 80, rows: 24 }, |p| p.size);
        SpawnSpec {
            argv: profile.argv.clone(),
            cwd: profile.cwd.clone(),
            env: profile
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            cols: size.cols,
            rows: size.rows,
            scrollback: self.config.scrollback,
            shell_integration: true,
            restore_from: None,
        }
    }

    fn new_tab(&mut self, profile: Option<&str>) {
        let name = profile.unwrap_or(&self.config.default_profile);
        let Some(profile) = self
            .config
            .profile(name)
            .or(self.config.profiles.first())
            .cloned()
        else {
            self.toast("사용할 수 있는 프로필이 없습니다.");
            return;
        };
        let spec = self.spec(&profile);
        self.create(spec, Pending::Tab);
    }

    /// The focused session's shell, in the directory it is in now.
    fn sibling_spec(&mut self) -> Option<SpawnSpec> {
        let session = self.focused_session()?;
        let mut spec = session.info.spec.clone();
        spec.restore_from = None;
        if let Some(cwd) = session.info.cwd.clone().filter(|c| is_local_dir(c)) {
            spec.cwd = Some(cwd);
        }
        Some(spec)
    }

    fn split(&mut self, axis: Axis) {
        let (Some(target), Some(area)) = (self.focused_id(), self.area()) else {
            return;
        };
        let min = self.min_pane();
        let tab = &mut self.tabs[self.active];
        tab.tree.set_min_size(min.0, min.1);
        if !tab.tree.can_split(target, axis, &area, PANE_GAP) {
            self.toast("창이 너무 작아 더 나눌 수 없습니다.");
            return;
        }
        if let Some(spec) = self.sibling_spec() {
            self.create(spec, Pending::Split { target, axis });
        }
    }

    /// Removes a pane from the layout without touching its shell.
    fn drop_pane(&mut self, id: SessionId) {
        self.sessions.remove(&id);
        let Some(index) = self.tabs.iter().position(|t| t.tree.contains(id)) else {
            return;
        };
        let tab = &mut self.tabs[index];
        match tab.tree.close(id) {
            CloseOutcome::Closed { focus } => {
                if tab.focus == id {
                    tab.focus = focus;
                }
                tab.zoomed = false;
            }
            CloseOutcome::LastPane => {
                self.tabs.remove(index);
                if self.active > index || self.active >= self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
            }
            CloseOutcome::NotFound => {}
        }
        self.layout_dirty = true;
        self.redraw();
    }

    fn close_pane(&mut self, id: SessionId) {
        self.send(ClientMsg::Close { id });
        self.drop_pane(id);
    }

    fn close_tab(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get(index) {
            for id in tab.tree.sessions() {
                self.close_pane(id);
            }
        }
    }

    fn select_tab(&mut self, index: usize) {
        if index < self.tabs.len() && index != self.active {
            self.close_overlay();
            self.preedit = None;
            self.active = index;
            self.layout_dirty = true;
        }
        self.redraw();
    }

    fn move_tab(&mut self, to: Option<usize>) {
        if let Some(to) = to.filter(|to| *to < self.tabs.len()) {
            self.tabs.swap(self.active, to);
            self.active = to;
            self.layout_dirty = true;
        }
    }

    fn scale(&self) -> f32 {
        self.window
            .as_ref()
            .map_or(1.0, |w| w.scale_factor() as f32)
    }

    fn cell(&self) -> (f32, f32) {
        self.gfx
            .as_ref()
            .map_or((8.0, 16.0), |g| g.text.cell_size())
    }

    fn min_pane(&self) -> (u32, u32) {
        let (w, h) = self.cell();
        let gutter = chrome::GUTTER * 2.0 * self.scale();
        ((w * 10.0 + gutter) as u32, (h * 3.0) as u32)
    }

    fn mac(&self) -> bool {
        self.config.appearance == Style::Mac
    }

    /// Whether this window has no system frame and draws its own buttons.
    fn own_frame(&self) -> bool {
        let fullscreen = self
            .window
            .as_ref()
            .is_some_and(|w| w.fullscreen().is_some());
        self.mac() && !self.dropdown && !fullscreen
    }

    /// Height of the bar above the panes in points.
    fn top(&self) -> f32 {
        if !self.mac() {
            return chrome::TAB_BAR;
        }
        chrome::MAC_BAR
    }

    /// The window edge under the mouse, for windows without a system frame.
    fn edge_at(&self) -> Option<ResizeDirection> {
        let window = self.window.as_ref()?;
        if !self.own_frame() || window.is_maximized() || !matches!(self.mouse.drag, Drag::None) {
            return None;
        }
        let size = window.inner_size();
        let slack = 5.0 * self.scale();
        let (x, y) = (self.mouse.x, self.mouse.y);
        let (left, right) = (x < slack, x >= size.width as f32 - slack);
        let (top, bottom) = (y < slack, y >= size.height as f32 - slack);
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, ..) => ResizeDirection::West,
            (_, true, ..) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (_, _, _, true) => ResizeDirection::South,
            _ => return None,
        })
    }

    /// Area below the bars, in physical pixels.
    fn area(&self) -> Option<Rect> {
        let size = self.window.as_ref()?.inner_size();
        let top = (self.top() * self.scale()).round();
        (size.width > 0 && size.height as f32 > top).then_some(Rect {
            x: 0.0,
            y: top,
            w: size.width as f32,
            h: size.height as f32 - top,
        })
    }

    fn panes(&self) -> Vec<Pane> {
        let (Some(area), Some(tab)) = (self.area(), self.tabs.get(self.active)) else {
            return Vec::new();
        };
        let rects = if tab.zoomed {
            vec![(tab.focus, area)]
        } else {
            tab.tree.rects(&area, PANE_GAP)
        };
        let (cell_w, cell_h) = self.cell();
        let gutter = (chrome::GUTTER * self.scale()).round();
        let extra = (self.config.padding * self.scale()).round();
        let pad = (3.0 * self.scale()).round() + extra;
        let side = gutter + extra;
        let head = if self.mac() && rects.len() > 1 {
            (chrome::PANE_TITLE * self.scale()).round()
        } else {
            0.0
        };
        rects
            .into_iter()
            .map(|(id, rect)| {
                let grid = Rect {
                    x: rect.x + side,
                    y: rect.y + head + pad,
                    w: (rect.w - side * 2.0).max(cell_w),
                    h: (rect.h - head - pad * 2.0).max(cell_h),
                };
                let size = Size {
                    cols: (grid.w / cell_w).floor().clamp(1.0, 2000.0) as u16,
                    rows: (grid.h / cell_h).floor().clamp(1.0, 1000.0) as u16,
                };
                Pane {
                    id,
                    rect,
                    grid,
                    size,
                }
            })
            .collect()
    }

    /// Asks the host to resize visible sessions whose pane changed size.
    fn sync_sizes(&mut self, panes: &[Pane]) {
        // Programs redraw at each new size, so wait until the user has settled on one.
        if self.saved_config.is_some() {
            return;
        }
        for pane in panes {
            if let Some(session) = self.sessions.get_mut(&pane.id)
                && session.seq.is_some()
                && !session.exited
                && session.requested != pane.size
            {
                session.requested = pane.size;
                self.send(ClientMsg::Resize {
                    id: pane.id,
                    cols: pane.size.cols,
                    rows: pane.size.rows,
                });
            }
        }
    }

    // ---- commands ----

    fn run(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        let count = self.tabs.len();
        match action {
            Action::NewWindow => self.new_window(),
            Action::Quit => self.quit_all(event_loop),
            Action::NewTab => self.new_tab(None),
            Action::NewTabWithProfile(n) => {
                let index = usize::from(n).saturating_sub(1);
                if let Some(name) = self.config.profiles.get(index).map(|p| p.name.clone()) {
                    self.new_tab(Some(&name));
                }
            }
            Action::ProfileMenu => self.open_palette(true),
            Action::DuplicateTab => {
                if let Some(spec) = self.sibling_spec() {
                    self.create(spec, Pending::Tab);
                }
            }
            Action::CloseTab => self.close_tab(self.active),
            Action::NextTab if count > 0 => self.select_tab((self.active + 1) % count),
            Action::PrevTab if count > 0 => self.select_tab((self.active + count - 1) % count),
            Action::SelectTab(n) => self.select_tab(usize::from(n).saturating_sub(1)),
            Action::LastTab if count > 0 => self.select_tab(count - 1),
            Action::NextTab | Action::PrevTab | Action::LastTab => {}
            Action::MoveTabLeft => self.move_tab(self.active.checked_sub(1)),
            Action::MoveTabRight => self.move_tab(Some(self.active + 1)),
            Action::SplitRight => self.split(Axis::Horizontal),
            Action::SplitDown => self.split(Axis::Vertical),
            Action::ClosePane => {
                if let Some(id) = self.focused_id() {
                    self.close_pane(id);
                }
            }
            Action::FocusLeft => self.focus_pane(Direction::Left),
            Action::FocusRight => self.focus_pane(Direction::Right),
            Action::FocusUp => self.focus_pane(Direction::Up),
            Action::FocusDown => self.focus_pane(Direction::Down),
            Action::NextPane => self.step_pane(1),
            Action::PrevPane => self.step_pane(-1),
            Action::ClearScreen => self.type_bytes(vec![0x0c]),
            Action::Minimize => {
                if let Some(window) = &self.window {
                    window.set_minimized(true);
                }
            }
            Action::ResizeLeft => self.resize_pane(Direction::Left),
            Action::ResizeRight => self.resize_pane(Direction::Right),
            Action::ResizeUp => self.resize_pane(Direction::Up),
            Action::ResizeDown => self.resize_pane(Direction::Down),
            Action::ToggleZoom => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.zoomed = !tab.zoomed && tab.tree.sessions().len() > 1;
                    self.layout_dirty = true;
                }
            }
            Action::Copy | Action::CopyOrPassThrough => self.copy_selection(),
            Action::Paste => self.paste(),
            Action::SelectAll => {
                if let Some(session) = self.focused_session() {
                    session.term.select_all();
                }
            }
            Action::Search => {
                self.close_overlay();
                self.overlay = Overlay::Search {
                    query: String::new(),
                    case_sensitive: false,
                    total: 0,
                    current: None,
                    fresh: true,
                };
            }
            Action::SearchNext => self.search_step(true),
            Action::SearchPrev => self.search_step(false),
            Action::CommandPalette => {
                if matches!(self.overlay, Overlay::Palette { .. }) {
                    self.close_overlay();
                } else {
                    self.open_palette(false);
                }
            }
            Action::FontIncrease => self.set_font_delta(self.font_delta + 1.0),
            Action::FontDecrease => self.set_font_delta(self.font_delta - 1.0),
            Action::FontReset => self.set_font_delta(0.0),
            Action::ScrollLineUp => self.scroll(Scroll::Lines(1)),
            Action::ScrollLineDown => self.scroll(Scroll::Lines(-1)),
            Action::ScrollPageUp => self.scroll(Scroll::PageUp),
            Action::ScrollPageDown => self.scroll(Scroll::PageDown),
            Action::ScrollTop => self.scroll(Scroll::Top),
            Action::ScrollBottom => self.scroll(Scroll::Bottom),
            Action::PrevBlock => self.step_block(false),
            Action::NextBlock => self.step_block(true),
            Action::CopyBlockOutput => self.copy_block(),
            Action::RerunBlock => self.rerun_block(),
            Action::ToggleFold => {
                if let Some(id) = self.target_block()
                    && let Some(session) = self.focused_session()
                {
                    session.term.toggle_fold(id);
                }
            }
            Action::ToggleFullscreen => {
                if let Some(window) = &self.window {
                    let next = match window.fullscreen() {
                        Some(_) => None,
                        None => Some(Fullscreen::Borderless(None)),
                    };
                    window.set_fullscreen(next);
                }
            }
            Action::DetachWindow => self.quit(event_loop),
            Action::CloseAllSessions => {
                let count = self.sessions.values().filter(|s| !s.exited).count();
                self.close_overlay();
                self.overlay = Overlay::Confirm(Confirm::CloseAll { count });
            }
            Action::Settings => {
                let open = matches!(self.overlay, Overlay::Settings(_));
                self.close_overlay();
                if !open {
                    let vars = protocol::vars::load().unwrap_or_else(|error| {
                        self.toast(format!("저장된 환경 변수를 읽지 못했습니다: {error:#}"));
                        Vec::new()
                    });
                    let fonts = self.gfx.as_ref().map(|g| g.text.families());
                    self.overlay =
                        Overlay::Settings(Settings::new(vars, fonts.unwrap_or_default()));
                }
            }
            Action::OpenConfig => {
                let opened = config::config_path().and_then(|path| {
                    std::process::Command::new("notepad.exe")
                        .arg(path)
                        .spawn()
                        .map_err(Into::into)
                });
                if let Err(error) = opened {
                    self.toast(format!("설정 파일을 열지 못했습니다: {error:#}"));
                }
            }
            Action::OpenSftp => {
                let login = self
                    .ssh_login()
                    .and_then(|l| serde_json::to_string(&l).ok());
                let opened = std::env::current_exe().and_then(|exe| {
                    std::process::Command::new(exe.with_file_name("tessel-sftp.exe"))
                        .args(login)
                        .spawn()
                });
                if let Err(error) = opened {
                    self.toast(format!("SFTP를 열지 못했습니다: {error}"));
                }
            }
        }
        self.redraw();
    }

    fn step_pane(&mut self, step: isize) {
        let Some(tab) = self.tabs.get(self.active).filter(|t| !t.zoomed) else {
            return;
        };
        let ids = tab.tree.sessions();
        if let Some(at) = ids.iter().position(|id| *id == tab.focus) {
            let next = (at as isize + step).rem_euclid(ids.len() as isize) as usize;
            self.set_focus(ids[next]);
        }
    }

    fn focus_pane(&mut self, direction: Direction) {
        if let (Some(area), Some(tab)) = (self.area(), self.tabs.get_mut(self.active))
            && !tab.zoomed
            && let Some(id) = tab
                .tree
                .focus_direction(tab.focus, direction, &area, PANE_GAP)
        {
            self.set_focus(id);
        }
    }

    fn set_focus(&mut self, id: SessionId) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.focus != id {
            let old = std::mem::replace(&mut tab.focus, id);
            self.close_overlay();
            self.preedit = None;
            self.layout_dirty = true;
            self.report_focus(old, false);
            self.report_focus(id, true);
        }
        self.redraw();
    }

    fn resize_pane(&mut self, direction: Direction) {
        let (min, step) = (self.min_pane(), self.cell());
        let pixels = match direction {
            Direction::Left | Direction::Right => step.0 * 2.0,
            Direction::Up | Direction::Down => step.1,
        };
        if let (Some(area), Some(tab)) = (self.area(), self.tabs.get_mut(self.active)) {
            tab.tree.set_min_size(min.0, min.1);
            tab.tree
                .resize_split(tab.focus, direction, pixels, &area, PANE_GAP);
            self.layout_dirty = true;
        }
    }

    fn open_palette(&mut self, profiles_only: bool) {
        self.close_overlay();
        let names = self.config.profiles.iter().map(|p| p.name.as_str());
        let mut items = palette::default_items(&self.keymap, names);
        for item in &mut items {
            // Find a profile by its program too, such as `cmd`.
            if let PaletteCommand::Profile(name) = &item.command
                && let Some(program) = self.config.profile(name).and_then(|p| p.argv.first())
                && let Some(stem) = Path::new(program).file_stem()
            {
                item.keywords.push(' ');
                item.keywords.push_str(&stem.to_string_lossy());
            }
        }
        if profiles_only {
            items.retain(|i| matches!(i.command, PaletteCommand::Profile(_)));
        } else {
            for tab in &self.tabs {
                items.push(PaletteItem {
                    command: PaletteCommand::Session(tab.focus),
                    label: format!("탭으로 이동: {}", self.tab_title(tab)),
                    keywords: Default::default(),
                    shortcut: None,
                });
            }
        }
        self.overlay = Overlay::Palette {
            query: String::new(),
            selected: 0,
            items,
            fresh: true,
        };
    }

    fn close_overlay(&mut self) {
        if matches!(self.overlay, Overlay::Search { .. })
            && let Some(session) = self.focused_session()
        {
            session.term.search("", false);
        }
        self.overlay = Overlay::None;
        self.overlay_rect = None;
        // Changes that were not finished do not count.
        if let Some(saved) = self.saved_config.take() {
            self.apply_config(saved);
        }
        self.egui.memory_mut(|m| m.stop_text_input());
        self.redraw();
    }

    fn update_search(&mut self) {
        let Overlay::Search {
            query,
            case_sensitive,
            ..
        } = &self.overlay
        else {
            return;
        };
        let (query, case) = (query.clone(), *case_sensitive);
        let Some(session) = self.focused_session() else {
            return;
        };
        let found = session.term.search(&query, case);
        if let Overlay::Search { total, current, .. } = &mut self.overlay {
            *total = found;
            // The search activates the match nearest the bottom, the last one.
            *current = found.checked_sub(1);
        }
    }

    fn search_step(&mut self, forward: bool) {
        if !matches!(self.overlay, Overlay::Search { .. }) {
            return;
        }
        let index = self
            .focused_session()
            .and_then(|s| s.term.search_step(forward));
        if let Overlay::Search { current, .. } = &mut self.overlay {
            *current = index;
        }
        self.redraw();
    }

    fn font(&self) -> FontConfig {
        let mut font = self.config.font.clone();
        font.size_pt = (font.size_pt + self.font_delta).clamp(6.0, 72.0);
        font
    }

    fn set_font_delta(&mut self, delta: f32) {
        let base = self.config.font.size_pt;
        self.font_delta = (base + delta).clamp(6.0, 72.0) - base;
        self.apply_font();
    }

    fn apply_font(&mut self) {
        let (font, scale) = (self.font(), self.scale());
        if let Some(gfx) = &mut self.gfx {
            gfx.text.set_font(&font, scale);
        }
        self.redraw();
    }

    fn scroll(&mut self, scroll: Scroll) {
        if let Some(session) = self.focused_session() {
            session.term.scroll(scroll);
        }
        self.redraw();
    }

    fn step_block(&mut self, forward: bool) {
        let Some(session) = self.focused_session() else {
            return;
        };
        let ids: Vec<u64> = session.term.blocks().iter().map(|b| b.id).collect();
        let current = session
            .block
            .and_then(|id| ids.iter().position(|b| *b == id));
        let next = match (current, forward) {
            (Some(i), true) => i + 1,
            (Some(i), false) => i.saturating_sub(1),
            // The last block is usually the empty prompt, so start above it.
            (None, false) => ids.len().saturating_sub(2),
            (None, true) => return,
        };
        match ids.get(next) {
            Some(id) => {
                session.block = Some(*id);
                session.term.scroll_to_block(*id);
            }
            None => {
                session.block = None;
                session.term.scroll(Scroll::Bottom);
            }
        }
    }

    /// The picked block, or the most recent finished one.
    fn target_block(&mut self) -> Option<u64> {
        let session = self.focused_session()?;
        let blocks = session.term.blocks();
        let picked = session
            .block
            .filter(|id| blocks.iter().any(|b| b.id == *id));
        let target = picked.or_else(|| {
            let done = |b: &&term_core::Block| matches!(b.status, BlockStatus::Finished(_));
            blocks.iter().rev().find(done).map(|b| b.id)
        });
        if target.is_none() {
            self.toast("명령 블록이 없습니다. 셸 통합이 되는 프로필에서 사용할 수 있습니다.");
        }
        target
    }

    /// The server that the focused pane is logged in to, or was last.
    fn ssh_login(&mut self) -> Option<ssh::Login> {
        let session = self.focused_session()?;
        let argv = &session.info.spec.argv;
        session.term.blocks().iter().rev().find_map(|block| {
            let line = block.command.as_deref()?;
            let mut login = ssh::login(line, argv, block.cwd.as_deref())?;
            login.connect &= block.status == BlockStatus::Running;
            Some(login)
        })
    }

    fn copy_block(&mut self) {
        if let Some(id) = self.target_block()
            && let Some(text) = self.focused_session().and_then(|s| s.term.block_output(id))
        {
            self.set_clipboard(text);
            self.toast("명령 출력을 복사했습니다.");
        }
    }

    /// Puts the command at the prompt; the user presses Enter to run it.
    fn rerun_block(&mut self) {
        let Some(id) = self.target_block() else {
            return;
        };
        let Some(session) = self.focused_session() else {
            return;
        };
        let blocks = session.term.blocks();
        let idle = blocks
            .last()
            .is_some_and(|b| b.status == BlockStatus::Prompt);
        let command = blocks
            .into_iter()
            .find(|b| b.id == id)
            .and_then(|b| b.command);
        match command {
            _ if !idle => self.toast("실행 중인 명령이 끝난 뒤에 다시 시도하세요."),
            None => self.toast("이 블록의 명령을 알 수 없습니다."),
            Some(command) => {
                let bytes = input::encode_paste(command.trim_end(), &session.term.modes());
                self.type_bytes(bytes);
            }
        }
    }

    fn set_clipboard(&mut self, text: String) {
        if let Some(state) = &mut self.egui_state {
            state.set_clipboard_text(text);
        }
    }

    fn copy_selection(&mut self) {
        let text = self.selection();
        if let Some(text) = text {
            self.set_clipboard(text);
            if let Some(session) = self.focused_session() {
                session.term.selection_clear();
            }
        }
    }

    fn selection(&mut self) -> Option<String> {
        self.focused_session()?
            .term
            .selection_text()
            .filter(|t| !t.is_empty())
    }

    fn paste(&mut self) {
        let text = self.egui_state.as_mut().and_then(|s| s.clipboard_text());
        let (Some(text), Some(session)) = (text, self.focused_id()) else {
            return;
        };
        if input::paste_needs_confirm(&text) {
            self.close_overlay();
            self.overlay = Overlay::Confirm(Confirm::Paste { session, text });
            self.redraw();
        } else {
            self.paste_text(session, &text);
        }
    }

    fn paste_text(&mut self, id: SessionId, text: &str) {
        if let Some(session) = self.sessions.get_mut(&id) {
            session.term.scroll(Scroll::Bottom);
            let data = input::encode_paste(text, &session.term.modes());
            self.send(ClientMsg::Input { id, data });
        }
    }

    /// Sends bytes the user typed to the focused shell.
    fn type_bytes(&mut self, data: Vec<u8>) {
        let Some(id) = self.focused_id() else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        if session.exited {
            if data == b"\r" {
                self.close_pane(id);
            }
            return;
        }
        session.block = None;
        session.term.selection_clear();
        session.term.scroll(Scroll::Bottom);
        self.send(ClientMsg::Input { id, data });
        self.last_input = Instant::now();
        self.mouse.active = false;
        self.redraw();
    }

    fn report_focus(&mut self, id: SessionId, focused: bool) {
        if let Some(session) = self.sessions.get(&id)
            && let Some(data) = input::encode_focus(focused, &session.term.modes())
        {
            self.send(ClientMsg::Input { id, data });
        }
    }

    fn on_command(&mut self, command: Command, event_loop: &ActiveEventLoop) {
        match command {
            Command::Run(action) => self.run(action, event_loop),
            Command::Palette(command) => {
                self.close_overlay();
                match command {
                    PaletteCommand::Action(action) => self.run(action, event_loop),
                    PaletteCommand::Profile(name) => self.new_tab(Some(&name)),
                    PaletteCommand::Session(id) => {
                        if let Some(i) = self.tabs.iter().position(|t| t.tree.contains(id)) {
                            self.select_tab(i);
                        }
                    }
                }
            }
            Command::SelectTab(index) => self.select_tab(index),
            Command::CloseTab(index) => self.close_tab(index),
            Command::MoveTab(from, to) => {
                if from.max(to) < self.tabs.len() {
                    let tab = self.tabs.remove(from);
                    self.tabs.insert(to, tab);
                    self.active = to;
                    self.layout_dirty = true;
                }
            }
            Command::DropTab(index) => self.move_tab_out(index),
            Command::Preview(config) => {
                let old = self.apply_config(*config);
                self.saved_config.get_or_insert(old);
            }
            Command::Set(edits) => {
                let saved = self.saved_config.take();
                match config::update(&edits) {
                    Ok(config) => _ = self.apply_config(config),
                    Err(error) => {
                        if let Some(saved) = saved {
                            self.apply_config(saved);
                        }
                        self.toast(format!("설정을 바꾸지 못했습니다: {error:#}"));
                    }
                }
            }
            Command::LoadFont(name) => self.load_sample(&name),
            Command::SaveVars(vars) => match protocol::vars::save(&vars) {
                Ok(()) => self.toast("환경 변수를 저장했습니다. 새로 여는 탭부터 적용됩니다."),
                Err(error) => self.toast(format!("환경 변수를 저장하지 못했습니다: {error:#}")),
            },
            Command::ClosePane(id) => self.close_pane(id),
            Command::Block(id, block, action) if self.edge_at().is_none() => {
                self.set_focus(id);
                self.on_block(id, block, action);
            }
            Command::Block(..) => {}
            Command::CloseWindow => self.close_window(event_loop),
            Command::DragWindow => {
                if let Some(window) = &self.window
                    && self.edge_at().is_none()
                {
                    let _ = window.drag_window();
                }
            }
            Command::Maximize => {
                if let Some(window) = &self.window {
                    window.set_maximized(!window.is_maximized());
                }
            }
            Command::SearchChanged => self.update_search(),
            Command::SearchStep(forward) => self.search_step(forward),
            Command::CloseOverlay => self.close_overlay(),
            Command::Confirmed => {
                let overlay = std::mem::replace(&mut self.overlay, Overlay::None);
                self.close_overlay();
                match overlay {
                    Overlay::Confirm(Confirm::Paste { session, text }) => {
                        self.paste_text(session, &text);
                    }
                    Overlay::Confirm(Confirm::CloseAll { .. }) => {
                        self.close_sessions();
                    }
                    Overlay::Confirm(Confirm::Quit { .. }) => {
                        self.close_sessions();
                        self.quit(event_loop);
                    }
                    _ => {}
                }
            }
        }
        self.redraw();
    }

    fn on_block(&mut self, id: SessionId, block: u64, action: BlockAction) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        match action {
            BlockAction::Jump => {
                session.block = Some(block);
                session.term.scroll_to_block(block);
            }
            BlockAction::Fold => {
                session.term.toggle_fold(block);
            }
            BlockAction::Copy | BlockAction::Rerun => {
                // These act on the picked block; keep the pick itself as it was.
                let picked = session.block.replace(block);
                if matches!(action, BlockAction::Copy) {
                    self.copy_block();
                } else {
                    self.rerun_block();
                }
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.block = picked;
                }
            }
        }
    }

    fn on_config(&mut self, result: Result<Config>) {
        let config = match result {
            Ok(config) => config,
            Err(error) => {
                self.toast(format!("설정 오류로 이전 설정을 유지합니다.\n{error:#}"));
                return;
            }
        };
        if let Some(saved) = &mut self.saved_config {
            *saved = config;
        } else {
            self.apply_config(config);
        }
    }

    /// Puts settings into effect and returns the previous ones.
    fn apply_config(&mut self, config: Config) -> Config {
        let old = std::mem::replace(&mut self.config, config);
        for warning in self.config.warnings.clone() {
            if !old.warnings.contains(&warning) {
                self.toast(warning);
            }
        }
        if old.font.size_pt != self.config.font.size_pt {
            self.font_delta = 0.0;
        }
        for session in self.sessions.values_mut() {
            let cursor = self.config.cursor;
            session.term.set_default_cursor(cursor.shape, cursor.blink);
        }
        let opaque = self.gfx.as_ref().is_some_and(|g| g.transparent.is_none());
        self.reopen = opaque && self.config.opacity < 1.0;
        let (keymap, problems) = Keymap::new(self.config.shortcuts, &self.config.keys);
        self.keymap = keymap;
        for problem in problems {
            self.toast(problem);
        }
        self.theme = self.config.theme();
        self.apply_theme();
        self.apply_font();
        if old.appearance != self.config.appearance && !self.dropdown {
            self.apply_frame();
        }
        if old.hotkey != self.config.hotkey {
            self.register_hotkey(true);
        }
        self.update_keys();
        if old.persist_output != self.config.persist_output {
            let enabled = self.config.persist_output;
            self.send(ClientMsg::SetPersistOutput { enabled });
        }
        old
    }

    /// Lets the settings show a line in one of the installed fonts.
    fn load_sample(&mut self, family: &str) {
        let file = self.gfx.as_ref().and_then(|g| g.text.font_file(family));
        let name = settings::sample_name(family);
        let mut fonts = vec![egui::epaint::text::InsertFontFamily {
            family: egui::FontFamily::Name(name.clone().into()),
            priority: egui::epaint::text::FontPriority::Highest,
        }];
        let data = match file.filter(|(data, _)| settings::can_sample(data)) {
            Some((data, index)) => egui::FontData {
                index,
                ..egui::FontData::from_owned(data)
            },
            // Without a sample of its own, it is shown like the rest of the window.
            None => {
                fonts.truncate(1);
                match self.gfx.as_ref().and_then(|g| g.text.font_file("Segoe UI")) {
                    Some((data, index)) => egui::FontData {
                        index,
                        ..egui::FontData::from_owned(data)
                    },
                    None => return,
                }
            }
        };
        self.egui
            .add_font(egui::epaint::text::FontInsert::new(&name, data, fonts));
    }

    fn apply_theme(&self) {
        chrome::apply_theme(&self.egui, &self.theme);
        if let Some(window) = &self.window {
            look::apply_title_bar(window, &self.theme);
        }
    }

    // ---- window ----

    /// Uses the system frame, or none when the window draws its own title bar.
    fn apply_frame(&self) {
        if let Some(window) = &self.window {
            window.set_undecorated_shadow(self.mac());
            window.set_corner_preference(if self.mac() {
                CornerPreference::Round
            } else {
                CornerPreference::Default
            });
            window.set_decorations(!self.mac());
        }
    }

    /// The close button.
    fn close_window(&mut self, event_loop: &ActiveEventLoop) {
        match self.config.close_button {
            CloseButton::Background if !self.tabs.is_empty() => {
                self.layout_dirty = true;
                self.save_layout();
                self.set_visible(false);
            }
            _ => self.quit_all(event_loop),
        }
    }

    fn open_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let mut attributes = Window::default_attributes()
            .with_title("Tessel")
            .with_visible(false)
            .with_window_icon(icon(32))
            .with_taskbar_icon(icon(256))
            .with_decorations(!self.mac())
            .with_no_redirection_bitmap(self.config.opacity < 1.0)
            .with_min_inner_size(PhysicalSize::new(320, 200));
        let number = self.slot.number;
        let own = windows::load(number).and_then(|saved| saved.placement);
        let last = || load_placement().filter(|_| !windows::others_running(number));
        let placement = own.or_else(last).filter(|p| {
            // Ignore a position on a monitor that is no longer connected.
            event_loop.available_monitors().any(|m| {
                let (pos, size) = (m.position(), m.size());
                let (x, y) = (p.x + p.width as i32 / 2, p.y + 16);
                (pos.x..pos.x + size.width as i32).contains(&x)
                    && (pos.y..pos.y + size.height as i32).contains(&y)
            })
        });
        attributes = match placement {
            Some(p) => attributes
                .with_position(PhysicalPosition::new(p.x, p.y))
                .with_inner_size(PhysicalSize::new(p.width, p.height))
                .with_maximized(p.maximized),
            None => attributes.with_inner_size(winit::dpi::LogicalSize::new(1100.0, 700.0)),
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        self.window = Some(window.clone());
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            self.slot.label(handle.hwnd.get() as _);
        }
        self.apply_frame();
        let gfx = Gfx::new(window.clone(), &self.font(), self.config.opacity < 1.0)?;
        if gfx.transparent == Some(false) {
            self.toast("이 그래픽 장치에서는 투명한 배경을 쓸 수 없습니다.");
        }
        self.new_egui(&window, gfx.max_texture_side());
        self.gfx = Some(gfx);
        self.apply_theme();
        window.set_visible(true);
        window.focus_window();
        self.redraw();
        Ok(())
    }

    /// Replaces the window by one that can have a transparent background, in the same place.
    fn reopen_window(&mut self, event_loop: &ActiveEventLoop) {
        self.layout_dirty = true;
        self.save_layout();
        self.dropdown = false;
        self.saved_placement = None;
        self.gfx = None;
        self.egui_state = None;
        let old = self.window.take();
        if let Err(error) = self.open_window(event_loop) {
            // The shells keep running in the host, so exiting loses nothing.
            platform::error_box(&format!("창을 다시 열지 못했습니다.\n\n{error:#}"));
            event_loop.exit();
        }
        drop(old);
    }

    /// Opacity of the background, as far as the window can do it.
    fn opacity(&self) -> f32 {
        let able = self
            .gfx
            .as_ref()
            .is_some_and(|g| g.transparent == Some(true));
        if able { self.config.opacity } else { 1.0 }
    }

    /// egui uploads each texture once, so a new GPU device needs a new context.
    fn new_egui(&mut self, window: &Window, max_texture_side: usize) {
        self.egui = egui::Context::default();
        self.egui.options_mut(|o| o.zoom_with_keyboard = false);
        chrome::install_fonts(&self.egui);
        self.egui_state = Some(egui_winit::State::new(
            self.egui.clone(),
            egui::ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            Some(max_texture_side),
        ));
    }

    fn rebuild_gpu(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let transparent = self.gfx.take().is_some_and(|g| g.transparent.is_some());
        match Gfx::new(window.clone(), &self.font(), transparent) {
            Ok(gfx) => {
                self.new_egui(&window, gfx.max_texture_side());
                self.gfx = Some(gfx);
                self.apply_theme();
                self.redraw();
            }
            Err(error) => {
                // The shells keep running in the host, so exiting loses nothing.
                platform::error_box(&format!(
                    "그래픽 장치를 복구하지 못했습니다. 셸은 계속 실행 중이며, \
                     Tessel을 다시 열면 이어집니다.\n\n{error:#}"
                ));
                event_loop.exit();
            }
        }
    }

    fn placement(&self) -> Option<Placement> {
        let window = self.window.as_ref()?;
        if self.dropdown || window.fullscreen().is_some() || window.is_minimized() == Some(true) {
            return self.saved_placement;
        }
        let (position, size) = (window.outer_position().ok()?, window.inner_size());
        Some(Placement {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
            maximized: window.is_maximized(),
        })
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.slot.set_hidden(!visible);
        if let Some(window) = self.window.clone() {
            window.set_visible(visible);
            if visible {
                window.set_minimized(false);
                window.focus_window();
                window.request_redraw();
            }
        }
    }

    /// Shows the window as a panel dropped from the top of the current monitor.
    fn toggle_dropdown(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.visible && self.focused {
            self.set_visible(false);
            return;
        }
        if !self.dropdown {
            self.saved_placement = self.placement();
            self.dropdown = true;
            window.set_fullscreen(None);
            window.set_maximized(false);
            window.set_decorations(false);
            window.set_skip_taskbar(true);
            window.set_window_level(WindowLevel::AlwaysOnTop);
        }
        let cursor = platform::cursor_position();
        let monitor = window
            .available_monitors()
            .find(|m| {
                let (pos, size) = (m.position(), m.size());
                cursor.is_some_and(|(x, y)| {
                    (pos.x..pos.x + size.width as i32).contains(&x)
                        && (pos.y..pos.y + size.height as i32).contains(&y)
                })
            })
            .or_else(|| window.current_monitor());
        if let Some(monitor) = monitor {
            let size = monitor.size();
            // Move first: changing monitor can change the scale and thus the size.
            window.set_outer_position(monitor.position());
            let _ = window.request_inner_size(PhysicalSize::new(size.width, size.height / 2));
        }
        self.set_visible(true);
    }

    fn show_normal(&mut self) {
        if let Some(window) = self.window.clone()
            && std::mem::take(&mut self.dropdown)
        {
            window.set_window_level(WindowLevel::Normal);
            window.set_skip_taskbar(false);
            self.apply_frame();
            if let Some(p) = self.saved_placement.take() {
                window.set_outer_position(PhysicalPosition::new(p.x, p.y));
                let _ = window.request_inner_size(PhysicalSize::new(p.width, p.height));
                window.set_maximized(p.maximized);
            }
        }
        self.set_visible(true);
    }

    fn save_layout(&mut self) {
        if !std::mem::take(&mut self.layout_dirty) || !self.ready {
            return;
        }
        let saved = Saved {
            placement: self.placement(),
            tabs: std::mem::take(&mut self.tabs),
            active: self.active,
        };
        let result = windows::save(self.slot.number, &saved);
        self.tabs = saved.tabs;
        if let Err(error) = result {
            self.toast(format!("창 정보를 저장하지 못했습니다: {error:#}"));
        }
    }

    /// Ends the UI only; the shells keep running in the host and the window comes back
    /// with the next start. Without any tab left it is gone for good.
    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        if self.ready && self.tabs.is_empty() {
            self.layout_dirty = false;
            windows::remove(self.slot.number);
        } else {
            self.layout_dirty = true;
            self.save_layout();
        }
        if let Some(placement) = self.placement() {
            save_placement(placement);
        }
        if let Some(window) = &self.window {
            window.set_visible(false);
        }
        event_loop.exit();
    }

    // ---- painting ----

    fn tab_title(&self, tab: &Tab) -> String {
        self.session_title(tab.focus)
    }

    fn session_title(&self, id: SessionId) -> String {
        let Some(session) = self.sessions.get(&id) else {
            return "…".into();
        };
        let info = &session.info;
        // conhost reports the program path as the title until a shell sets one.
        let title = info.title.trim();
        if !title.is_empty() && !title.to_ascii_lowercase().ends_with(".exe") {
            return title.to_owned();
        }
        let folder = info
            .cwd
            .as_deref()
            .and_then(|c| Path::new(c).file_name().map(|n| n.to_string_lossy()));
        if let Some(folder) = folder {
            return folder.into_owned();
        }
        info.spec
            .argv
            .first()
            .and_then(|p| Path::new(p).file_stem())
            .map_or_else(|| "PowerShell".into(), |n| n.to_string_lossy().into_owned())
    }

    fn paint(&mut self, event_loop: &ActiveEventLoop) {
        let more = self.drain();
        if self.ready && self.tabs.is_empty() && self.pending.is_empty() && self.toasts.is_empty() {
            self.quit(event_loop);
            return;
        }
        let panes = self.panes();
        self.sync_sizes(&panes);
        self.toasts.retain(|(_, at)| at.elapsed() < TOAST);

        let composing = self.preedit.as_ref().and(self.focused_id());
        let frames: Vec<(&Pane, Rc<Frame>)> = panes
            .iter()
            .filter_map(|pane| {
                let session = self.sessions.get_mut(&pane.id)?;
                let mut frame = session.frame();
                // Programs that hide the cursor still need the text being composed
                // to appear where it will be typed.
                if composing == Some(pane.id)
                    && frame.cursor.is_none()
                    && let Some(pos) = session.term.cursor_position()
                {
                    Rc::make_mut(&mut frame).cursor = Some(Cursor {
                        pos,
                        shape: CursorShape::Beam,
                        blinking: false,
                    });
                }
                Some((pane, frame))
            })
            .collect();
        let focus = self.focused_id();
        let typing = matches!(self.overlay, Overlay::None);
        let (window, Some(state)) = (self.window.clone(), self.egui_state.as_mut()) else {
            return;
        };
        let Some(window) = window else {
            return;
        };
        let raw = state.take_egui_input(&window);

        let cell = self.cell();
        let edge = self.edge_at().filter(|_| self.egui.dragged_id().is_none());
        let own_frame = self.own_frame();
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                TabView {
                id: tab.tree.sessions()[0],
                title: self.tab_title(tab),
                shortcut: u8::try_from(index + 1)
                    .ok()
                    .filter(|n| *n <= 8)
                    .and_then(|n| self.keymap.shortcut(Action::SelectTab(n))),
                badge: (index != self.active)
                    .then(|| self.sessions.get(&tab.focus))
                    .flatten()
                    .and_then(|s| {
                        let blocks = s.term.blocks();
                        let last = blocks.last()?;
                        if last.status == BlockStatus::Running {
                            return Some(last.status);
                        }
                        let failed = |b: &&term_core::Block| {
                            matches!(b.status, BlockStatus::Finished(Some(c)) if c != 0)
                        };
                        let done = blocks
                            .iter()
                            .rev()
                            .find(|b| matches!(b.status, BlockStatus::Finished(_)));
                        done.filter(failed).map(|b| b.status)
                    }),
            }
            })
            .collect();
        let view = View {
            theme: &self.theme,
            config: &self.config,
            style: self.config.appearance,
            own_frame,
            window_focused: self.focused,
            hover: self.mouse.active && typing && matches!(self.mouse.drag, Drag::None),
            top: self.top(),
            tabs,
            active: self.active,
            panes: frames
                .iter()
                .map(|(pane, frame)| {
                    let session = self.sessions.get(&pane.id);
                    let timeline = session.map_or_else(Vec::new, |s| s.term.timeline());
                    PaneChrome {
                        id: pane.id,
                        title: self.session_title(pane.id),
                        rect: copy_rect(&pane.rect),
                        grid: copy_rect(&pane.grid),
                        frame,
                        focused: Some(pane.id) == focus,
                        selected_block: session.and_then(|s| s.block),
                        notes: block_notes(&timeline, frame),
                        timeline,
                    }
                })
                .collect(),
            cell,
            toasts: self.toasts.iter().map(|(t, _)| t.clone()).collect(),
            connecting: !self.ready,
            transparency: self.gfx.as_ref().and_then(|g| g.transparent),
        };

        let blinking = frames.iter().any(|(pane, frame)| {
            Some(pane.id) == focus && frame.cursor.is_some_and(|c| c.blinking)
        }) && self.focused
            && typing;
        let since = self.last_input.elapsed();
        let cursor_on = !blinking
            || since >= BLINK_LIMIT
            || (since.as_millis() / BLINK.as_millis()).is_multiple_of(2);

        let ppp = window.scale_factor() as f32;
        // Where the IME shows its candidates while typing into a shell.
        let ime_rect =
            frames
                .iter()
                .find(|(pane, _)| Some(pane.id) == focus)
                .map(|(pane, frame)| {
                    let hidden = || self.sessions.get(&pane.id)?.term.cursor_position();
                    let at = frame.cursor.map(|c| c.pos).or_else(hidden);
                    let pos = at.map_or((0, 0), |p| (p.col, p.row));
                    egui::Rect::from_min_size(
                        egui::pos2(
                            (pane.grid.x + f32::from(pos.0) * cell.0) / ppp,
                            (pane.grid.y + f32::from(pos.1) * cell.1) / ppp,
                        ),
                        egui::vec2(cell.0 / ppp, cell.1 / ppp),
                    )
                });

        let overlay = &mut self.overlay;
        let mut chrome_out = chrome::Output::default();
        let context = self.egui.clone();
        let full = context.run_ui(raw, |ui| {
            let out = chrome::show(ui, &view, overlay);
            chrome_out.commands.extend(out.commands);
            chrome_out.overlay_rect = out.overlay_rect;
            chrome_out.controls = out.controls;
            if let Some(edge) = edge {
                ui.ctx().set_cursor_icon(match CursorIcon::from(edge) {
                    CursorIcon::EwResize => egui::CursorIcon::ResizeHorizontal,
                    CursorIcon::NsResize => egui::CursorIcon::ResizeVertical,
                    CursorIcon::NwseResize => egui::CursorIcon::ResizeNwSe,
                    _ => egui::CursorIcon::ResizeNeSw,
                });
            }
            if typing && let Some(rect) = ime_rect {
                ui.ctx().output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        rect,
                        cursor_rect: rect,
                        purpose: egui::IMEPurpose::Terminal,
                        should_interrupt_composition: false,
                    });
                });
            }
        });
        drop(view);

        let opacity = self.opacity();
        let views: Vec<PaneView<'_>> = frames
            .iter()
            .map(|(pane, frame)| {
                let focused = Some(pane.id) == focus && self.focused && typing;
                PaneView {
                    rect: copy_rect(&pane.grid),
                    frame,
                    theme: &self.theme,
                    focused,
                    cursor_on: cursor_on || !focused,
                    transparent: opacity < 1.0,
                    preedit: self.preedit.as_deref().filter(|p| focused && !p.is_empty()),
                }
            })
            .collect();
        let primitives = context.tessellate(full.shapes, full.pixels_per_point);
        let mut textures = full.textures_delta;
        let painted = self.gfx.as_mut().map_or(Painted::Hidden, |gfx| {
            gfx.paint(
                (self.theme.bg, opacity),
                &views,
                &primitives,
                &mut textures,
                full.pixels_per_point,
            )
        });
        drop(views);
        self.overlay_rect = chrome_out.overlay_rect;
        self.controls = std::mem::take(&mut chrome_out.controls);
        if let Some(state) = &mut self.egui_state {
            state.handle_platform_output(&window, full.platform_output);
        }

        let delay = full
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        let mut next = Instant::now().checked_add(delay);
        let mut soon = |at: Instant| next = Some(next.map_or(at, |n| n.min(at)));
        if blinking && since < BLINK_LIMIT {
            let elapsed = (since.as_millis() / BLINK.as_millis()) as u32 + 1;
            soon(self.last_input + BLINK * elapsed);
        }
        if let Some((_, at)) = self.toasts.first() {
            soon(*at + TOAST);
        }
        for (pane, _) in &frames {
            if let Some(since) = self.sessions.get(&pane.id).and_then(|s| s.sync_since)
                && since.elapsed() < SYNC_LIMIT
            {
                soon(since + SYNC_LIMIT);
            }
        }
        self.repaint_at = next;

        for command in chrome_out.commands {
            self.on_command(command, event_loop);
        }
        match painted {
            Painted::DeviceLost => self.rebuild_gpu(event_loop),
            Painted::Retry => self.redraw(),
            Painted::Done if more => self.redraw(),
            _ => {}
        }
    }

    // ---- input ----

    fn on_key(&mut self, event: &winit::event::KeyEvent, event_loop: &ActiveEventLoop) {
        let key = KeyInput::from(event);
        if !key.pressed {
            return;
        }
        if let Some(action) = self.keymap.lookup_input(&key, self.mods) {
            let ours = !action.needs_selection() || self.selection().is_some();
            if ours {
                self.run(action, event_loop);
                return;
            }
        }
        // The IME consumed this key and reports its text separately.
        if key.logical == Key::Named(NamedKey::Process) {
            return;
        }
        let modes = match self.focused_session() {
            Some(session) => session.term.modes(),
            None => return,
        };
        let bytes = input::shift_enter(&key, self.mods, self.config.shift_enter)
            .or_else(|| input::encode_key(&key, self.mods, &modes));
        if let Some(bytes) = bytes {
            self.type_bytes(bytes);
        }
    }

    /// Shortcuts that keep working while an overlay has the keyboard.
    fn overlay_action(&self, event: &winit::event::KeyEvent) -> Option<Action> {
        let key = KeyInput::from(event);
        let action = self.keymap.lookup_input(&key, self.mods)?;
        let allowed = matches!(
            action,
            Action::CommandPalette
                | Action::Settings
                | Action::Search
                | Action::SearchNext
                | Action::SearchPrev
        );
        (key.pressed && allowed).then_some(action)
    }

    /// The pane at a point, its grid cell, and whether the right half is hit.
    fn hit(&self, x: f32, y: f32) -> Option<(SessionId, ViewPoint, bool, bool)> {
        let pane = self.panes().into_iter().find(|p| contains(&p.rect, x, y))?;
        let (at, right) = self.cell_at(&pane, x, y);
        Some((pane.id, at, right, x < pane.grid.x))
    }

    fn cell_at(&self, pane: &Pane, x: f32, y: f32) -> (ViewPoint, bool) {
        let (cell_w, cell_h) = self.cell();
        let col = ((x - pane.grid.x) / cell_w).max(0.0);
        let row = ((y - pane.grid.y) / cell_h).max(0.0);
        let last = pane.size.cols - 1;
        let at = ViewPoint {
            col: (col as u16).min(last),
            row: (row as u16).min(pane.size.rows - 1),
        };
        (at, col.fract() >= 0.5 || col as u16 > last)
    }

    fn over_control(&self) -> bool {
        let point = egui::pos2(self.mouse.x, self.mouse.y) / self.scale();
        self.controls.iter().any(|r| r.contains(point))
    }

    fn over_overlay(&self) -> bool {
        let point = egui::pos2(self.mouse.x, self.mouse.y) / self.scale();
        matches!(self.overlay, Overlay::Confirm(_) | Overlay::Settings(_))
            || self.overlay_rect.is_some_and(|r| r.contains(point))
    }

    fn divider_at(&self) -> Option<(DividerId, Axis)> {
        let (area, tab) = (self.area()?, self.tabs.get(self.active)?);
        if tab.zoomed {
            return None;
        }
        let slack = 3.0 * self.scale();
        tab.tree
            .dividers(&area, PANE_GAP)
            .into_iter()
            .find(|d| {
                let r = Rect {
                    x: d.rect.x - slack,
                    y: d.rect.y - slack,
                    w: d.rect.w + slack * 2.0,
                    h: d.rect.h + slack * 2.0,
                };
                contains(&r, self.mouse.x, self.mouse.y)
            })
            .map(|d| (d.id, d.axis))
    }

    fn report_mouse(&mut self, id: SessionId, event: MouseInput, at: ViewPoint) {
        if let Some(session) = self.sessions.get(&id)
            && let Some(data) = input::encode_mouse(event, at, self.mods, &session.term.modes())
        {
            self.send(ClientMsg::Input { id, data });
        }
    }

    fn on_press(&mut self, button: MouseButton) {
        if button == MouseButton::Left
            && let Some((id, axis)) = self.divider_at()
        {
            self.mouse.drag = Drag::Divider(id, axis);
            return;
        }
        let Some((id, at, right, gutter)) = self.hit(self.mouse.x, self.mouse.y) else {
            return;
        };
        self.set_focus(id);
        self.last_input = Instant::now();
        if self.over_control() {
            self.redraw();
            return;
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        if input::mouse_reporting(&session.term.modes()) && !self.mods.shift_key() && !gutter {
            self.mouse.drag = Drag::Report(id, button);
            self.mouse.last_cell = Some((id, at));
            self.report_mouse(id, MouseInput::Press(button), at);
            return;
        }
        match button {
            MouseButton::Left if gutter => {
                if let Some(block) = session.term.block_at(at.row) {
                    session.term.toggle_fold(block);
                }
            }
            MouseButton::Left => {
                if self.mods.control_key()
                    && let Some(url) = session.term.hyperlink_at(at)
                {
                    // Links come from program output, so open web pages only.
                    let lower = url.to_ascii_lowercase();
                    if lower.starts_with("https://") || lower.starts_with("http://") {
                        self.egui.open_url(egui::OpenUrl::new_tab(url));
                    } else {
                        self.toast(format!("웹 링크만 열 수 있습니다: {url}"));
                    }
                    self.redraw();
                    return;
                }
                let now = Instant::now();
                let count = match self.mouse.last_click {
                    Some((time, last, cell, n))
                        if last == id && cell == at && now - time < Duration::from_millis(500) =>
                    {
                        n % 3 + 1
                    }
                    _ => 1,
                };
                self.mouse.last_click = Some((now, id, at, count));
                let kind = match count {
                    2 => SelectionKind::Word,
                    3 => SelectionKind::Line,
                    _ if self.mods.alt_key() => SelectionKind::Block,
                    _ => SelectionKind::Simple,
                };
                session.term.selection_start(kind, at, right);
                self.mouse.drag = Drag::Select(id);
            }
            MouseButton::Right => {
                if self.selection().is_some() {
                    self.copy_selection();
                } else {
                    self.paste();
                }
            }
            MouseButton::Middle => {}
        }
        self.redraw();
    }

    fn on_release(&mut self, button: MouseButton) {
        match std::mem::replace(&mut self.mouse.drag, Drag::None) {
            Drag::Report(id, pressed) if pressed == button => {
                if let Some((_, at)) = self.mouse.last_cell {
                    self.report_mouse(id, MouseInput::Release(button), at);
                }
            }
            Drag::Select(_) if button == MouseButton::Left => {
                if self.config.copy_on_select
                    && let Some(text) = self.selection()
                {
                    self.set_clipboard(text);
                }
            }
            Drag::Divider(..) if button == MouseButton::Left => self.layout_dirty = true,
            // A different button was released; the drag goes on.
            other => self.mouse.drag = other,
        }
    }

    fn on_move(&mut self) {
        let (x, y) = (self.mouse.x, self.mouse.y);
        match self.mouse.drag {
            Drag::Divider(id, axis) => {
                let min = self.min_pane();
                let position = match axis {
                    Axis::Horizontal => x,
                    Axis::Vertical => y,
                } - PANE_GAP / 2.0;
                if let (Some(area), Some(tab)) = (self.area(), self.tabs.get_mut(self.active)) {
                    tab.tree.set_min_size(min.0, min.1);
                    tab.tree.drag_divider(id, position, &area, PANE_GAP);
                }
                self.redraw();
            }
            Drag::Select(id) => {
                let Some(pane) = self.panes().into_iter().find(|p| p.id == id) else {
                    return;
                };
                let (at, right) = self.cell_at(&pane, x, y);
                if let Some(session) = self.sessions.get_mut(&id) {
                    if y < pane.grid.y {
                        session.term.scroll(Scroll::Lines(1));
                    } else if y > pane.grid.y + pane.grid.h {
                        session.term.scroll(Scroll::Lines(-1));
                    }
                    session.term.selection_update(at, right);
                }
                self.redraw();
            }
            Drag::Report(id, button) => {
                let Some(pane) = self.panes().into_iter().find(|p| p.id == id) else {
                    return;
                };
                let (at, _) = self.cell_at(&pane, x, y);
                if self.mouse.last_cell != Some((id, at)) {
                    self.mouse.last_cell = Some((id, at));
                    self.report_mouse(id, MouseInput::Move(Some(button)), at);
                }
            }
            Drag::None => {
                if let Some((id, at, _, false)) = self.hit(x, y)
                    && Some(id) == self.focused_id()
                    && self.mouse.last_cell != Some((id, at))
                {
                    self.mouse.last_cell = Some((id, at));
                    self.report_mouse(id, MouseInput::Move(None), at);
                }
            }
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * WHEEL_LINES,
            MouseScrollDelta::PixelDelta(p) => p.y as f32 / self.cell().1,
        };
        // Precision touchpads send fractions of a line; keep the remainder.
        self.mouse.wheel += lines;
        let whole = self.mouse.wheel.trunc() as i32;
        if whole == 0 {
            return;
        }
        self.mouse.wheel -= whole as f32;
        if self.mods.control_key() {
            self.set_font_delta(self.font_delta + whole.signum() as f32);
            return;
        }
        let Some((id, at, ..)) = self.hit(self.mouse.x, self.mouse.y) else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let modes = session.term.modes();
        let to_program =
            input::mouse_reporting(&modes) || (modes.alt_screen && modes.alternate_scroll);
        if to_program && !self.mods.shift_key() {
            self.report_mouse(id, MouseInput::Wheel(whole), at);
        } else {
            session.term.scroll(Scroll::Lines(whole));
        }
        self.redraw();
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        if let Err(error) = self.open_window(event_loop) {
            platform::error_box(&format!("창을 열지 못했습니다.\n\n{error:#}"));
            event_loop.exit();
            return;
        }
        self.connect();
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            self.repaint_at = None;
            self.redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Wake => {
                let minimized = self
                    .window
                    .as_ref()
                    .is_none_or(|w| w.is_minimized() == Some(true));
                if self.visible && !minimized {
                    self.redraw();
                } else if self.drain() {
                    // Nothing is painted while hidden, so keep the queue moving here.
                    let _ = self.proxy.send_event(UserEvent::Wake);
                }
            }
            UserEvent::Connected(generation, result) if generation == self.generation => {
                match result {
                    Ok(client) => {
                        self.client = Some(client);
                        let enabled = self.config.persist_output;
                        self.send(ClientMsg::SetPersistOutput { enabled });
                        self.send(ClientMsg::GetLayout);
                        self.send(ClientMsg::List);
                    }
                    Err(error) => {
                        platform::error_box(&format!(
                            "세션 호스트를 시작하지 못했습니다.\n\n{error:#}"
                        ));
                        event_loop.exit();
                    }
                }
            }
            UserEvent::Connected(..) => {}
            UserEvent::Config(result) => self.on_config(result),
            UserEvent::Hotkey => self.toggle_dropdown(),
            UserEvent::Clipboard(command) => self.on_clipboard_key(command),
            UserEvent::Show => {
                self.receive_tabs();
                self.show_normal();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // Events of a window that has been replaced may still arrive.
        let Some(window) = self.window.clone().filter(|w| w.id() == id) else {
            return;
        };
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && let Overlay::Settings(settings) = &mut self.overlay
            && settings.capturing()
        {
            let key = KeyInput::from(event);
            if key.pressed {
                settings.capture(&key, self.mods);
                window.request_redraw();
            }
            return;
        }
        let overlay = !matches!(self.overlay, Overlay::None);
        // Without an overlay the shell owns the keyboard; egui would otherwise use
        // Tab and the arrow keys to move its own focus.
        let keyboard = matches!(
            event,
            WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)
        );
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && overlay
            && let Some(action) = self.overlay_action(event)
        {
            self.run(action, event_loop);
            return;
        }
        if (!keyboard || overlay)
            && !matches!(event, WindowEvent::RedrawRequested)
            && let Some(state) = &mut self.egui_state
            && state.on_window_event(&window, &event).repaint
        {
            window.request_redraw();
        }

        match event {
            WindowEvent::RedrawRequested => self.paint(event_loop),
            WindowEvent::Resized(size) => {
                if let Some(gfx) = &mut self.gfx {
                    gfx.resize(size.width, size.height);
                }
                window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.apply_font(),
            WindowEvent::CloseRequested => self.close_window(event_loop),
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                self.update_keys();
                if focused && self.hotkey.is_none() {
                    self.register_hotkey(false);
                }
                self.last_input = Instant::now();
                if let Some(id) = self.focused_id() {
                    self.report_focus(id, focused);
                }
                if !focused {
                    self.preedit = None;
                    if self.dropdown && self.visible {
                        self.set_visible(false);
                    }
                }
                window.request_redraw();
            }
            WindowEvent::ModifiersChanged(mods) => self.mods = mods.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !overlay => self.on_key(&event, event_loop),
            WindowEvent::Ime(ime) if !overlay => {
                match ime {
                    Ime::Preedit(text, _) => self.preedit = Some(text).filter(|t| !t.is_empty()),
                    Ime::Commit(text) => {
                        self.preedit = None;
                        self.type_bytes(text.into_bytes());
                    }
                    Ime::Enabled => {}
                    Ime::Disabled => self.preedit = None,
                }
                window.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse.x = position.x as f32;
                self.mouse.y = position.y as f32;
                self.mouse.active = true;
                if !matches!(self.mouse.drag, Drag::None) || !self.over_overlay() {
                    self.on_move();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    winit::event::MouseButton::Left => MouseButton::Left,
                    winit::event::MouseButton::Right => MouseButton::Right,
                    winit::event::MouseButton::Middle => MouseButton::Middle,
                    _ => return,
                };
                match state {
                    ElementState::Released => self.on_release(button),
                    ElementState::Pressed
                        if button == MouseButton::Left && self.edge_at().is_some() =>
                    {
                        if let Some(edge) = self.edge_at() {
                            let _ = window.drag_resize_window(edge);
                        }
                    }
                    ElementState::Pressed if self.over_overlay() => {}
                    ElementState::Pressed => {
                        if matches!(self.overlay, Overlay::Palette { .. }) {
                            self.close_overlay();
                        }
                        self.on_press(button);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } if !self.over_overlay() => self.on_wheel(delta),
            WindowEvent::DroppedFile(path) => {
                if let Some(id) = self.focused_id() {
                    self.paste_text(id, &format!("\"{}\"", path.display()));
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if std::mem::take(&mut self.reopen) && self.saved_config.is_none() {
            self.reopen_window(event_loop);
        }
        self.save_layout();
        event_loop.set_control_flow(match self.repaint_at {
            Some(at) if self.visible => ControlFlow::WaitUntil(at),
            _ => ControlFlow::Wait,
        });
    }
}

/// The icon that build.rs puts into the executable.
fn icon(size: u32) -> Option<Icon> {
    Icon::from_resource(1, Some(PhysicalSize::new(size, size))).ok()
}

fn copy_rect(r: &Rect) -> Rect {
    Rect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

fn contains(r: &Rect, x: f32, y: f32) -> bool {
    (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y)
}

/// WSL shells report Unix paths, which Windows cannot start a process in.
fn is_local_dir(path: &str) -> bool {
    let path = Path::new(path);
    path.is_absolute() && path.is_dir()
}

fn block_notes(blocks: &[(term_core::Block, usize)], frame: &Frame) -> Vec<BlockNote> {
    if frame.marks.iter().all(Option::is_none) {
        return Vec::new();
    }
    let mut notes = Vec::new();
    for (row, mark) in frame.marks.iter().enumerate() {
        let Some(mark) = mark.filter(|m| !m.folded) else {
            continue;
        };
        let Some((block, _)) = blocks.iter().find(|(b, _)| b.id == mark.block) else {
            continue;
        };
        let BlockStatus::Finished(code) = block.status else {
            continue;
        };
        let failed = code.is_some_and(|c| c != 0);
        let mut parts = Vec::new();
        if let Some(code) = code.filter(|c| *c != 0) {
            parts.push(format!("코드 {code}"));
        }
        // Short successful commands need no note.
        if let Some(ms) = block.duration_ms.filter(|ms| failed || *ms >= 1000) {
            parts.push(format_duration(ms));
        }
        if !parts.is_empty() {
            notes.push(BlockNote {
                row: row as u16,
                text: parts.join(" · "),
                failed,
            });
        }
    }
    notes
}

pub fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0 => format!("{ms}ms"),
        1..=59 => format!("{:.1}초", ms as f64 / 1000.0),
        60..=3599 => format!("{}분 {}초", seconds / 60, seconds % 60),
        _ => format!("{}시간 {}분", seconds / 3600, seconds % 3600 / 60),
    }
}

fn placement_file() -> Option<std::path::PathBuf> {
    Some(protocol::state_dir().ok()?.join("window.json"))
}

fn load_placement() -> Option<Placement> {
    let text = std::fs::read_to_string(placement_file()?).ok()?;
    let placement: Placement = serde_json::from_str(&text).ok()?;
    (placement.width >= 320 && placement.height >= 200).then_some(placement)
}

/// Losing the window position is harmless, so failures are ignored.
fn save_placement(placement: Placement) {
    if let (Some(file), Ok(text)) = (placement_file(), serde_json::to_string(&placement)) {
        let _ = std::fs::write(file, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(42), "42ms");
        assert_eq!(format_duration(1500), "1.5초");
        assert_eq!(format_duration(61_000), "1분 1초");
        assert_eq!(format_duration(3_720_000), "1시간 2분");
    }

    #[test]
    fn unix_paths_are_not_local() {
        assert!(!is_local_dir("/home/user"));
        assert!(!is_local_dir("relative"));
        assert!(is_local_dir(&std::env::temp_dir().to_string_lossy()));
    }
}
