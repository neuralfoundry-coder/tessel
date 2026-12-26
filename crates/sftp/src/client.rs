//! SFTP version 3 over the standard streams of an SSH client.
//!
//! Requests carry a number and answers may come in any order, so a listing can overtake a
//! running transfer on the same connection. Everything from the server is untrusted.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use anyhow::{Context as _, Result, bail};

/// OpenSSH sends at most 256 KiB.
const LARGEST_PACKET: u32 = 4 << 20;
/// Every server must accept this much in one request.
pub const BLOCK: usize = 32 * 1024;

mod kind {
    pub const INIT: u8 = 1;
    pub const VERSION: u8 = 2;
    pub const OPEN: u8 = 3;
    pub const CLOSE: u8 = 4;
    pub const READ: u8 = 5;
    pub const WRITE: u8 = 6;
    pub const LSTAT: u8 = 7;
    pub const SETSTAT: u8 = 9;
    pub const OPENDIR: u8 = 11;
    pub const READDIR: u8 = 12;
    pub const REMOVE: u8 = 13;
    pub const MKDIR: u8 = 14;
    pub const RMDIR: u8 = 15;
    pub const REALPATH: u8 = 16;
    pub const STAT: u8 = 17;
    pub const RENAME: u8 = 18;
    pub const STATUS: u8 = 101;
    pub const HANDLE: u8 = 102;
    pub const DATA: u8 = 103;
    pub const NAME: u8 = 104;
    pub const ATTRS: u8 = 105;
    pub const EXTENDED: u8 = 200;
}

pub const OPEN_READ: u32 = 0x01;
/// Write to a new file; fails if there is one already.
pub const OPEN_NEW: u32 = 0x02 | 0x08 | 0x20;

const STATUS_OK: u32 = 0;
const STATUS_EOF: u32 = 1;
const STATUS_NO_FILE: u32 = 2;

/// The server refused a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    code: u32,
    message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let known = match self.code {
            STATUS_EOF => "파일이 끝났습니다",
            STATUS_NO_FILE => "파일이나 폴더가 없습니다",
            3 => "권한이 없습니다",
            8 => "서버가 지원하지 않는 작업입니다",
            _ => "서버가 요청을 처리하지 못했습니다",
        };
        f.write_str(known)?;
        // Control characters could garble the message.
        let message: String = self.message.chars().filter(|c| !c.is_control()).collect();
        if self.code > 3 && self.code != 8 && !message.is_empty() {
            write!(f, " ({message})")?;
        }
        Ok(())
    }
}

impl std::error::Error for Refused {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileType {
    #[default]
    File,
    Dir,
    Link,
    /// A device, a pipe or the like. Reading one may never end.
    Special,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    /// Access and modification time, in seconds since 1970.
    pub times: Option<(u32, u32)>,
}

impl Attrs {
    pub fn file_type(&self) -> FileType {
        match self.mode.map(|m| m & 0o170_000) {
            Some(0o040_000) => FileType::Dir,
            Some(0o120_000) => FileType::Link,
            Some(0o100_000 | 0) | None => FileType::File,
            Some(_) => FileType::Special,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub attrs: Attrs,
}

// ---- packets ----

#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn u32(mut self, value: u32) -> Self {
        self.0.extend(value.to_be_bytes());
        self
    }

    fn u64(mut self, value: u64) -> Self {
        self.0.extend(value.to_be_bytes());
        self
    }

    fn bytes(self, value: &[u8]) -> Self {
        // No caller sends anything near 4 GiB.
        let mut this = self.u32(value.len() as u32);
        this.0.extend(value);
        this
    }

