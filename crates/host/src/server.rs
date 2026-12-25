//! Sessions, clients, persistence, and the host's own lifetime.

use crate::client::{ClientId, ClientOut};
use crate::pty::Api;
use crate::session::{Restore, Session};
use crate::store::{Saved, State as SavedState, Store};
use anyhow::{Context, Result};
use protocol::pipe::{PipeListener, PipeStream};
use protocol::{ClientMsg, HostMsg, PROTOCOL_VERSION, SessionId, SessionInfo, SpawnSpec, frame};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufReader, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Time for the UI that started the host to connect.
const FIRST_CLIENT: Duration = Duration::from_secs(15);
/// Time to come back once nothing is left to do.
const IDLE_GRACE: Duration = Duration::from_secs(1);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Layout and session list are saved this soon after a change.
const STATE_DELAY: Duration = Duration::from_millis(300);
const OUTPUT_INTERVAL: Duration = Duration::from_secs(30);
/// Ended sessions remembered across restarts, newest first.
const MAX_ENDED: usize = 100;

pub struct Server {
    console: Arc<Api>,
    state: Mutex<State>,
    /// Signaled whenever `state` changes.
    changed: Condvar,
    /// Lock before `state`. Held while files are written, so that a deletion can never
    /// be undone by a save that was already under way.
    disk: Mutex<Disk>,
}

#[derive(Default)]
struct State {
    /// Running, or ended while this host was running.
    sessions: BTreeMap<SessionId, Arc<Session>>,
    /// Left by an earlier host.
    saved: BTreeMap<SessionId, SessionInfo>,
    next_id: SessionId,
    next_client: ClientId,
    clients: usize,
    had_client: bool,
    layout: Option<String>,
    /// `state.json` is out of date.
    dirty: bool,
    /// Exiting: no new clients or sessions.
    closing: bool,
}

