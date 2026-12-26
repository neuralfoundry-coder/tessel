//! Copies files and folders in either direction.
//!
//! A file arrives under a temporary name and takes its real one when it is complete, so an
//! interrupted copy never damages a file that was there before.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};

use crate::client::{Attrs, BLOCK, Client, FileType, OPEN_NEW, OPEN_READ, join, optional};
use crate::names;

/// Requests under way at once. Enough for fast lines, and little enough that a listing
/// does not wait long behind an upload.
const WINDOW: usize = 32;

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

/// What to do with a file that exists already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Overwrite,
    Skip,
    Rename,
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("취소했습니다")
    }
}

impl std::error::Error for Cancelled {}

pub struct Copier<'a> {
    client: &'a Client,
    cancel: &'a AtomicBool,
    progress: &'a Progress,
    /// Asks about an existing file; the flag makes the answer count for all others.
    /// `None` cancels.
    ask: &'a mut dyn FnMut(&str) -> Option<(Choice, bool)>,
    always: Option<Choice>,
    /// Names that were left out, and why.
    pub skipped: Vec<String>,
}

struct Step<S, D> {
    from: S,
    to: D,
    size: u64,
    is_dir: bool,
}

impl<'a> Copier<'a> {
    pub fn new(
        client: &'a Client,
        cancel: &'a AtomicBool,
        progress: &'a Progress,
        ask: &'a mut dyn FnMut(&str) -> Option<(Choice, bool)>,
    ) -> Self {
        Self {
            client,
            cancel,
            progress,
            ask,
            always: None,
            skipped: Vec::new(),
        }
    }

    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!(Cancelled);
        }
        Ok(())
    }

    fn choose(&mut self, name: &str) -> Result<Choice> {
        if let Some(choice) = self.always {
            return Ok(choice);
        }
        let (choice, always) = (self.ask)(name).context(Cancelled)?;
        if always {
            self.always = Some(choice);
        }
        Ok(choice)
    }

    fn advance(&self, bytes: u64) {
        self.progress.done.fetch_add(bytes, Ordering::Relaxed);
    }

    // ---- download ----

    /// Copies a remote file or folder into a local folder.
    pub fn download(&mut self, remote: &str, into: &Path) -> Result<()> {
        let name = remote.rsplit('/').next().unwrap_or_default();
        if let Some(problem) = names::problem(name) {
            bail!("{name}: {problem}");
        }
        // Follows a link that the user has picked, but none further down.
        let attrs = self.client.stat(remote)?;
        let mut steps = vec![Step {
            from: remote.to_owned(),
            to: into.join(name),
            size: attrs.size.unwrap_or(0),
            is_dir: match attrs.file_type() {
                FileType::Dir => true,
                FileType::File => false,
                _ => bail!("{name}: 일반 파일이 아닙니다"),
            },
        }];
        let mut next = 0;
        while let Some(step) = steps.get(next) {
            next += 1;
            if !step.is_dir {
                self.progress.total.fetch_add(step.size, Ordering::Relaxed);
                continue;
            }
            self.check()?;
            let (from, to) = (step.from.clone(), step.to.clone());
            let (entries, unusable) = self.client.list(&from)?;
            if unusable > 0 {
                let note = format!("{from}: 쓸 수 없는 이름 {unusable}개");
                self.skipped.push(note);
            }
            for entry in entries {
                let path = join(&from, &entry.name);
                if let Some(problem) = names::problem(&entry.name) {
                    self.skipped.push(format!("{path}: {problem}"));
                    continue;
                }
                let mut attrs = entry.attrs;
                if attrs.file_type() == FileType::Link {
                    attrs = match self.client.stat(&path) {
                        Ok(target) if target.file_type() == FileType::File => target,
                        _ => {
                            self.skipped
                                .push(format!("{path}: 폴더나 없는 파일의 링크"));
                            continue;
                        }
                    };
                }
                if attrs.file_type() == FileType::Special {
                    self.skipped.push(format!("{path}: 일반 파일이 아님"));
                    continue;
                }
                steps.push(Step {
                    to: to.join(&entry.name),
                    from: path,
                    size: attrs.size.unwrap_or(0),
                    is_dir: attrs.file_type() == FileType::Dir,
                });
            }
        }
        for step in steps {
            self.check()?;
            if step.is_dir {
                match fs::create_dir(&step.to) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && step.to.is_dir() => {}
                    result => result.with_context(|| step.to.display().to_string())?,
                }
            } else {
                self.download_file(&step.from, step.to, step.size)
                    .with_context(|| step.from.clone())?;
            }
        }
        Ok(())
    }

    fn download_file(&mut self, remote: &str, mut to: PathBuf, size: u64) -> Result<()> {
        if fs::symlink_metadata(&to).is_ok() {
            let name = to.file_name().unwrap_or_default().to_string_lossy();
            match self.choose(&name)? {
                Choice::Skip => {
                    self.advance(size);
                    return Ok(());
                }
                Choice::Rename => {
                    let free = (2..)
                        .map(|n| to.with_file_name(names::numbered(&name, n)))
                        .find(|path| fs::symlink_metadata(path).is_err());
                    to = free.context("빈 이름이 없습니다")?;
                }
                Choice::Overwrite if to.is_dir() => bail!("같은 이름의 폴더가 있습니다"),
                Choice::Overwrite => {}
            }
        }
        let (part, file) = local_part(&to)?;
        let written = self.receive(remote, file, size);
        let moved = written.and_then(|()| fs::rename(&part, &to).map_err(Into::into));
        if moved.is_err() {
            let _ = fs::remove_file(&part);
        }
        moved
    }

    fn receive(&self, remote: &str, mut file: File, size: u64) -> Result<()> {
        let handle = self.client.open(remote, OPEN_READ)?;
        let result = (|| {
            let mut under_way = VecDeque::new();
            let mut offset = 0;
            // The size of a file such as those in /proc is unknown.
            let mut unknown = size == 0;
            loop {
                self.check()?;
                while under_way.len() < WINDOW && (offset < size || unknown) {
                    let len = match unknown {
                        true => BLOCK,
                        false => (size - offset).min(BLOCK as u64) as usize,
                    };
                    let request = self.client.read(&handle, offset, len)?;
                    under_way.push_back((offset, len, request));
                    offset += len as u64;
                    if unknown {
                        break;
                    }
                }
                let Some((start, len, request)) = under_way.pop_front() else {
                    return Ok(());
                };
                let mut got = 0;
                let mut answer = request.data()?;
                while let Some(data) = answer {
                    if data.is_empty() || data.len() > len - got {
                        bail!("서버가 잘못된 응답을 보냈습니다");
                    }
                    file.write_all(&data)?;
                    got += data.len();
                    self.advance(data.len() as u64);
                    if got == len {
                        break;
                    }
                    let rest = start + got as u64;
                    answer = self.client.read(&handle, rest, len - got)?.data()?;
                }
                if got < len {
                    if unknown {
                        unknown = false;
                        continue;
                    }
                    bail!("받는 동안 파일이 짧아졌습니다");
                }
            }
        })();
        let closed = self.client.close(handle);
        result?;
        closed?;
        if let Ok(Some((_, modified))) = self.client.stat(remote).map(|a| a.times) {
            // Only a detail; the content has arrived.
            let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(modified.into()));
        }
        file.sync_all()?;
        Ok(())
    }

    // ---- upload ----

    /// Copies a local file or folder into a remote folder.
    pub fn upload(&mut self, local: &Path, into: &str) -> Result<()> {
        let name = local.file_name().context("올릴 수 없는 경로입니다")?;
        let name = name.to_str().context("쓸 수 없는 이름입니다")?;
        let meta = fs::metadata(local).with_context(|| local.display().to_string())?;
        let mut steps = vec![Step {
            from: local.to_owned(),
            to: join(into, name),
            size: meta.len(),
            is_dir: meta.is_dir(),
        }];
        let mut next = 0;
        while let Some(step) = steps.get(next) {
            next += 1;
            if !step.is_dir {
                self.progress.total.fetch_add(step.size, Ordering::Relaxed);
                continue;
            }
            self.check()?;
            let (from, to) = (step.from.clone(), step.to.clone());
            for entry in fs::read_dir(&from).with_context(|| from.display().to_string())? {
                let entry = entry?;
                let path = entry.path();
                let Ok(name) = entry.file_name().into_string() else {
                    self.skipped
                        .push(format!("{}: 쓸 수 없는 이름", path.display()));
                    continue;
                };
                let link = entry.file_type()?.is_symlink();
                let meta = fs::metadata(&path).ok().filter(|m| !(link && m.is_dir()));
                let Some(meta) = meta else {
                    let note = format!("{}: 폴더나 없는 파일의 링크", path.display());
                    self.skipped.push(note);
                    continue;
                };
                steps.push(Step {
                    from: path,
                    to: join(&to, &name),
                    size: meta.len(),
                    is_dir: meta.is_dir(),
                });
            }
        }
        for step in steps {
            self.check()?;
            if step.is_dir {
                match optional(self.client.stat(&step.to))? {
                    Some(attrs) if attrs.file_type() == FileType::Dir => {}
                    Some(_) => bail!("{}: 같은 이름의 파일이 있습니다", step.to),
                    None => self
                        .client
                        .make_dir(&step.to)
                        .with_context(|| step.to.clone())?,
                }
            } else {
                self.upload_file(&step.from, step.to, step.size)
                    .with_context(|| step.from.display().to_string())?;
            }
        }
        Ok(())
    }

    fn upload_file(&mut self, local: &Path, mut to: String, size: u64) -> Result<()> {
        let mut mode = None;
        let mut overwrite = self.always == Some(Choice::Overwrite);
        if let Some(existing) = optional(self.client.lstat(&to))? {
            let name = to.rsplit('/').next().unwrap_or_default().to_owned();
            match self.choose(&name)? {
                Choice::Skip => {
                    self.advance(size);
                    return Ok(());
                }
                Choice::Rename => {
                    let folder = crate::client::parent(&to).to_owned();
                    let mut number = 2;
                    to = loop {
                        let path = join(&folder, &names::numbered(&name, number));
                        if optional(self.client.lstat(&path))?.is_none() {
                            break path;
                        }
                        self.check()?;
                        number += 1;
                    };
                }
                Choice::Overwrite => {
                    let mut existing = existing;
                    if existing.file_type() == FileType::Link {
                        // Replaces what the link points to rather than the link.
                        to = self.client.real_path(&to)?;
                        existing = self.client.stat(&to)?;
                    }
                    if existing.file_type() != FileType::File {
                        bail!("같은 이름의 폴더나 특수 파일이 있습니다");
                    }
                    mode = existing.mode.map(|m| m & 0o7777);
                    overwrite = true;
                }
            }
        }
        let file = File::open(local)?;
        let modified = file.metadata()?.modified().ok().and_then(seconds);
        let mut number = 0;
        let (part, handle) = loop {
            let part = match number {
                0 => format!("{to}.part"),
                n => format!("{to}.{n}.part"),
            };
            if optional(self.client.lstat(&part))?.is_none() {
                let handle = self.client.open(&part, OPEN_NEW)?;
                break (part, handle);
            }
            number += 1;
        };
        let sent = self.send(&handle, file, size);
        let closed = self.client.close(handle);
        let moved = sent.and(closed).and_then(|()| {
            let attrs = Attrs {
                size: None,
                mode,
                times: modified.map(|t| (t, t)),
            };
            if attrs != Attrs::default() {
                // The permissions of a file that is replaced must not be lost silently.
                let set = self.client.set_attrs(&part, &attrs);
                if mode.is_some() {
                    set.context("파일 권한을 유지하지 못했습니다")?;
                }
            }
            // Something may have appeared since the check, unless it was to be replaced.
            match overwrite {
                true => self.client.replace(&part, &to),
                false => self.client.rename(&part, &to),
            }
        });
        if moved.is_err() {
            let _ = self.client.remove_file(&part);
        }
        moved
    }

    fn send(&self, handle: &crate::client::Handle, mut file: File, size: u64) -> Result<()> {
        let mut under_way = VecDeque::new();
        let mut offset = 0;
        let mut block = vec![0; BLOCK];
        loop {
            self.check()?;
            let len = file.read(&mut block)?;
            if len == 0 {
                break;
            }
            under_way.push_back((len, self.client.write(handle, offset, &block[..len])?));
            offset += len as u64;
            if under_way.len() >= WINDOW
                && let Some((len, request)) = under_way.pop_front()
            {
                request.ok()?;
                self.advance(len as u64);
            }
        }
        for (len, request) in under_way {
            request.ok()?;
            self.advance(len as u64);
        }
        // Otherwise half of a file would pass for all of it.
        if offset < size {
            bail!("올리는 동안 파일이 짧아졌습니다");
        }
        Ok(())
    }
}