    fn attrs(self, attrs: &Attrs) -> Self {
        let flags = u32::from(attrs.size.is_some())
            | u32::from(attrs.mode.is_some()) << 2
            | u32::from(attrs.times.is_some()) << 3;
        let mut this = self.u32(flags);
        if let Some(size) = attrs.size {
            this = this.u64(size);
        }
        if let Some(mode) = attrs.mode {
            this = this.u32(mode);
        }
        if let Some((accessed, modified)) = attrs.times {
            this = this.u32(accessed).u32(modified);
        }
        this
    }
}

/// Reads fields and fails, rather than panics, where a packet is too short.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (head, rest) = self
            .0
            .split_at_checked(len)
            .context("서버가 잘못된 응답을 보냈습니다")?;
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into()?))
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.u32()?;
        self.take(len as usize)
    }

    fn attrs(&mut self) -> Result<Attrs> {
        let flags = self.u32()?;
        let mut attrs = Attrs::default();
        if flags & 1 != 0 {
            attrs.size = Some(self.u64()?);
        }
        if flags & 2 != 0 {
            self.take(8)?;
        }
        if flags & 4 != 0 {
            attrs.mode = Some(self.u32()?);
        }
        if flags & 8 != 0 {
            attrs.times = Some((self.u32()?, self.u32()?));
        }
        if flags & 0x8000_0000 != 0 {
            for _ in 0..self.u32()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(attrs)
    }
}

struct Packet {
    kind: u8,
    body: Vec<u8>,
}

impl Packet {
    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut head = [0; 5];
        from.read_exact(&mut head)?;
        let [a, b, c, d, kind] = head;
        let length = u32::from_be_bytes([a, b, c, d]);
        if length == 0 || length > LARGEST_PACKET {
            // Often the output of a login script, such as "Welcome".
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "서버의 응답이 SFTP 형식이 아닙니다. 로그인 스크립트가 글자를 출력하는지 확인하세요",
            ));
        }
        // Grows with what arrives, whatever the claimed length.
        let mut body = Vec::new();
        let wanted = u64::from(length) - 1;
        if from.take(wanted).read_to_end(&mut body)? as u64 != wanted {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Self { kind, body })
    }

    fn write(to: &mut impl Write, kind: u8, body: &[u8]) -> io::Result<()> {
        let mut packet = Vec::with_capacity(body.len() + 5);
        packet.extend((body.len() as u32 + 1).to_be_bytes());
        packet.push(kind);
        packet.extend(body);
        to.write_all(&packet)?;
        to.flush()
    }

    /// The fields after the request number, if the answer is of this kind.
    fn expect(&self, kind: u8) -> Result<Fields<'_>> {
        let mut fields = Fields(&self.body);
        fields.u32()?;
        if self.kind == kind {
            return Ok(fields);
        }
        if self.kind != kind::STATUS {
            bail!("서버가 엉뚱한 응답을 보냈습니다");
        }
        let code = fields.u32()?;
        // Some servers leave out the message.
        let message = fields.bytes().unwrap_or_default();
        if code == STATUS_OK {
            bail!("서버가 엉뚱한 응답을 보냈습니다");
        }
        Err(Refused {
            code,
            message: String::from_utf8_lossy(message).into_owned(),
        }
        .into())
    }

    fn ok(&self) -> Result<()> {
        let mut fields = self.expect(kind::STATUS)?;
        let code = fields.u32()?;
        if code == STATUS_OK {
            return Ok(());
        }
        let message = fields.bytes().unwrap_or_default();
        Err(Refused {
            code,
            message: String::from_utf8_lossy(message).into_owned(),
        }
        .into())
    }
}

// ---- client ----

#[derive(Default)]
struct Waiting {
    answers: HashMap<u32, Sender<Packet>>,
    /// Why there will be no more answers.
    closed: Option<String>,
}

pub struct Client {
    writer: Mutex<Box<dyn Write + Send>>,
    waiting: Arc<Mutex<Waiting>>,
    next: AtomicU32,
    /// The server can replace a file in one step.
    replaces: bool,
}

/// An answer that is still on its way.
pub struct Pending {
    answer: Receiver<Packet>,
    waiting: Arc<Mutex<Waiting>>,
}

