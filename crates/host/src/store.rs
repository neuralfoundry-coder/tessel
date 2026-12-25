//! What survives the host: `state.json` and one snapshot file per session.

use anyhow::{Context, Result, ensure};
use protocol::{PROTOCOL_VERSION, SessionId, SessionInfo};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"TSNP";

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub cols: u16,
    pub rows: u16,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub next_id: SessionId,
    pub persist_output: bool,
    pub layout: Option<String>,
    pub sessions: Vec<SessionInfo>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            next_id: 1,
            persist_output: true,
            layout: None,
            sessions: Vec::new(),
        }
    }
}

pub struct Store {
    dir: PathBuf,
    /// Held open without sharing: at most one host uses a state directory.
    _lock: File,
}

impl Store {
    /// `None` when another host owns the directory.
    pub fn open(dir: PathBuf) -> Result<Option<Store>> {
        fs::create_dir_all(dir.join("sessions"))
            .with_context(|| format!("could not create {}", dir.display()))?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("host.lock"));
        match lock {
            Ok(lock) => Ok(Some(Store { dir, _lock: lock })),
            // ERROR_SHARING_VIOLATION
            Err(e) if e.raw_os_error() == Some(32) => Ok(None),
            Err(e) => Err(e).context("could not lock the state directory"),
        }
    }

    /// An unreadable file is set aside, not overwritten.
    pub fn load(&self) -> State {
        let path = self.dir.join("state.json");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                if e.kind() != ErrorKind::NotFound {
                    crate::log(&format!("could not read state.json: {e}"));
                }
                return State::default();
            }
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            crate::log("state.json is damaged; starting fresh");
            let _ = fs::rename(&path, self.dir.join("state.json.bad"));
            State::default()
        })
    }

    pub fn save(&self, state: &State) -> Result<()> {
        write_atomic(
            &self.dir.join("state.json"),
            &[&serde_json::to_vec_pretty(state)?],
        )
    }

    fn session_file(&self, id: SessionId) -> PathBuf {
        self.dir.join("sessions").join(format!("{id}.snapshot"))
    }

    pub fn save_output(&self, id: SessionId, saved: &Saved) -> Result<()> {
        let mut header = MAGIC.to_vec();
        header.extend(PROTOCOL_VERSION.to_le_bytes());
        header.extend(saved.cols.to_le_bytes());
        header.extend(saved.rows.to_le_bytes());
        write_atomic(&self.session_file(id), &[&header, &saved.data])
    }

    pub fn load_output(&self, id: SessionId) -> Result<Saved> {
        let mut file = File::open(self.session_file(id))?;
        let mut header = [0u8; 12];
        file.read_exact(&mut header)?;
        ensure!(&header[..4] == MAGIC, "not a snapshot");
        let version = u32::from_le_bytes(header[4..8].try_into()?);
        ensure!(
            version == PROTOCOL_VERSION,
            "snapshot has version {version}"
        );
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Ok(Saved {
            cols: u16::from_le_bytes([header[8], header[9]]),
            rows: u16::from_le_bytes([header[10], header[11]]),
            data,
        })
    }

    pub fn delete_output(&self, id: SessionId) -> Result<()> {
        remove(&self.session_file(id))
    }

    /// Deletes the output of all sessions except `keep`, and stray temporary files.
    pub fn delete_outputs_except(&self, keep: &[SessionId]) -> Result<()> {
        let keep: Vec<PathBuf> = keep.iter().map(|&id| self.session_file(id)).collect();
        for entry in fs::read_dir(self.dir.join("sessions"))? {
            let path = entry?.path();
            if !keep.contains(&path) {
                remove(&path)?;
            }
        }
        Ok(())
    }
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("could not delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Replaces `path` in one step, so a crash leaves either the old or the new content.
fn write_atomic(path: &Path, parts: &[&[u8]]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        for part in parts {
            file.write_all(part)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    };
    write()
        .inspect_err(|_| _ = fs::remove_file(&tmp))
        .with_context(|| format!("could not write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tessel-store-{}-{tag}", std::process::id()));
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn one_host_per_directory() {
        let dir = TempDir::new("lock");
        let first = Store::open(dir.0.clone()).unwrap();
        assert!(first.is_some());
        assert!(Store::open(dir.0.clone()).unwrap().is_none());
        drop(first);
        assert!(Store::open(dir.0.clone()).unwrap().is_some());
    }

    #[test]
    fn round_trips_and_survives_damage() {
        let dir = TempDir::new("state");
        let store = Store::open(dir.0.clone()).unwrap().unwrap();
        assert_eq!(store.load(), State::default());
        let state = State {
            next_id: 9,
            layout: Some("{\"가\":1}".into()),
            ..State::default()
        };
        store.save(&state).unwrap();
        store.save(&state).unwrap();
        assert_eq!(store.load(), state);
        fs::write(dir.0.join("state.json"), b"{ half").unwrap();
        assert_eq!(store.load(), State::default());
        assert!(dir.0.join("state.json.bad").exists());
    }

    #[test]
    fn outputs_are_deleted_with_their_leftovers() {
        let dir = TempDir::new("output");
        let store = Store::open(dir.0.clone()).unwrap().unwrap();
        let saved = Saved {
            cols: 80,
            rows: 24,
            data: b"\x1b[1mhi".to_vec(),
        };
        store.save_output(3, &saved).unwrap();
        store.save_output(4, &saved).unwrap();
        assert_eq!(store.load_output(3).unwrap(), saved);
        fs::write(dir.0.join("sessions/5.tmp"), b"partial").unwrap();
        store.delete_outputs_except(&[4]).unwrap();
        assert!(store.load_output(3).is_err());
        assert!(store.load_output(4).is_ok());
        assert_eq!(fs::read_dir(dir.0.join("sessions")).unwrap().count(), 1);
    }
}
