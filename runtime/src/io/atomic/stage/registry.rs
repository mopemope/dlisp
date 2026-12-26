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

// Keep an independent recovery record across XDG state migrations.
fn bases() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for (name, suffix) in [("XDG_STATE_HOME", ""), ("HOME", ".local/state")] {
        if let Some(base) = env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            paths.push(base.join(suffix));
        }
    }
    paths.dedup();
    paths
}

fn registry(base: &Path, create: bool) -> io::Result<File> {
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
    dirs: Vec<File>,
    key: String,
}

impl Record {
    pub(super) fn remove(self) {
        for dir in self.dirs {
            let _ = unlinkat(&dir, self.key.as_str(), AtFlags::empty());
        }
    }
}

pub(super) fn record(slot: &Slot, path: &Path) -> io::Result<Record> {
    let parent = fs::canonicalize(path)?;
    let current = parent.metadata()?;
    let pinned = slot.parent.metadata()?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(io::Error::other("parent changed"));
    }
    let info = slot.lock.metadata()?;
    let key = format!(
        "{}-{}-p{}-{}",
        info.dev(),
        info.ino(),
        pinned.ino(),
        slot.directory
    );
    let dirs = bases()
        .into_iter()
        .filter_map(|base| {
            let dir = registry(&base, true).ok()?;
            symlinkat(&parent, &dir, key.as_str()).ok()?;
            Some(dir)
        })
        .collect();
    Ok(Record { dirs, key })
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
    // Earlier keys have no parent inode, only the slot device and inode.
    let (parent_ino, name) = if let Some(tagged) = name.strip_prefix('p') {
        let Some((ino, name)) = tagged.split_once('-') else {
            return Ok(());
        };
        let Ok(ino) = ino.parse::<u64>() else {
            return Ok(());
        };
        (Some(ino), name)
    } else {
        (None, name)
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
    // A temporarily unmounted or replaced directory can still open at
    // this path. ENOENT there says nothing about the original slot.
    let info = parent.metadata()?;
    if info.dev() != dev || parent_ino.is_some_and(|ino| info.ino() != ino) {
        return Ok(());
    }
    match Slot::lock(&parent, name, Some((dev, ino))) {
        Ok(mut slot) => {
            slot.record = Some(Record {
                dirs: vec![dir.try_clone()?],
                key: key.into(),
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => unlinkat(dir, key, AtFlags::empty())?,
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) fn startup() {
    let mut paths = bases();
    if let Some(previous) = env::var_os("DLISP_RECOVERY_STATE_DIRS") {
        paths.extend(env::split_paths(&previous).filter(|p| p.is_absolute()));
    }
    for base in paths {
        scan(&base);
    }
}

fn scan(base: &Path) {
    let Ok(dir) = registry(base, false) else {
        return;
    };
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