fn seconds(time: SystemTime) -> Option<u32> {
    let since = time.duration_since(UNIX_EPOCH).ok()?;
    since.as_secs().try_into().ok()
}

fn local_part(to: &Path) -> Result<(PathBuf, File)> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let mut number = 0;
    loop {
        let part = to.with_file_name(match number {
            0 => format!("{name}.part"),
            n => format!("{name}.{n}.part"),
        });
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(file) => return Ok((part, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(e) => return Err(e).with_context(|| part.display().to_string()),
        }
    }
}

/// Deletes a remote file, or a folder with everything in it. Links are removed, not followed.
pub fn delete_remote(client: &Client, path: &str) -> Result<()> {
    let attrs = client.lstat(path).with_context(|| path.to_owned())?;
    if attrs.file_type() != FileType::Dir {
        return client.remove_file(path).with_context(|| path.to_owned());
    }
    let mut folders = vec![path.to_owned()];
    let mut next = 0;
    while let Some(folder) = folders.get(next).cloned() {
        next += 1;
        let (entries, unusable) = client.list(&folder).with_context(|| folder.clone())?;
        if unusable > 0 {
            bail!("{folder}: 이름을 읽을 수 없는 파일이 있어 지우지 못했습니다");
        }
        for entry in entries {
            let path = join(&folder, &entry.name);
            // Not every server says in a listing what an entry is.
            let attrs = match entry.attrs.mode {
                Some(_) => entry.attrs,
                None => client.lstat(&path)?,
            };
            if attrs.file_type() == FileType::Dir {
                folders.push(path);
            } else {
                client.remove_file(&path).with_context(|| path.clone())?;
            }
        }
    }
    for folder in folders.iter().rev() {
        client.remove_dir(folder).with_context(|| folder.clone())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::serve;

    fn content(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn never(name: &str) -> Option<(Choice, bool)> {
        panic!("asked about {name}")
    }

    #[test]
    fn folders_make_the_round_trip() {
        let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tree = pc.path().join("나무");
        fs::create_dir_all(tree.join("가지/빈 폴더")).unwrap();
        // Around the block size, and more than one window.
        let sizes = [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, BLOCK * (WINDOW + 3) + 5];
        for size in sizes {
            fs::write(tree.join(format!("가지/{size}.bin")), content(size)).unwrap();
        }
        let client = serve(server.path(), &[], usize::MAX);
        let (cancel, up, down) = (
            AtomicBool::new(false),
            Progress::default(),
            Progress::default(),
        );
        Copier::new(&client, &cancel, &up, &mut never)
            .upload(&tree, "/")
            .unwrap();
        let back = tempfile::tempdir().unwrap();
        Copier::new(&client, &cancel, &down, &mut never)
            .download("/나무", back.path())
            .unwrap();
        let total = sizes.iter().sum::<usize>() as u64;
        for progress in [up, down] {
            assert_eq!(progress.total.into_inner(), total);
            assert_eq!(progress.done.into_inner(), total);
        }
        let copy = back.path().join("나무/가지");
        assert_eq!(names(&copy).len(), sizes.len() + 1);
        for size in sizes {
            let path = copy.join(format!("{size}.bin"));
            assert!(fs::read(&path).unwrap() == content(size), "{size}");
            let modified = fs::metadata(path).unwrap().modified().unwrap();
            assert_eq!(seconds(modified), Some(1_700_000_000));
        }

        delete_remote(&client, "/나무").unwrap();
        assert!(names(server.path()).is_empty());
    }

    #[test]
    fn existing_files_are_asked_about() {
        for upload in [false, true] {
            let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (from, to) = match upload {
                true => (pc.path(), server.path()),
                false => (server.path(), pc.path()),
            };
            let client = serve(server.path(), &[], usize::MAX);
            let copy = |answer: Option<(Choice, bool)>| {
                fs::write(from.join("a.txt"), "new").unwrap();
                fs::write(to.join("a.txt"), "old").unwrap();
                let (cancel, progress) = (AtomicBool::new(false), Progress::default());
                let mut ask = |name: &str| {
                    assert_eq!(name, "a.txt");
                    answer
                };
                let mut copier = Copier::new(&client, &cancel, &progress, &mut ask);
                match upload {
                    true => copier.upload(&from.join("a.txt"), "/"),
                    false => copier.download("/a.txt", to),
                }
            };
            let read = |name: &str| fs::read_to_string(to.join(name)).unwrap();

            assert!(copy(None).unwrap_err().is::<Cancelled>());
            copy(Some((Choice::Skip, false))).unwrap();
            assert_eq!((names(to).len(), read("a.txt").as_str()), (1, "old"));
            copy(Some((Choice::Rename, false))).unwrap();
            copy(Some((Choice::Rename, false))).unwrap();
            assert_eq!(names(to), ["a (2).txt", "a (3).txt", "a.txt"]);
            assert_eq!(
                (read("a.txt").as_str(), read("a (3).txt").as_str()),
                ("old", "new")
            );
            copy(Some((Choice::Overwrite, true))).unwrap();
            assert_eq!((names(to).len(), read("a.txt").as_str()), (3, "new"));
        }
    }

    #[test]
    fn an_interrupted_copy_leaves_the_old_file() {
        let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(server.path().join("a"), content(BLOCK * 200)).unwrap();
        fs::write(pc.path().join("a"), "old").unwrap();
        let mut overwrite = |_: &str| Some((Choice::Overwrite, false));

        // The server hangs up in the middle.
        let client = serve(server.path(), &[], 60);
        let (cancel, progress) = (AtomicBool::new(false), Progress::default());
        let error = Copier::new(&client, &cancel, &progress, &mut overwrite)
            .download("/a", pc.path())
            .unwrap_err();
        assert!(format!("{error:#}").contains("끊겼"), "{error:#}");
        assert!(progress.done.into_inner() > 0);
        assert_eq!(names(pc.path()), ["a"]);
        assert_eq!(fs::read(pc.path().join("a")).unwrap(), b"old");
        assert!(client.is_closed());

        // The user cancels, after the question.
        let client = serve(server.path(), &[], usize::MAX);
        let (cancel, progress) = (AtomicBool::new(false), Progress::default());
        let mut then_cancel = |_: &str| {
            cancel.store(true, Ordering::Relaxed);
            Some((Choice::Overwrite, false))
        };
        let error = Copier::new(&client, &cancel, &progress, &mut then_cancel)
            .download("/a", pc.path())
            .unwrap_err();
        assert!(error.downcast_ref::<Cancelled>().is_some());
        fs::write(pc.path().join("b"), content(BLOCK * 200)).unwrap();
        fs::write(server.path().join("b"), "old").unwrap();
        cancel.store(false, Ordering::Relaxed);
        let mut then_cancel = |_: &str| {
            cancel.store(true, Ordering::Relaxed);
            Some((Choice::Overwrite, false))
        };
        Copier::new(&client, &cancel, &progress, &mut then_cancel)
            .upload(&pc.path().join("b"), "/")
            .unwrap_err();
        assert_eq!(names(pc.path()), ["a", "b"]);
        assert_eq!(names(server.path()), ["a", "b"]);
        assert_eq!(fs::read(server.path().join("b")).unwrap(), b"old");
    }

    #[test]
    fn a_file_that_shrinks_is_not_replaced_by_its_rest() {
        let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(server.path().join("a"), "old").unwrap();
        fs::write(pc.path().join("a"), content(BLOCK * 3)).unwrap();
        let client = serve(server.path(), &[], usize::MAX);
        let (cancel, progress) = (AtomicBool::new(false), Progress::default());
        // By the time of the question the size is known.
        let mut ask = |_: &str| {
            fs::write(pc.path().join("a"), "short").unwrap();
            Some((Choice::Overwrite, false))
        };
        let error = Copier::new(&client, &cancel, &progress, &mut ask)
            .upload(&pc.path().join("a"), "/")
            .unwrap_err();
        assert!(format!("{error:#}").contains("짧아졌"), "{error:#}");
        assert_eq!(names(server.path()), ["a"]);
        assert_eq!(fs::read(server.path().join("a")).unwrap(), b"old");
    }

    #[test]
    fn hostile_names_are_left_out() {
        let (server, pc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir(server.path().join("d")).unwrap();
        fs::write(server.path().join("d/good"), "x").unwrap();
        let bad: &[&[u8]] = &[br"..\evil", b"../evil", b"C:evil", b"NUL", b"a:stream"];
        let client = serve(server.path(), bad, usize::MAX);
        let (cancel, progress) = (AtomicBool::new(false), Progress::default());
        let mut ask = never;
        let mut copier = Copier::new(&client, &cancel, &progress, &mut ask);
        copier.download("/d", pc.path()).unwrap();
        assert_eq!(copier.skipped.len(), 5, "{:?}", copier.skipped);
        assert_eq!(names(pc.path()), ["d"]);
        assert_eq!(names(&pc.path().join("d")), ["good"]);
    }
}
