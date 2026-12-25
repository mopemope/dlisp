//! An atomic symlink per named slot. Never follow a record for deletion:
//! lock and verify the original slot before reusing normal cleanup.
use super::{PREFIX, RANDOM, Slot};
use rustix::fs::{AtFlags, Mode, OFlags, openat, readlinkat, symlinkat, unlinkat};
use std::{
    env,
    fs::{self, File},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

fn registry(create: bool) -> io::Result<File> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })
        .ok_or_else(|| io::Error::other("no state directory"))?;
    let path = base.join("dlisp/pending-writes");
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
    }
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let m = dir.metadata()?;
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o777 != 0o700 {
        return Err(io::Error::other("invalid recovery directory"));
    }
    Ok(dir)
}

pub(super) struct Record {
    dir: File,
    key: String,
}

impl Record {
    pub(super) fn remove(self) {
        let _ = unlinkat(&self.dir, self.key.as_str(), AtFlags::empty());
    }
}

pub(super) fn record(slot: &Slot, path: &Path) -> io::Result<Record> {
    let dir = registry(true)?;
    let parent = fs::canonicalize(path)?;
    let current = parent.metadata()?;
    let pinned = slot.parent.metadata()?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(io::Error::other("parent changed"));
    }
    let info = slot.lock.metadata()?;
    let key = format!("{}-{}-{}", info.dev(), info.ino(), slot.directory);
    symlinkat(&parent, &dir, key.as_str())?;
    Ok(Record { dir, key })
}

fn recover(dir: &File, key: &str) -> io::Result<()> {
    let mut parts = key.splitn(3, '-');
    let Some(dev) = parts.next().and_then(|s| s.parse().ok()) else {
        return Ok(());
    };
    let Some(ino) = parts.next().and_then(|s| s.parse().ok()) else {
        return Ok(());
    };
    let Some(name) = parts.next() else {
        return Ok(());
    };
    if !name
        .strip_prefix(PREFIX)
        .is_some_and(|s| s.len() == RANDOM && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Ok(());
    }
    let path = readlinkat(dir, key, Vec::new())?;
    let path = Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()));
    if !path.is_absolute() {
        return Ok(());
    }
    let parent = File::from(openat(
        rustix::fs::CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    match Slot::lock(&parent, name, Some((dev, ino))) {
        Ok(mut slot) => {
            slot.record = Some(Record {
                dir: dir.try_clone()?,
                key: key.into(),
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => unlinkat(dir, key, AtFlags::empty())?,
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) fn startup() {
    let Ok(dir) = registry(false) else { return };
    let Ok(entries) = rustix::fs::Dir::read_from(&dir) else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else { break };
        if let Ok(key) = entry.file_name().to_str() {
            let _ = recover(&dir, key);
        }
    }
}
