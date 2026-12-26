//! Prepare privately on an isolated worker. Only the caller may publish,
//! so a delayed OS completion can never overwrite a cancelled destination.
use crate::http_cancel;
use std::{fs, io::Write, path::PathBuf};
#[cfg(unix)]
mod stage;
#[cfg(unix)]
use stage::Stage;
#[cfg(unix)]
pub(crate) use stage::startup;

#[cfg(not(unix))]
struct Stage {
    file: fs::File,
    path: tempfile::TempPath,
}

#[cfg(not(unix))]
impl Stage {
    fn new(parent: &std::path::Path) -> Result<Self, String> {
        let (file, path) = tempfile::NamedTempFile::new_in(parent)
            .map_err(error)?
            .into_parts();
        Ok(Self { file, path })
    }
    fn publish(self, destination: &std::path::Path) -> Result<(), String> {
        self.path.persist(destination).map_err(|e| error(e.error))
    }
}

pub(super) const TRUSTED_DEVICES: &str = "DLISP_TRUSTED_WRITE_DEVICES";

#[cfg(unix)]
fn check_device(parent: &fs::File) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Some(devices) = std::env::var_os(TRUSTED_DEVICES) else {
        return Ok(());
    };
    // Compare the pinned directory, not a pathname that could switch
    // mounts before staging. Never treat a regular file as a device.
    let dev = parent.metadata().map_err(error)?.dev();
    for path in std::env::split_paths(&devices) {
        if path.is_absolute()
            && let Ok(node) = path.metadata()
            && node.file_type().is_block_device()
            && node.rdev() == dev
        {
            return Ok(());
        }
    }
    Err("write-file error: untrusted storage".into())
}

pub(crate) struct Prepared {
    stage: Stage,
    destination: PathBuf,
    #[cfg(unix)]
    parent: fs::File,
}

pub(super) fn error(e: std::io::Error) -> String {
    format!("write-file error: {e}")
}

/// A private staged file. Only a successfully finished writer can publish.
pub(crate) struct Writer {
    prepared: Prepared,
    existing: Option<fs::Metadata>,
}