struct Disk {
    store: Store,
    persist_output: bool,
    /// Sequence number each session was last saved at.
    saved_seq: HashMap<SessionId, u64>,
    /// Windows is ending the session. Shells now die for that reason, and must stay
    /// on disk as they were.
    frozen: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Server {
    pub fn new(store: Store, console: Api) -> Arc<Server> {
        let loaded = store.load();
        let mut ended = loaded.sessions;
        ended.sort_by_key(|s| s.id);
        let ended = ended.split_off(ended.len().saturating_sub(MAX_ENDED));
        let next_id = ended.last().map_or(1, |s| s.id + 1).max(loaded.next_id);
        let saved: BTreeMap<_, _> = ended
            .into_iter()
            .map(|s| {
                (
                    s.id,
                    SessionInfo {
                        alive: false,
                        pid: None,
                        ..s
                    },
                )
            })
            .collect();
        let keep: Vec<_> = saved
            .keys()
            .copied()
            .filter(|_| loaded.persist_output)
            .collect();
        if let Err(e) = store.delete_outputs_except(&keep) {
            crate::log(&format!("cleanup failed: {e:#}"));
        }
        Arc::new(Server {
            console: Arc::new(console),
            state: Mutex::new(State {
                saved,
                next_id,
                layout: loaded.layout,
                ..State::default()
            }),
            changed: Condvar::new(),
            disk: Mutex::new(Disk {
                store,
                persist_output: loaded.persist_output,
                saved_seq: HashMap::new(),
                frozen: false,
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn update<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let result = f(&mut self.state());
        self.changed.notify_all();
        result
    }

    /// Accepts clients until the process exits.
    pub fn listen(self: &Arc<Self>, mut listener: PipeListener) {
        loop {
            match listener.accept() {
                Ok(stream) => {
                    let server = self.clone();
                    let _ = std::thread::Builder::new()
                        .name("client".into())
                        .spawn(move || server.serve(stream));
                }
                // Also seen when a client leaves before it is accepted.
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Returns when there are no live sessions and no clients, after saving.
    pub fn run_until_idle(&self) {
        let started = Instant::now();
        let mut idle_since = None;
        let mut state = self.state();
        loop {
            let busy = state.clients > 0 || state.sessions.values().any(|s| s.alive());
            let grace = if state.had_client {
                IDLE_GRACE
            } else {
                FIRST_CLIENT
            };
            let wait = if busy {
                idle_since = None;
                None
            } else {
                let since = *idle_since.get_or_insert_with(Instant::now);
                let since = if state.had_client { since } else { started };
                Some(grace.saturating_sub(since.elapsed()))
            };
            state = match wait {
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(Duration::ZERO) => break,
                Some(wait) => {
                    self.changed
                        .wait_timeout(state, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
        state.closing = true;
        drop(state);
        self.save_all();
    }

    /// Saves changes soon and output now and then, for as long as the process runs.
    pub fn keep_saved(&self) {
        // Shortened by tests that kill the host.
        let interval = std::env::var("TESSEL_SAVE_INTERVAL_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map_or(OUTPUT_INTERVAL, Duration::from_millis);
        let mut next_full = Instant::now() + interval;
        loop {
            let mut state = self.state();
            while !state.dirty && Instant::now() < next_full {
                let wait = next_full.saturating_duration_since(Instant::now());
                state = self
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            drop(state);
            if Instant::now() >= next_full {
                self.save_all();
                next_full = Instant::now() + interval;
            } else {
                std::thread::sleep(STATE_DELAY);
                self.save_state(&mut lock(&self.disk));
            }
        }
    }

    pub fn save_all(&self) {
        let mut disk = lock(&self.disk);
        if disk.persist_output && !disk.frozen {
            let sessions: Vec<_> = self.state().sessions.values().cloned().collect();
            for session in sessions {
                let last = disk.saved_seq.get(&session.id).copied();
                let Some((seq, saved)) = session.snapshot_since(last) else {
                    continue;
                };
                match disk.store.save_output(session.id, &saved) {
                    Ok(()) => _ = disk.saved_seq.insert(session.id, seq),
                    Err(e) => crate::log(&format!("save failed: {e:#}")),
                }
            }
        }
        self.save_state(&mut disk);
    }

    fn save_state(&self, disk: &mut Disk) {
        if disk.frozen {
            return;
        }
        let mut state = self.state();
        state.dirty = false;
        let mut sessions = state.infos();
        if !disk.persist_output {
            // Titles often repeat the running command.
            sessions.iter_mut().for_each(|s| s.title.clear());
        }
        let saved = SavedState {
            next_id: state.next_id,
            persist_output: disk.persist_output,
            layout: state.layout.clone(),
            sessions,
        };
        drop(state);
        if let Err(e) = disk.store.save(&saved) {
            crate::log(&format!("save failed: {e:#}"));
        }
    }

    /// Windows is logging off or shutting down: save now and keep that.
    pub fn end_session(&self) {
        self.save_all();
        lock(&self.disk).frozen = true;
    }

    fn serve(self: Arc<Self>, mut stream: PipeStream) {
        stream.set_read_timeout(Some(HELLO_TIMEOUT));
        let Ok(Some(ClientMsg::Hello { version })) = frame::read(&mut stream) else {
            return;
        };
        let compatible = version == PROTOCOL_VERSION;
        // Decided under the same lock as the exit, so a client is either served or
        // turned away before Hello, in which case it starts a new host.
        let id = self.update(|s| {
            if s.closing {
                return None;
            }
            s.clients += usize::from(compatible);
            s.had_client = true;
            s.next_client += 1;
            Some(s.next_client)
        });
        let Some(id) = id else {
            return;
        };
        let hello = HostMsg::Hello {
            version: PROTOCOL_VERSION,
            pid: std::process::id(),
        };
        let greeted = frame::encode(&hello).and_then(|bytes| stream.write_all(&bytes));
        if !compatible {
            return;
        }
        stream.set_read_timeout(None);
        if greeted.is_ok()
            && let Ok(client) = ClientOut::start(id, stream.clone())
        {
            let mut reader = BufReader::with_capacity(64 * 1024, stream);
            while let Ok(Some(msg)) = frame::read::<ClientMsg>(&mut reader) {
                if let Err((req, id, e)) = self.handle(&client, msg) {
                    client.send(&HostMsg::Error {
                        req,
                        id,
                        message: format!("{e:#}"),
                    });
                }
            }
            client.close();
        }
        let sessions: Vec<_> = self.state().sessions.values().cloned().collect();
        for session in sessions {
            session.detach(id);
        }
        self.update(|s| s.clients -= 1);
    }

    fn handle(
        self: &Arc<Self>,
        client: &Arc<ClientOut>,
        msg: ClientMsg,
    ) -> Result<(), (Option<u64>, Option<SessionId>, anyhow::Error)> {
        let of = |id: SessionId| move |e: anyhow::Error| (None, Some(id), e);
        match msg {
            ClientMsg::Hello { .. } => {}
            ClientMsg::List => {
                client.wait_for_room();
                client.send(&HostMsg::Sessions(self.state().infos()));
            }
            ClientMsg::Create { req, spec } => {
                let info = self.create(spec).map_err(|e| (Some(req), None, e))?;
                client.send(&HostMsg::Created { req, info });
            }
            ClientMsg::Attach { id } => {
                client.wait_for_room();
                self.attach(client, id).map_err(of(id))?;
            }
            ClientMsg::Detach { id } => {
                if let Some(session) = self.session(id) {
                    session.detach(client.id);
                }
            }
            ClientMsg::Input { id, data } => {
                let session = self.known(id).map_err(of(id))?;
                // Keys typed at an ended shell go nowhere, silently.
                if session.alive() && !session.write(data) {
                    return Err(of(id)(anyhow::anyhow!(
                        "the shell is not reading its input"
                    )));
                }
            }
            ClientMsg::Resize { id, cols, rows } => {
                self.known(id)
                    .and_then(|s| s.resize(cols, rows))
                    .map_err(of(id))?;
            }
            ClientMsg::Close { id } => self.close(Some(id)).map_err(of(id))?,
            ClientMsg::CloseAll => self.close(None).map_err(|e| (None, None, e))?,
            ClientMsg::SetLayout { json } => self.update(|s| {
                s.layout = Some(json);
                s.dirty = true;
            }),
            ClientMsg::GetLayout => {
                client.wait_for_room();
                client.send(&HostMsg::Layout {
                    json: self.state().layout.clone(),
                });
            }
            ClientMsg::SetPersistOutput { enabled } => {
                self.set_persist_output(enabled)
                    .map_err(|e| (None, None, e))?;
            }
        }
        Ok(())
    }

    fn session(&self, id: SessionId) -> Option<Arc<Session>> {
        self.state().sessions.get(&id).cloned()
    }

    fn known(&self, id: SessionId) -> Result<Arc<Session>> {
        self.session(id).context("no such running session")
    }

    fn create(self: &Arc<Self>, spec: SpawnSpec) -> Result<SessionInfo> {
        let restore = spec.restore_from.and_then(|id| self.restorable(id));
        let id = self.update(|s| {
            s.next_id += 1;
            s.next_id - 1
        });
        let server = Arc::downgrade(self);
        let session = Session::spawn(id, spec, restore, &self.console, move || {
            if let Some(server) = server.upgrade() {
                server.update(|s| s.dirty = true);
            }
        })?;
        let info = session.info();
        self.update(|s| {
            s.sessions.insert(id, session);
            s.dirty = true;
        });
        Ok(info)
    }

    /// Missing or unreadable output is no reason to refuse a new shell.
    fn restorable(&self, id: SessionId) -> Option<Restore> {
        if let Some(session) = self.session(id) {
            let scrollback = session.info().spec.scrollback;
            let (_, saved) = session.snapshot_since(None)?;
            return Some(Restore { saved, scrollback });
        }
        let scrollback = self.state().saved.get(&id)?.spec.scrollback;
        let saved = lock(&self.disk).store.load_output(id).ok()?;
        Some(Restore { saved, scrollback })
    }

    fn attach(&self, client: &Arc<ClientOut>, id: SessionId) -> Result<()> {
        if let Some(session) = self.session(id) {
            session.attach(client);
            return Ok(());
        }
        let info = self
            .state()
            .saved
            .get(&id)
            .cloned()
            .context("no such session")?;
        // A session of an earlier host can still be looked at.
        let Saved { cols, rows, data } =
            lock(&self.disk)
                .store
                .load_output(id)
                .unwrap_or_else(|_| Saved {
                    cols: info.spec.cols,
                    rows: info.spec.rows,
                    data: Vec::new(),
                });
        client.send(&HostMsg::Snapshot {
            id,
            seq: 0,
            cols,
            rows,
            data,
        });
        client.send(&HostMsg::Exited { id, code: None });
        Ok(())
    }

    /// Ends and forgets one session, or all of them. GUI programs live on.
    fn close(&self, id: Option<SessionId>) -> Result<()> {
        let (sessions, forgotten) = self.update(|s| {
            s.dirty = true;
            match id {
                Some(id) => {
                    let forgotten = s.saved.remove(&id).map(|info| info.id);
                    (
                        s.sessions.remove(&id).into_iter().collect::<Vec<_>>(),
                        Vec::from_iter(forgotten),
                    )
                }
                None => (
                    std::mem::take(&mut s.sessions).into_values().collect(),
                    std::mem::take(&mut s.saved).into_keys().collect(),
                ),
            }
        });
        if id.is_some() && sessions.is_empty() && forgotten.is_empty() {
            anyhow::bail!("no such session");
        }
        for session in &sessions {
            session.kill();
        }
        let mut disk = lock(&self.disk);
        if disk.frozen {
            return Ok(());
        }
        for id in sessions.iter().map(|s| s.id).chain(forgotten) {
            disk.saved_seq.remove(&id);
            disk.store.delete_output(id)?;
        }
        Ok(())
    }

    fn set_persist_output(&self, enabled: bool) -> Result<()> {
        let mut disk = lock(&self.disk);
        disk.persist_output = enabled;
        let deleted = if enabled {
            Ok(())
        } else {
            disk.saved_seq.clear();
            disk.store.delete_outputs_except(&[])
        };
        self.save_state(&mut disk);
        deleted
    }
}

impl State {
    fn infos(&self) -> Vec<SessionInfo> {
        let mut infos: Vec<_> = self.saved.values().cloned().collect();
        infos.extend(self.sessions.values().map(|s| s.info()));
        infos.sort_by_key(|s| s.id);
        infos
    }
}
