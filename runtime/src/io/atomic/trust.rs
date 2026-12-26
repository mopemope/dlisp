//! Restrict atomic writers to explicitly approved block devices.
use std::env;

const DEVICES: &str = "DLISP_TRUSTED_WRITE_DEVICES";
const REGISTRY: &str = "DLISP_TRUSTED_WRITE_REGISTRY";

pub(in crate::io) fn enabled() -> bool {
    env::var_os(DEVICES).is_some() || env::var_os(REGISTRY).is_some()
}

#[cfg(unix)]
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

#[cfg(unix)]
fn matches_device(path: &Path, dev: u64) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|node| node.file_type().is_block_device() && node.rdev() == dev)
}

#[cfg(unix)]
fn registered(path: &Path, dev: u64) -> Option<fs::File> {
    use std::io::Read;
    const LIMIT: u64 = 1024 * 1024;
    if !path.is_absolute() {
        return None;
    }
    // The lab agent locks this directory exclusively while changing
    // registration. Lock before opening the replaceable registry inode.
    let guard = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path.parent()?)
        .ok()?;
    guard.try_lock_shared().ok()?;
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file()
        || info.mode() & 0o077 != 0
        || info.uid() != unsafe { libc::geteuid() }
        || info.dev() == dev
    {
        return None;
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > LIMIT {
        return None;
    }
    let registry: serde_json::Value = serde_json::from_slice(&data).ok()?;
    let machine = fs::read_to_string("/etc/machine-id").ok()?;
    if machine.trim().len() != 32 || registry.get("machine")?.as_str()? != machine.trim() {
        return None;
    }
    let trusted = registry.get("trusted")?.as_object()?;
    let pending = registry.get("pending")?.as_object()?;
    let valid = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains('/');
    trusted
        .iter()
        .any(|(volume, id)| {
            valid(volume)
                && !pending.contains_key(volume)
                && matches_device(&Path::new("/dev/disk/by-uuid").join(volume), dev)
                && id.as_str().is_some_and(|id| {
                    valid(id) && matches_device(&Path::new("/dev/disk/by-id").join(id), dev)
                })
        })
        .then_some(guard)
}

#[cfg(unix)]
pub(super) fn check(parent: &fs::File) -> Result<Option<fs::File>, String> {
    if !enabled() {
        return Ok(None);
    }
    // Use the pinned directory. An explicit list can narrow but never
    // override a registry exclusion.
    let dev = parent.metadata().map_err(super::error)?.dev();
    if let Some(devices) = env::var_os(DEVICES)
        && !env::split_paths(&devices).any(|p| matches_device(&p, dev))
    {
        return Err("write-file error: untrusted storage".into());
    }
    env::var_os(REGISTRY)
        .map(|path| {
            registered(Path::new(&path), dev)
                .ok_or_else(|| "write-file error: untrusted storage".to_string())
        })
        .transpose()
}
