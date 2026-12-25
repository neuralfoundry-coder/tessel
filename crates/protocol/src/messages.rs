//! Wire messages between the UI and the session host. This file is a contract.

use serde::{Deserialize, Serialize};

/// Bump on any incompatible change to this file or to the snapshot format.
pub const PROTOCOL_VERSION: u32 = 1;

pub type SessionId = u64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSpec {
    /// Program followed by arguments. Empty means Windows PowerShell.
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: u32,
    /// Inject shell integration when the shell is recognized.
    pub shell_integration: bool,
    /// Earlier output (snapshot bytes) to show before the new shell starts.
    pub restore_from: Option<SessionId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub pid: Option<u32>,
    pub title: String,
    pub cwd: Option<String>,
    pub spec: SpawnSpec,
    /// False for sessions saved to disk whose process is gone (after a reboot).
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// Must be the first message.
    Hello {
        version: u32,
    },
    List,
    Create {
        req: u64,
        spec: SpawnSpec,
    },
    /// The host answers with `Snapshot`, then streams from that sequence on.
    Attach {
        id: SessionId,
    },
    Detach {
        id: SessionId,
    },
    Input {
        id: SessionId,
        data: Vec<u8>,
    },
    Resize {
        id: SessionId,
        cols: u16,
        rows: u16,
    },
    /// Terminates the shell and forgets the session.
    Close {
        id: SessionId,
    },
    CloseAll,
    /// Opaque UI layout, persisted by the host.
    SetLayout {
        json: String,
    },
    GetLayout,
    /// Whether session output may be written to disk.
    SetPersistOutput {
        enabled: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostMsg {
    Hello {
        version: u32,
        pid: u32,
    },
    Sessions(Vec<SessionInfo>),
    Created {
        req: u64,
        info: SessionInfo,
    },
    /// Feed `data` to a fresh `Terminal` of this size to reproduce the state.
    Snapshot {
        id: SessionId,
        seq: u64,
        cols: u16,
        rows: u16,
        data: Vec<u8>,
    },
    /// `seq` increases by one for each `Output` or `Resized` of a session.
    Output {
        id: SessionId,
        seq: u64,
        data: Vec<u8>,
    },
    /// The UI resizes its own `Terminal` here, never earlier, to stay in step.
    Resized {
        id: SessionId,
        seq: u64,
        cols: u16,
        rows: u16,
    },
    Exited {
        id: SessionId,
        code: Option<u32>,
    },
    Layout {
        json: Option<String>,
    },
    Error {
        req: Option<u64>,
        id: Option<SessionId>,
        message: String,
    },
    /// Synthesized locally by the client library when the pipe drops.
    Disconnected,
}