impl Pending {
    fn wait(self) -> Result<Packet> {
        match self.answer.recv() {
            Ok(packet) => Ok(packet),
            Err(_) => bail!(closed(&lock(&self.waiting))),
        }
    }

    pub fn ok(self) -> Result<()> {
        self.wait()?.ok()
    }

    /// `None` at the end of the file.
    pub fn data(self) -> Result<Option<Vec<u8>>> {
        let packet = self.wait()?;
        match packet.expect(kind::DATA) {
            Ok(mut fields) => Ok(Some(fields.bytes()?.to_vec())),
            Err(error) if has_code(&error, STATUS_EOF) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn closed(waiting: &Waiting) -> String {
    let reason = waiting.closed.as_deref();
    reason.unwrap_or("연결이 끊겼습니다").to_owned()
}

fn has_code(error: &anyhow::Error, code: u32) -> bool {
    error
        .downcast_ref::<Refused>()
        .is_some_and(|r| r.code == code)
}

/// Whether an error says that a file does not exist.
pub fn is_missing(error: &anyhow::Error) -> bool {
    has_code(error, STATUS_NO_FILE)
}

/// Turns "no such file" into `None`.
pub fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub struct Handle(Vec<u8>);

impl Client {
    /// Waits for the server's greeting, which comes only after the user has logged in.
    /// `on_close` runs when the connection ends.
    pub fn connect(
        mut reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        on_close: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        let mut writer: Box<dyn Write + Send> = Box::new(writer);
        Packet::write(&mut writer, kind::INIT, &Body::default().u32(3).0)?;
        let hello = Packet::read(&mut reader)?;
        if hello.kind != kind::VERSION {
            bail!("SFTP 서버가 아닙니다");
        }
        let mut fields = Fields(&hello.body);
        if fields.u32()? < 3 {
            bail!("서버의 SFTP 버전이 너무 낮습니다");
        }
        let mut replaces = false;
        while !fields.0.is_empty() {
            let (name, version) = (fields.bytes()?, fields.bytes()?);
            replaces |= name == b"posix-rename@openssh.com" && version == b"1";
        }

        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let shared = waiting.clone();
        thread::spawn(move || {
            let error = loop {
                let packet = match Packet::read(&mut reader) {
                    Ok(packet) => packet,
                    Err(error) => break error,
                };
                let Ok(id) = Fields(&packet.body).u32() else {
                    break io::ErrorKind::InvalidData.into();
                };
                // Nobody waits for the answers of a cancelled transfer any more.
                if let Some(answer) = lock(&shared).answers.remove(&id) {
                    let _ = answer.send(packet);
                }
            };
            let mut waiting = lock(&shared);
            waiting.closed = Some(match error.kind() {
                io::ErrorKind::InvalidData => error.to_string(),
                _ => "연결이 끊겼습니다".to_owned(),
            });
            waiting.answers.clear();
            drop(waiting);
            on_close();
        });
        Ok(Self {
            writer: Mutex::new(writer),
            waiting,
            next: AtomicU32::new(1),
            replaces,
        })
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        lock(&self.waiting).closed.is_some()
    }

    fn send(&self, kind: u8, body: impl FnOnce(Body) -> Body) -> Result<Pending> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = channel();
        {
            let mut waiting = lock(&self.waiting);
            if waiting.closed.is_some() {
                bail!(closed(&waiting));
            }
            waiting.answers.insert(id, sender);
        }
        let body = body(Body::default().u32(id));
        if Packet::write(&mut *lock(&self.writer), kind, &body.0).is_err() {
            lock(&self.waiting).answers.remove(&id);
            bail!(closed(&lock(&self.waiting)));
        }
        Ok(Pending {
            answer,
            waiting: self.waiting.clone(),
        })
    }

    fn on_path(&self, kind: u8, path: &str) -> Result<Pending> {
        self.send(kind, |b| b.bytes(path.as_bytes()))
    }

    /// The absolute path, with links followed.
    pub fn real_path(&self, path: &str) -> Result<String> {
        let packet = self.on_path(kind::REALPATH, path)?.wait()?;
        let mut fields = packet.expect(kind::NAME)?;
        if fields.u32()? != 1 {
            bail!("서버가 잘못된 응답을 보냈습니다");
        }
        let path = String::from_utf8(fields.bytes()?.to_vec())
            .context("UTF-8이 아닌 경로는 쓸 수 없습니다")?;
        if !path.starts_with('/') {
            bail!("서버가 잘못된 경로를 보냈습니다");
        }
        Ok(path)
    }

    /// Follows links.
    pub fn stat(&self, path: &str) -> Result<Attrs> {
        self.on_path(kind::STAT, path)?
            .wait()?
            .expect(kind::ATTRS)?
            .attrs()
    }

    /// Of a link itself.
    pub fn lstat(&self, path: &str) -> Result<Attrs> {
        self.on_path(kind::LSTAT, path)?
            .wait()?
            .expect(kind::ATTRS)?
            .attrs()
    }

    pub fn set_attrs(&self, path: &str, attrs: &Attrs) -> Result<()> {
        self.send(kind::SETSTAT, |b| b.bytes(path.as_bytes()).attrs(attrs))?
            .ok()
    }

    /// Without `.` and `..`. The second value counts the names that cannot be used: those
    /// that are not UTF-8 or that would point outside of the folder.
    pub fn list(&self, path: &str) -> Result<(Vec<Entry>, usize)> {
        let handle = self.handle(self.on_path(kind::OPENDIR, path)?)?;
        let listed = self.list_open(&handle);
        let closed = self.close(handle);
        let listed = listed?;
        closed?;
        Ok(listed)
    }

    fn list_open(&self, handle: &Handle) -> Result<(Vec<Entry>, usize)> {
        let (mut entries, mut unusable) = (Vec::new(), 0);
        loop {
            let packet = self.send(kind::READDIR, |b| b.bytes(&handle.0))?.wait()?;
            let mut fields = match packet.expect(kind::NAME) {
                Ok(fields) => fields,
                Err(error) if has_code(&error, STATUS_EOF) => return Ok((entries, unusable)),
                Err(error) => return Err(error),
            };
            for _ in 0..fields.u32()? {
                let name = fields.bytes()?;
                fields.bytes()?;
                let attrs = fields.attrs()?;
                match std::str::from_utf8(name) {
                    Ok("." | "..") => {}
                    Ok(name) if !name.is_empty() && !name.contains(['/', '\0']) => {
                        entries.push(Entry {
                            name: name.to_owned(),
                            attrs,
                        });
                    }
                    _ => unusable += 1,
                }
            }
        }
    }

    fn handle(&self, pending: Pending) -> Result<Handle> {
        let packet = pending.wait()?;
        Ok(Handle(packet.expect(kind::HANDLE)?.bytes()?.to_vec()))
    }

    pub fn open(&self, path: &str, flags: u32) -> Result<Handle> {
        let request = self.send(kind::OPEN, |b| {
            b.bytes(path.as_bytes()).u32(flags).attrs(&Attrs::default())
        })?;
        self.handle(request)
    }

    pub fn close(&self, handle: Handle) -> Result<()> {
        self.send(kind::CLOSE, |b| b.bytes(&handle.0))?.ok()
    }

    pub fn read(&self, handle: &Handle, offset: u64, len: usize) -> Result<Pending> {
        self.send(kind::READ, |b| {
            b.bytes(&handle.0).u64(offset).u32(len as u32)
        })
    }

    pub fn write(&self, handle: &Handle, offset: u64, data: &[u8]) -> Result<Pending> {
        self.send(kind::WRITE, |b| b.bytes(&handle.0).u64(offset).bytes(data))
    }

    pub fn remove_file(&self, path: &str) -> Result<()> {
        self.on_path(kind::REMOVE, path)?.ok()
    }

    pub fn remove_dir(&self, path: &str) -> Result<()> {
        self.on_path(kind::RMDIR, path)?.ok()
    }

    pub fn make_dir(&self, path: &str) -> Result<()> {
        self.send(kind::MKDIR, |b| {
            b.bytes(path.as_bytes()).attrs(&Attrs::default())
        })?
        .ok()
    }

    /// Fails if there is something under the new name.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        if optional(self.lstat(to))?.is_some() {
            bail!("같은 이름이 이미 있습니다");
        }
        self.send(kind::RENAME, |b| {
            b.bytes(from.as_bytes()).bytes(to.as_bytes())
        })?
        .ok()
    }

