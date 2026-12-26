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

fn record_key(dev: u64, ino: u64, parent_ino: u64, name: &str) -> String {
    format!("{dev}-{ino}-p{parent_ino}-{name}")
}

pub(super) fn record(slot: &Slot, path: &Path) -> io::Result<Record> {
    let parent = fs::canonicalize(path)?;
    let current = parent.metadata()?;
    let pinned = slot.parent.metadata()?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(io::Error::other("parent changed"));
    }
    let info = slot.lock.metadata()?;
    let key = record_key(info.dev(), info.ino(), pinned.ino(), &slot.directory);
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

// Upgrade in place, including records of active writers. Never move or
// remove the staged data here. Slot::lock rechecks identity before cleanup.
fn migrate(dir: &File, old: &str, new: &str, path: &Path) -> io::Result<()> {
    match symlinkat(path, dir, new) {
        Ok(()) => {}
        // Another startup or an interrupted upgrade may have added it.
        Err(rustix::io::Errno::EXIST)
            if readlinkat(dir, new, Vec::new())?.as_bytes() == path.as_os_str().as_bytes() => {}
        Err(e) => return Err(e.into()),
    }
    dir.sync_all()?;
    unlinkat(dir, old, AtFlags::empty())?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Pass {
    Migrate,
    Recover,
}

fn process_record(dir: &File, key: &str, pass: Pass) -> io::Result<()> {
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
    if matches!(pass, Pass::Migrate) && parent_ino.is_some() {
        return Ok(());
    }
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
    if matches!(pass, Pass::Migrate) {
        let slot = Slot::open(&parent, name)?;
        Slot::validate(&slot, &parent, name, Some((dev, ino)))?;
        let upgraded = record_key(dev, ino, info.ino(), name);
        return migrate(dir, key, &upgraded, path);
    }

    // If migration failed, e.g. on a read-only registry, the original
    // record is still sufficient for normal locked cleanup.
    match Slot::lock(&parent, name, Some((dev, ino))) {
        Ok(mut slot) => {
            slot.record = Some(Record {
                dirs: vec![dir.try_clone()?],
                key: key.into(),
            })
        }
        // Only a new record can prove that this is the original parent.
        Err(e) if e.kind() == io::ErrorKind::NotFound && parent_ino.is_some() => {
            unlinkat(dir, key, AtFlags::empty())?
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) fn startup() {
    let mut paths = bases();
    if let Some(previous) = env::var_os("DLISP_RECOVERY_STATE_DIRS") {
        paths.extend(env::split_paths(&previous).filter(|p| p.is_absolute()));
    }
    // Validate every legacy copy while the slot still exists, even when
    // a new record is enumerated first or the copies span registries.
    for pass in [Pass::Migrate, Pass::Recover] {
        for base in &paths {
            scan(base, pass);
        }
    }
}

fn scan(base: &Path, pass: Pass) {
    let Ok(dir) = registry(base, false) else {
        return;
    };
    let Ok(entries) = rustix::fs::Dir::read_from(&dir) else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else { break };
        if let Ok(key) = entry.file_name().to_str() {
            let _ = process_record(&dir, key, pass);
        }
    }
}
