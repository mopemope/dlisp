//! Unix staging and recovery. Only operate inside managed destination directories.
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const PREFIX: &str = ".dlisp-write-";
const RANDOM: usize = 24;

// Keep an exclusive lock until the rename and cleanup finish. After a crash
// the kernel releases it even if the writer's PID gets reused.
struct Slot {
    directory: PathBuf,
    data: PathBuf,
    _lock: File,
}

impl Slot {
    fn lock(directory: PathBuf) -> io::Result<Self> {
        let lock = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&directory)?;
        lock.try_lock()?;
        let info = lock.metadata()?;
        let path = fs::symlink_metadata(&directory)?;
        if info.uid() != unsafe { libc::geteuid() }
            || info.mode() & 0o777 != 0o700
            || info.dev() != path.dev()
            || info.ino() != path.ino()
            || info.nlink() == 0
        {
            return Err(io::Error::other("invalid staging directory"));
        }
        let data = directory.join(format!("data-{}", info.ino()));
        Ok(Self {
            directory,
            data,
            _lock: lock,
        })
    }

    fn create(parent: &Path) -> io::Result<Self> {
        loop {
            let directory = tempfile::Builder::new()
                .prefix(PREFIX)
                .rand_bytes(RANDOM)
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(parent)?
                .keep();
            match Self::lock(directory.clone()) {
                Ok(slot) => return Ok(slot),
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
                    let _ = fs::remove_dir(directory);
                    return Err(e);
                }
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Never recurse into an unknown directory or follow a symlink.
        if fs::symlink_metadata(&self.data).is_ok_and(|m| m.is_file() && m.nlink() == 1) {
            let _ = fs::remove_file(&self.data);
        }
        let _ = fs::remove_dir(&self.directory);
    }
}

fn recover(parent: &Path) -> Result<(), String> {
    // Write and search permission need not imply read permission.
    let Ok(entries) = fs::read_dir(parent) else {
        return Ok(());
    };
    let mut cancellation = crate::http_cancel::NativeLoop::default();
    for entry in entries {
        cancellation.step()?;
        let Ok(entry) = entry else { continue };
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(PREFIX))
            .is_some_and(|suffix| {
                suffix.len() == RANDOM && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        {
            drop(Slot::lock(entry.path()));
        }
    }
    Ok(())
}

pub(super) struct Stage {
    pub file: File,
    slot: Option<Slot>,
}

impl Stage {
    pub fn new(parent: &Path) -> Result<Self, String> {
        recover(parent)?;
        // During long writes and sync there is no directory entry to leak.
        #[cfg(target_os = "linux")]
        if let Ok(file) = OpenOptions::new()
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_TMPFILE)
            .open(parent)
        {
            return Ok(Self { file, slot: None });
        }
        Self::named(parent).map_err(super::error)
    }

    fn named(parent: &Path) -> io::Result<Self> {
        let slot = Slot::create(parent)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&slot.data)?;
        Ok(Self {
            file,
            slot: Some(slot),
        })
    }

    #[cfg(target_os = "linux")]
    fn link(&mut self, parent: &Path) -> io::Result<()> {
        use std::{
            ffi::CString,
            os::{fd::AsRawFd, unix::ffi::OsStrExt},
        };
        let slot = Slot::create(parent)?;
        let fd = self.file.as_raw_fd();
        let path = CString::new(slot.data.as_os_str().as_bytes())?;
        // SAFETY: the file and both C strings stay live across each linkat.
        // Older kernels can require privileges for AT_EMPTY_PATH.
        if unsafe {
            libc::linkat(
                fd,
                c"".as_ptr(),
                libc::AT_FDCWD,
                path.as_ptr(),
                libc::AT_EMPTY_PATH,
            )
        } != 0
        {
            let source = CString::new(format!("/proc/self/fd/{fd}"))?;
            if unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    libc::AT_SYMLINK_FOLLOW,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        self.slot = Some(slot);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn finish(&mut self, parent: &Path) -> Result<(), String> {
        if self.slot.is_none() {
            self.link(parent).map_err(super::error)?;
        }
        Ok(())
    }

    pub fn publish(self, destination: &Path) -> Result<(), String> {
        fs::rename(&self.slot.as_ref().unwrap().data, destination).map_err(super::error)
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

    #[test]
    fn killed_writer_cleanup() {
        const CHILD: &str = "DLISP_TEST_KILLED_WRITER";
        if let Some(path) = std::env::var_os(CHILD) {
            let root = PathBuf::from(path);
            let parent = root.join("writes");
            let mut normal = Stage::new(&parent).unwrap();
            normal.file.write_all(b"in progress").unwrap();
            let mut fallback = Stage::named(&parent).unwrap();
            fallback.file.write_all(b"fallback").unwrap();
            let anonymous = normal.slot.is_none();
            #[cfg(target_os = "linux")]
            if anonymous {
                let mut publishing = Stage::new(&parent).unwrap();
                publishing.link(&parent).unwrap();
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
        recover(&parent).unwrap();
        let count = || fs::read_dir(&parent).unwrap().count();
        let live = count();
        child.kill().unwrap();
        child.wait().unwrap();
        // Original, named fallback, and either the transient publication
        // link or the normal named file on a filesystem without O_TMPFILE.
        assert_eq!(live, 3);
        assert_eq!(count(), 3);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        super::super::write(parent.join("next").to_str().unwrap().into(), "new".into()).unwrap();
        assert_eq!(count(), 2);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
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
        recover(path).unwrap();
        assert_eq!(fs::read_to_string(data).unwrap(), "keep");
        assert!(alias.is_symlink());
        assert_eq!(fs::read_dir(unrelated).unwrap().count(), 2);
    }
}