impl Writer {
    pub(crate) fn open(path: String) -> Result<Self, String> {
        // Resolve relative paths once. Normalizing components would turn
        // "file/." (a directory lookup) into "file" (a valid replacement).
        let mut destination = PathBuf::from(path);
        if !destination.is_absolute() {
            destination = std::env::current_dir().map_err(error)?.join(destination);
        }
        let parent = destination
            .parent()
            .ok_or("write-file error: missing directory")?;
        // Pin the directory used for both the rename and its durability barrier.
        #[cfg(unix)]
        let parent_dir = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::File::options()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(parent)
                .map_err(error)?
        };
        Self::open_at(
            destination,
            #[cfg(unix)]
            parent_dir,
        )
    }

    fn open_at(destination: PathBuf, #[cfg(unix)] parent_dir: fs::File) -> Result<Self, String> {
        #[cfg(unix)]
        let parent = &parent_dir;
        #[cfg(unix)]
        check_device(parent)?;
        #[cfg(not(unix))]
        if std::env::var_os(TRUSTED_DEVICES).is_some() {
            return Err("write-file error: untrusted storage".into());
        }
        #[cfg(unix)]
        let existing = stage::existing(parent, &destination)?;
        #[cfg(not(unix))]
        let parent = destination.parent().unwrap();
        #[cfg(not(unix))]
        let existing = match fs::symlink_metadata(&destination) {
            Ok(info) if info.is_file() => Some(
                fs::File::options()
                    .write(true)
                    .open(&destination)
                    .and_then(|f| f.metadata())
                    .map_err(error)?,
            ),
            Ok(_) => return Err("write-file error: expected regular file".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(error(e)),
        };

        http_cancel::check()?;
        #[cfg(unix)]
        let stage = Stage::new(parent, destination.parent().unwrap())?;
        #[cfg(not(unix))]
        let stage = Stage::new(parent)?;
        Ok(Self {
            prepared: Prepared {
                stage,
                destination,
                #[cfg(unix)]
                parent: parent_dir,
            },
            existing,
        })
    }

    pub(crate) fn append(&mut self, bytes: &[u8]) -> Result<(), String> {
        for block in bytes.chunks(super::BLOCK) {
            http_cancel::check()?;
            self.prepared.stage.file.write_all(block).map_err(error)?;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<Prepared, String> {
        let file = &mut self.prepared.stage.file;
        let existing = self.existing;
        if let Some(info) = existing {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let target = &*file;
                let temp = target.metadata().map_err(error)?;
                if temp.uid() != info.uid() || temp.gid() != info.gid() {
                    std::os::unix::fs::fchown(target, Some(info.uid()), Some(info.gid()))
                        .map_err(error)?;
                }
                target
                    .set_permissions(fs::Permissions::from_mode(info.mode() & 0o777))
                    .map_err(error)?;
            }
            #[cfg(not(unix))]
            file.set_permissions(info.permissions()).map_err(error)?;
        }
        file.sync_all().map_err(error)?;
        // Keep all preparation (including directory locking and linkat) off
        // the handler. Once renamed, the caller must finish the sync barriers.
        http_cancel::check()?;
        #[cfg(target_os = "linux")]
        self.prepared.stage.finish(
            &self.prepared.parent,
            self.prepared.destination.parent().unwrap(),
        )?;
        Ok(self.prepared)
    }
}

fn prepare(path: String, content: String) -> Result<Prepared, String> {
    let mut writer = Writer::open(path)?;
    writer.append(content.as_bytes())?;
    writer.finish()
}

impl Prepared {
    pub(crate) fn commit(self) -> Result<(), String> {
        // Rename is the commit point. Never report cancellation after it.
        http_cancel::check()?;
        #[cfg(unix)]
        {
            self.stage
                .publish(&self.parent, &self.destination, fs::File::sync_all)
        }
        #[cfg(not(unix))]
        self.stage.publish(&self.destination)
    }
}

pub(super) fn write(path: String, content: String) -> Result<(), String> {
    crate::native::run(move || prepare(path, content))?.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_cancel::{CANCELLED, Request, Source};
    use crate::http_server::Server;
    use tokio::sync::watch;

    #[test]
    fn cancelled_after_staging_does_not_publish_or_leave_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        for existing in [false, true] {
            if existing {
                fs::write(&target, "original").unwrap();
            }
            let (guard, stream) = watch::channel(Server::new());
            http_cancel::enter(-10, -10, Request::new(Source::Stream(stream)));
            let staged = prepare(
                target.to_str().unwrap().to_owned(),
                "x".repeat(super::super::BLOCK + 1),
            )
            .unwrap();
            assert_eq!(
                staged.stage.file.metadata().unwrap().len(),
                (super::super::BLOCK + 1) as u64
            );
            drop(guard);
            let result = staged.commit();
            http_cancel::leave(-10);
            assert_eq!(result.unwrap_err(), CANCELLED);
            assert_eq!(
                fs::read_dir(dir.path()).unwrap().count(),
                usize::from(existing)
            );
            if existing {
                assert_eq!(fs::read_to_string(&target).unwrap(), "original");
            } else {
                assert!(!target.exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn parent_switch_does_not_redirect_checks_or_staging() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        let link = root.path().join("current");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("target"), "old").unwrap();
        fs::write(second.join("target"), "other").unwrap();
        fs::hard_link(second.join("target"), second.join("alias")).unwrap();
        symlink(&first, &link).unwrap();
        let pinned = fs::File::open(&link).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&second, &link).unwrap();
        let mut writer = Writer::open_at(link.join("target"), pinned).unwrap();
        writer.append(b"new").unwrap();
        let prepared = writer.finish().unwrap();
        assert_eq!(fs::read_dir(&first).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&second).unwrap().count(), 2);
        prepared.commit().unwrap();
        assert_eq!(fs::read_to_string(first.join("target")).unwrap(), "new");
        assert_eq!(fs::read_to_string(second.join("target")).unwrap(), "other");
        assert_eq!(fs::read_dir(first).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn trailing_dot_never_turns_a_directory_lookup_into_a_file_write() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let invalid = format!("{}/.", target.display());
        assert!(write(invalid.clone(), "new".into()).is_err());
        assert!(!target.exists());
        fs::write(&target, "original").unwrap();
        assert!(write(invalid, "new".into()).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    }

    #[cfg(unix)]
    #[test]
    fn replacement_preserves_permissions_and_rejects_aliases() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let path = target.to_str().unwrap().to_owned();
        let old = fs::File::open(&target).unwrap();
        write(path.clone(), "new".into()).unwrap();
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(std::io::read_to_string(old).unwrap(), "old");
        symlink(&target, &link).unwrap();
        assert!(write(link.to_str().unwrap().into(), "bad".into()).is_err());
        fs::hard_link(&target, dir.path().join("other")).unwrap();
        assert!(write(path, "bad".into()).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "new");
    }
}