    /// Moves a file over another one.
    pub fn replace(&self, from: &str, to: &str) -> Result<()> {
        if self.replaces {
            return self
                .send(kind::EXTENDED, |b| {
                    b.bytes(b"posix-rename@openssh.com")
                        .bytes(from.as_bytes())
                        .bytes(to.as_bytes())
                })?
                .ok();
        }
        optional(self.remove_file(to))?;
        self.rename(from, to)
    }
}

/// `name` in the remote folder `dir`.
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

pub fn parent(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((parent, _)) => parent,
    }
}

#[cfg(test)]
pub mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Seek, SeekFrom};
    use std::path::{Path, PathBuf};

    use super::*;

    type Names = Vec<(Vec<u8>, Attrs)>;

    /// A server for a folder, whose names can be made hostile.
    struct Server {
        root: PathBuf,
        files: HashMap<Vec<u8>, File>,
        dirs: HashMap<Vec<u8>, Option<Names>>,
        next: u32,
        extra_names: Vec<Vec<u8>>,
        /// Hangs up after this many answers.
        answers_left: usize,
    }

    fn attrs_of(path: &Path) -> io::Result<Attrs> {
        let meta = fs::symlink_metadata(path)?;
        Ok(Attrs {
            size: Some(meta.len()),
            mode: Some(if meta.is_dir() { 0o040_755 } else { 0o100_644 }),
            times: Some((1, 1_700_000_000)),
        })
    }

    impl Server {
        fn path(&self, fields: &mut Fields<'_>) -> PathBuf {
            let path = String::from_utf8(fields.bytes().unwrap().to_vec()).unwrap();
            self.root.join(path.trim_start_matches('/'))
        }

        fn handle(&mut self) -> Vec<u8> {
            self.next += 1;
            self.next.to_be_bytes().to_vec()
        }

        fn answer(&mut self, packet: &Packet) -> io::Result<(u8, Body)> {
            let mut fields = Fields(&packet.body);
            let id = Body::default().u32(fields.u32().unwrap());
            let status = |id: Body, code: u32| (kind::STATUS, id.u32(code).bytes(b"").bytes(b""));
            Ok(match packet.kind {
                kind::REALPATH => {
                    let path = fields.bytes().unwrap();
                    let path = if path == b"." { b"/" } else { path };
                    let body = id.u32(1).bytes(path).bytes(b"").attrs(&Attrs::default());
                    (kind::NAME, body)
                }
                kind::STAT | kind::LSTAT => {
                    (kind::ATTRS, id.attrs(&attrs_of(&self.path(&mut fields))?))
                }
                kind::OPENDIR => {
                    let mut names = Vec::new();
                    for entry in fs::read_dir(self.path(&mut fields))? {
                        let entry = entry?;
                        let name = entry.file_name().into_string().unwrap().into_bytes();
                        names.push((name, attrs_of(&entry.path())?));
                    }
                    let file = attrs_of(Path::new(file!())).unwrap_or_default();
                    names.extend(self.extra_names.iter().map(|n| (n.clone(), file)));
                    let handle = self.handle();
                    self.dirs.insert(handle.clone(), Some(names));
                    (kind::HANDLE, id.bytes(&handle))
                }
                kind::READDIR => {
                    let names = self.dirs.get_mut(fields.bytes().unwrap()).unwrap().take();
                    let Some(names) = names else {
                        return Ok(status(id, STATUS_EOF));
                    };
                    let mut body = id.u32(names.len() as u32);
                    for (name, attrs) in names {
                        body = body.bytes(&name).bytes(b"long").attrs(&attrs);
                    }
                    (kind::NAME, body)
                }
                kind::OPEN => {
                    let path = self.path(&mut fields);
                    let file = match fields.u32().unwrap() {
                        OPEN_READ => File::open(path)?,
                        _ => OpenOptions::new().write(true).create_new(true).open(path)?,
                    };
                    let handle = self.handle();
                    self.files.insert(handle.clone(), file);
                    (kind::HANDLE, id.bytes(&handle))
                }
                kind::CLOSE => {
                    let handle = fields.bytes().unwrap();
                    self.files.remove(handle);
                    self.dirs.remove(handle);
                    status(id, STATUS_OK)
                }
                kind::READ => {
                    let file = self.files.get_mut(fields.bytes().unwrap()).unwrap();
                    file.seek(SeekFrom::Start(fields.u64().unwrap()))?;
                    // Shorter answers than asked for are allowed.
                    let len = u64::from(fields.u32().unwrap()).min(20_000);
                    let mut data = Vec::new();
                    file.take(len).read_to_end(&mut data)?;
                    if data.is_empty() {
                        return Ok(status(id, STATUS_EOF));
                    }
                    (kind::DATA, id.bytes(&data))
                }
                kind::WRITE => {
                    let file = self.files.get_mut(fields.bytes().unwrap()).unwrap();
                    file.seek(SeekFrom::Start(fields.u64().unwrap()))?;
                    file.write_all(fields.bytes().unwrap())?;
                    status(id, STATUS_OK)
                }
                kind::REMOVE => {
                    fs::remove_file(self.path(&mut fields))?;
                    status(id, STATUS_OK)
                }
                kind::RMDIR => {
                    fs::remove_dir(self.path(&mut fields))?;
                    status(id, STATUS_OK)
                }
                kind::MKDIR => {
                    fs::create_dir(self.path(&mut fields))?;
                    status(id, STATUS_OK)
                }
                kind::SETSTAT => status(id, STATUS_OK),
                kind::RENAME => {
                    let (from, to) = (self.path(&mut fields), self.path(&mut fields));
                    fs::rename(from, to)?;
                    status(id, STATUS_OK)
                }
                _ => status(id, 8),
            })
        }

        fn run(mut self, mut reader: impl Read, mut writer: impl Write) -> Option<()> {
            Packet::read(&mut reader).ok()?;
            let hello = Body::default().u32(3).bytes(b"some@extension").bytes(b"1");
            Packet::write(&mut writer, kind::VERSION, &hello.0).ok()?;
            while self.answers_left > 0 {
                self.answers_left -= 1;
                let packet = Packet::read(&mut reader).ok()?;
                let (kind, body) = self.answer(&packet).unwrap_or_else(|error| {
                    let code = match error.kind() {
                        io::ErrorKind::NotFound => STATUS_NO_FILE,
                        _ => 4,
                    };
                    let id = Fields(&packet.body).u32().unwrap();
                    let body = Body::default().u32(id).u32(code);
                    (kind::STATUS, body.bytes(b"no").bytes(b""))
                });
                Packet::write(&mut writer, kind, &body.0).ok()?;
            }
            None
        }
    }

    pub fn serve(root: &Path, extra_names: &[&[u8]], answers: usize) -> Client {
        let (server_reads, client_writes) = io::pipe().unwrap();
        let (client_reads, server_writes) = io::pipe().unwrap();
        let server = Server {
            root: root.to_owned(),
            files: HashMap::new(),
            dirs: HashMap::new(),
            next: 0,
            extra_names: extra_names.iter().map(|n| n.to_vec()).collect(),
            answers_left: answers,
        };
        thread::spawn(move || server.run(server_reads, server_writes));
        Client::connect(client_reads, client_writes, || ()).unwrap()
    }

    fn talk(bytes: &[u8]) -> Result<Client> {
        Client::connect(io::Cursor::new(bytes.to_vec()), io::sink(), || ())
    }

    #[test]
    fn strange_servers_are_turned_away() {
        let error = talk(b"Welcome to my server!\n").err().unwrap();
        assert!(error.to_string().contains("로그인 스크립트"), "{error}");
        assert!(talk(b"").is_err());
        // Claims far more than it sends.
        assert!(talk(&[0, 0x30, 0, 0, 2, 0, 0, 0, 3]).is_err());
        assert!(talk(&[0, 0, 0, 5, 2, 0, 0, 0, 2]).is_err(), "old version");
        assert!(talk(&[0, 0, 0, 9, 2, 0, 0, 0, 3, 0, 0, 0, 99]).is_err());
    }

    #[test]
    fn broken_answers_are_errors() {
        let hello: &[u8] = &[0, 0, 0, 5, 2, 0, 0, 0, 3];
        let ask = |answer: &[u8]| {
            let mut bytes = hello.to_vec();
            bytes.extend((answer.len() as u32).to_be_bytes());
            bytes.extend(answer);
            // Answers only after the request, so that somebody waits for it.
            struct Slow(io::Cursor<Vec<u8>>, usize);
            impl Read for Slow {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    if self.0.position() as usize >= self.1 {
                        thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let left = (self.1 as u64).saturating_sub(self.0.position()) as usize;
                    let len = if left > 0 {
                        buf.len().min(left)
                    } else {
                        buf.len()
                    };
                    self.0.read(&mut buf[..len])
                }
            }
            let reader = Slow(io::Cursor::new(bytes), hello.len());
            let client = Client::connect(reader, io::sink(), || ()).unwrap();
            client.lstat("/x").err().map(|e| e.to_string())
        };
        // Attributes that end early, a wrong kind of answer, and a refusal without text.
        assert!(
            ask(&[105, 0, 0, 0, 1, 0, 0, 0, 1, 0])
                .unwrap()
                .contains("잘못된")
        );
        assert!(
            ask(&[103, 0, 0, 0, 1, 0, 0, 0, 0])
                .unwrap()
                .contains("엉뚱한")
        );
        assert!(
            ask(&[101, 0, 0, 0, 1, 0, 0, 0, 3])
                .unwrap()
                .contains("권한")
        );
        assert_eq!(ask(&[105, 0, 0, 0, 1, 0, 0, 0, 0]), None);
        // For a request that nobody made.
        assert!(
            ask(&[105, 0, 0, 0, 9, 0, 0, 0, 0])
                .unwrap()
                .contains("끊겼")
        );
    }

    #[test]
    fn names_that_leave_the_folder_are_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("한글 파일.txt"), "abc").unwrap();
        let bad: &[&[u8]] = &[b".", b"..", b"../x", b"/etc/passwd", b"a\0b", b"", b"\xff"];
        let client = serve(dir.path(), bad, usize::MAX);
        let (entries, unusable) = client.list("/").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "한글 파일.txt");
        assert_eq!(entries[0].attrs.size, Some(3));
        assert_eq!(unusable, 5);
    }

    #[test]
    fn existing_files_are_not_renamed_over() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "a").unwrap();
        fs::write(dir.path().join("b"), "b").unwrap();
        let client = serve(dir.path(), &[], usize::MAX);
        assert!(client.rename("/a", "/b").is_err());
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"b");
        client.replace("/a", "/b").unwrap();
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"a");
        assert!(is_missing(&client.stat("/a").unwrap_err()));
    }

    #[test]
    fn remote_paths() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("/"), "/");
    }
}
