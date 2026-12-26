//! Unix staging and recovery. Only operate inside managed destination directories.
use rustix::fs::{AtFlags, FileType, Mode, OFlags, fstat, mkdirat, openat, statat, unlinkat};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
};

fn basename(destination: &Path) -> &[u8] {
    // Do not normalize a trailing slash or "/." into a valid filename.
    destination
        .as_os_str()
        .as_bytes()
        .rsplit(|b| *b == b'/')
        .next()
        .unwrap()
}

pub(super) fn existing(parent: &File, destination: &Path) -> Result<Option<fs::Metadata>, String> {
    let name = basename(destination);
    let info = match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(info) => info,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(e) => return Err(super::error(e.into())),
    };
    if !FileType::from_raw_mode(info.st_mode).is_file() {
        return Err("write-file error: expected regular file".into());
    }
    // Check write permission on the same file we inspected, without truncation.
    let file = openat(
        parent,
        name,
        OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| super::error(e.into()))?;
    let opened = fstat(&file).map_err(|e| super::error(e.into()))?;
    if opened.st_nlink != 1 || opened.st_dev != info.st_dev || opened.st_ino != info.st_ino {
        return Err("write-file error: linked or changed file".into());
    }
    File::from(file).metadata().map(Some).map_err(super::error)
}

mod registry;
pub(crate) use registry::startup;

const PREFIX: &str = ".dlisp-write-";
const RANDOM: usize = 24;

// Keep an exclusive lock until the rename and cleanup finish. After a crash
// the kernel releases it even if the writer's PID gets reused.
struct Slot {
    parent: File,
    directory: String,
    data: String,
    lock: File,
    watcher: Option<Child>,
    record: Option<registry::Record>,
}

