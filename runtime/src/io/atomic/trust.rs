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
    ops::Range,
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
pub(super) struct Guard {
    _lock: fs::File,
    valid: Range<u64>,
}

#[cfg(unix)]
impl Guard {
    pub(super) fn check_time(&self) -> Result<(), String> {
        if now().is_some_and(|time| self.valid.contains(&time)) {
            Ok(())
        } else {
            Err("write-file error: untrusted storage".into())
        }
    }
}

#[cfg(unix)]
fn now() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

// Older records without a schedule remain valid until the first due probe.
#[cfg(unix)]
fn validity(registry: &serde_json::Value, volume: &str) -> Option<Range<u64>> {
    if let Some(expired) = registry.get("expired")
        && expired.as_object()?.contains_key(volume)
    {
        return None;
    }
    let Some(periods) = registry.get("revalidate_days") else {
        return Some(0..u64::MAX);
    };
    let Some(days) = periods.as_object()?.get(volume) else {
        return Some(0..u64::MAX);
    };
    let days @ 1..=3650 = days.as_u64()? else {
        return None;
    };
    let at = registry.get("verified_at")?.get(volume)?.as_u64()?;
    let end = at.checked_add(days * 86_400)?;
    (at != 0).then_some(at..end)
}

#[cfg(unix)]
fn registered(path: &Path, dev: u64) -> Option<Guard> {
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
    for (volume, id) in trusted {
        if valid(volume)
            && !pending.contains_key(volume)
            && let Some(range) = validity(&registry, volume)
            && matches_device(&Path::new("/dev/disk/by-uuid").join(volume), dev)
            && id.as_str().is_some_and(|id| {
                valid(id) && matches_device(&Path::new("/dev/disk/by-id").join(id), dev)
            })
            && range.contains(&now()?)
        {
            return Some(Guard {
                _lock: guard,
                valid: range,
            });
        }
    }
    None
}

#[cfg(unix)]
pub(super) fn check(parent: &fs::File) -> Result<Option<Guard>, String> {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    fn current(registry: &serde_json::Value, volume: &str, time: u64) -> bool {
        validity(registry, volume).is_some_and(|range| range.contains(&time))
    }

    #[test]
    fn expired_after_worker_finished_never_publishes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "old").unwrap();
        let mut prepared =
            super::super::prepare(target.to_str().unwrap().into(), "new".into()).unwrap();
        prepared.registry_guard = Some(Guard {
            _lock: fs::File::open(dir.path()).unwrap(),
            valid: 1..2,
        });
        assert_eq!(
            prepared.commit().unwrap_err(),
            "write-file error: untrusted storage"
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn deadline_is_exclusive_and_malformed_schedules_deny() {
        let mut registry = json!({"verified_at":{"disk":100},"revalidate_days":{"disk":1}});
        assert!(current(&registry, "disk", 86499));
        assert!(!current(&registry, "disk", 86500));
        assert!(!current(&registry, "disk", 99));
        assert!(current(&registry, "other", 86500));
        assert!(current(&json!({}), "legacy", 1));
        registry["expired"] = json!({"disk": "device"});
        assert!(!current(&registry, "disk", 100));
        for days in [json!(null), json!("1"), json!(0), json!(3651), json!(-1)] {
            assert!(!current(
                &json!({"verified_at":{"disk":1},"revalidate_days":{"disk":days}}),
                "disk",
                5
            ));
        }
        assert!(!current(
            &json!({"revalidate_days":{"disk":1}}),
            "disk",
            100
        ));
    }
}