impl Slot {
    fn open(parent: &File, directory: &str) -> io::Result<File> {
        Ok(File::from(openat(
            parent,
            directory,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    fn validate(
        lock: &File,
        parent: &File,
        directory: &str,
        expected: Option<(u64, u64)>,
    ) -> io::Result<rustix::fs::Stat> {
        use std::os::unix::fs::MetadataExt;
        let info = fstat(lock)?;
        let path = statat(parent, directory, AtFlags::SYMLINK_NOFOLLOW)?;
        if info.st_uid != unsafe { libc::geteuid() }
            || info.st_mode & 0o777 != 0o700
            || info.st_dev != path.st_dev
            || info.st_ino != path.st_ino
            || info.st_nlink == 0
        {
            return Err(io::Error::other("invalid staging directory"));
        }
        if let Some(expected) = expected {
            let meta = lock.metadata()?;
            if (meta.dev(), meta.ino()) != expected {
                return Err(io::Error::other("staging directory changed"));
            }
        }
        Ok(info)
    }

    fn lock(parent: &File, directory: &str, expected: Option<(u64, u64)>) -> io::Result<Self> {
        let lock = Self::open(parent, directory)?;
        lock.try_lock()?;
        let info = Self::validate(&lock, parent, directory, expected)?;
        let data = format!("data-{}", info.st_ino);
        Ok(Self {
            parent: parent.try_clone()?,
            directory: directory.into(),
            data,
            lock,
            watcher: None,
            record: None,
        })
    }

    // The guard has a private pipe and a pinned cwd. Its only arguments
    // are generated basenames, never Lisp input. Keep it outside the
    // writer's process group. Neither fork-time Rust code nor signal
    // handlers in the writer can safely do this job after SIGKILL.
    fn watch(&mut self) -> io::Result<()> {
        let dir = rustix::io::fcntl_dupfd_cloexec(&self.lock, 3)?;
        let fd = dir.as_raw_fd();
        let mut command = Command::new("/bin/sh");
        // SAFETY: fchdir is async-signal-safe. The duplicated descriptor
        // stays live until spawn returns and closes automatically on exec.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        let mut child = command
            .env_clear()
            .process_group(0)
            .args([
                "-c",
                r#"
                [ -x /bin/rm ] && [ -x /bin/rmdir ] || exit 1
                printf R || exit 1
                IFS= read -r line
                [ . -ef "../$1" ] || exit 0
                if [ -f "$2" ] && [ ! -L "$2" ]; then /bin/rm -f "$2"; fi
                /bin/rmdir "../$1"
            "#,
                "dlisp-cleanup",
            ])
            .arg(&self.directory)
            .arg(&self.data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // Do not expose any data until the watcher is running. On normal
        // completion Drop removes the slot first and wait() closes stdin.
        let mut ready = [0];
        let mut stdout = child.stdout.take().unwrap();
        if stdout.read_exact(&mut ready).is_err() || ready[0] != b'R' {
            let _ = child.wait();
            return Err(io::Error::other("cannot start temporary file watcher"));
        }
        self.watcher = Some(child);
        Ok(())
    }

    fn create(parent: &File, path: &Path) -> io::Result<Self> {
        loop {
            let suffix: String = (0..RANDOM).map(|_| fastrand::alphanumeric()).collect();
            let directory = format!("{PREFIX}{suffix}");
            match mkdirat(parent, directory.as_str(), Mode::RWXU) {
                Ok(()) => (),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
            match Self::lock(parent, &directory, None) {
                Ok(mut slot) => {
                    slot.record = registry::record(&slot, path).ok();
                    slot.watch()?;
                    return Ok(slot);
                }
                // A concurrent recovery may have claimed the empty directory.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(e) => {
                    let _ = unlinkat(parent, directory.as_str(), AtFlags::REMOVEDIR);
                    return Err(e);
                }
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Never recurse into an unknown directory or follow a symlink.
        if statat(&self.lock, self.data.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|m| FileType::from_raw_mode(m.st_mode).is_file() && m.st_nlink == 1)
        {
            let _ = unlinkat(&self.lock, self.data.as_str(), AtFlags::empty());
        }
        if unlinkat(&self.parent, self.directory.as_str(), AtFlags::REMOVEDIR).is_ok()
            && let Some(record) = self.record.take()
        {
            record.remove();
        }
        if let Some(mut child) = self.watcher.take() {
            let _ = child.wait();
        }
    }
}

fn recover(parent: &File) -> Result<(), String> {
    // Write and search permission need not imply read permission.
    let Ok(entries) = rustix::fs::Dir::read_from(parent) else {
        return Ok(());
    };
    let mut cancellation = crate::http_cancel::NativeLoop::default();
    for entry in entries {
        cancellation.step()?;
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if name.strip_prefix(PREFIX).is_some_and(|suffix| {
            suffix.len() == RANDOM && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        }) {
            drop(Slot::lock(parent, name, None));
        }
    }
    Ok(())
}

pub(super) struct Stage {
    pub file: File,
    slot: Option<Slot>,
}

impl Stage {
    pub fn new(parent: &File, path: &Path) -> Result<Self, String> {
        recover(parent)?;
        // During long writes and sync there is no directory entry to leak.
        #[cfg(target_os = "linux")]
        if let Ok(file) = openat(
            parent,
            ".",
            OFlags::WRONLY | OFlags::TMPFILE | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            return Ok(Self {
                file: file.into(),
                slot: None,
            });
        }
        Self::named(parent, path).map_err(super::error)
    }

    fn named(parent: &File, path: &Path) -> io::Result<Self> {
        let slot = Slot::create(parent, path)?;
        let file = File::from(openat(
            &slot.lock,
            slot.data.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        Ok(Self {
            file,
            slot: Some(slot),
        })
    }

    #[cfg(target_os = "linux")]
    fn link(&mut self, parent: &File, path: &Path) -> io::Result<()> {
        use rustix::fs::{CWD, linkat};
        let slot = Slot::create(parent, path)?;
        let name = slot.data.as_str();
        // Older kernels can require privileges for AT_EMPTY_PATH.
        if linkat(&self.file, "", &slot.lock, name, AtFlags::EMPTY_PATH).is_err() {
            let source = format!("/proc/self/fd/{}", self.file.as_raw_fd());
            linkat(CWD, source, &slot.lock, name, AtFlags::SYMLINK_FOLLOW)?;
        }
        self.slot = Some(slot);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn finish(&mut self, parent: &File, path: &Path) -> Result<(), String> {
        if self.slot.is_none() {
            self.link(parent, path).map_err(super::error)?;
        }
        Ok(())
    }

    pub fn publish(
        self,
        parent: &File,
        destination: &Path,
        mut sync_dir: impl FnMut(&File) -> io::Result<()>,
    ) -> Result<(), String> {
        let name = basename(destination);
        let slot = self.slot.unwrap();
        rustix::fs::renameat(&slot.lock, slot.data.as_str(), parent, name)
            .map_err(|e| super::error(e.into()))?;

        // The file was synced before publication. Persist both sides of
        // the rename and removal of the staging directory. Always attempt
        // the destination barrier, even if the source sync failed.
        let source = sync_dir(&slot.lock);
        drop(slot);
        let target = sync_dir(parent);
        target.and(source).map_err(|e| {
            format!("write-file error: file replaced but durability not confirmed: {e}")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        process::Command,
        time::{Duration, Instant},
    };
    use std::{
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::PathBuf,
    };

    #[test]
    fn sync_both_directories_after_rename_and_report_post_commit_failures() {
        for fail_at in [None, Some(0), Some(1)] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("target");
            fs::write(&path, "old").unwrap();
            let prepared =
                super::super::prepare(path.to_str().unwrap().into(), "new".into()).unwrap();
            let source = prepared
                .stage
                .slot
                .as_ref()
                .unwrap()
                .lock
                .metadata()
                .unwrap()
                .ino();
            let mut calls = Vec::new();
            let result = prepared.stage.publish(&prepared.parent, &path, |dir| {
                assert_eq!(fs::read_to_string(&path).unwrap(), "new");
                calls.push(dir.metadata()?.ino());
                if fail_at == Some(calls.len() - 1) {
                    return Err(io::Error::other("sync failed"));
                }
                dir.sync_all()
            });
            assert_eq!(calls, [source, root.path().metadata().unwrap().ino()]);
            if fail_at.is_some() {
                assert!(
                    result
                        .unwrap_err()
                        .contains("file replaced but durability not confirmed")
                );
            } else {
                result.unwrap();
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), "new");
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn startup_after_both_processes_are_killed() {
        const CHILD: &str = "DLISP_DOUBLE_KILL_TEST";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            if root.join("ready").exists() {
                startup();
                return;
            }
            let path = root.join("data");
            let parent = File::open(&path).unwrap();
            let mut staged = Stage::named(&parent, &path).unwrap();
            staged.file.write_all(b"incomplete").unwrap();
            let guard = staged.slot.as_mut().unwrap().watcher.as_mut().unwrap();
            guard.kill().unwrap();
            guard.wait().unwrap();
            fs::write(root.join("ready"), "ready").unwrap();
            std::thread::sleep(Duration::from_secs(15));
            panic!("writer not killed");
        }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        fs::create_dir(&path).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "io::atomic::stage::tests::startup_after_both_processes_are_killed",
        ])
        .env(CHILD, root.path())
        .env("HOME", root.path())
        .env("XDG_STATE_HOME", root.path().join("old"));
        let mut writer = cmd.spawn().unwrap();
        let start = Instant::now();
        while !root.path().join("ready").exists() {
            assert!(writer.try_wait().unwrap().is_none());
            if start.elapsed() > Duration::from_secs(10) {
                let _ = writer.kill();
                let _ = writer.wait();
                panic!("writer did not stage");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        writer.kill().unwrap();
        writer.wait().unwrap();
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        let records = |base: &str| {
            fs::read_dir(root.path().join(base).join("dlisp/pending-writes"))
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), fs::read_link(entry.path()).unwrap())
                })
                .collect::<Vec<_>>()
        };
        let original = records("old");
        assert_eq!(original.len(), 1);
        assert_eq!(original[0].1, path.canonicalize().unwrap());
        assert_eq!(records(".local/state"), original);
        fs::rename(root.path().join("old"), root.path().join("moved")).unwrap();
        cmd.env("XDG_STATE_HOME", root.path().join("new"))
            .env_remove("DLISP_RECOVERY_STATE_DIRS");

        // An empty directory occupying the same path must not invalidate
        // the only accessible record for the temporarily absent parent.
        let saved = root.path().join("saved");
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(cmd.status().unwrap().success());
        assert_eq!(records(".local/state"), original);
        fs::remove_dir(&path).unwrap();
        fs::rename(saved, &path).unwrap();

        assert!(cmd.status().unwrap().success());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        assert!(records(".local/state").is_empty());
        cmd.env("DLISP_RECOVERY_STATE_DIRS", root.path().join("moved"));
        assert!(cmd.status().unwrap().success());
        assert!(records("moved").is_empty());
    }

    #[test]
    fn killed_writer_cleanup() {
        const CHILD: &str = "DLISP_TEST_KILLED_WRITER";
        if let Some(path) = std::env::var_os(CHILD) {
            let root = PathBuf::from(path);
            let parent = File::open(root.join("writes")).unwrap();
            let mut normal = Stage::new(&parent, &root.join("writes")).unwrap();
            normal.file.write_all(b"in progress").unwrap();
            let mut fallback = Stage::named(&parent, &root.join("writes")).unwrap();
            fallback.file.write_all(b"fallback").unwrap();
            let anonymous = normal.slot.is_none();
            #[cfg(target_os = "linux")]
            if anonymous {
                let mut publishing = Stage::new(&parent, &root.join("writes")).unwrap();
                publishing.link(&parent, &root.join("writes")).unwrap();
                fs::write(root.join("ready"), "anonymous").unwrap();
                std::thread::sleep(Duration::from_secs(20));
                panic!("child not killed");
            }
            assert!(!anonymous);
            fs::write(root.join("ready"), "named").unwrap();
            std::thread::sleep(Duration::from_secs(20));
            panic!("child not killed");
        }

        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("writes");
        fs::create_dir(&parent).unwrap();
        let target = parent.join("target");
        fs::write(&target, "old").unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "io::atomic::stage::tests::killed_writer_cleanup"])
            .env(CHILD, root.path())
            .env("HOME", root.path())
            .env("XDG_STATE_HOME", root.path())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !root.path().join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none());
            if start.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("writer did not stage");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        recover(&File::open(&parent).unwrap()).unwrap();
        let count = || fs::read_dir(&parent).unwrap().count();
        let live = count();
        child.kill().unwrap();
        child.wait().unwrap();
        // Original, named fallback, and either the transient publication
        // link or the normal named file on a filesystem without O_TMPFILE.
        assert_eq!(live, 3);
        // No later dlisp write (or explicit recovery) may be necessary.
        let start = Instant::now();
        while count() != 1 {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "staging files survived SIGKILL"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    }

    #[test]
    fn recovery_still_handles_orphans_if_watcher_also_dies() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent
            .path()
            .join(format!("{PREFIX}{}", "c".repeat(RANDOM)));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            dir.join(format!("data-{}", dir.metadata().unwrap().ino())),
            "orphan",
        )
        .unwrap();
        super::super::write(
            parent.path().join("next").to_str().unwrap().into(),
            "new".into(),
        )
        .unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn recovery_skips_unrelated_files_and_links() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let unrelated = path.join(format!("{PREFIX}{}", "a".repeat(RANDOM)));
        fs::create_dir(&unrelated).unwrap();
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o700)).unwrap();
        let data = unrelated.join("other");
        fs::write(&data, "keep").unwrap();
        std::os::unix::fs::symlink(
            &data,
            unrelated.join(format!("data-{}", unrelated.metadata().unwrap().ino())),
        )
        .unwrap();
        let alias = path.join(format!("{PREFIX}{}", "b".repeat(RANDOM)));
        std::os::unix::fs::symlink(&unrelated, &alias).unwrap();
        recover(&File::open(path).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(data).unwrap(), "keep");
        assert!(alias.is_symlink());
        assert_eq!(fs::read_dir(unrelated).unwrap().count(), 2);
    }
}
