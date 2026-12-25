//! Prepare privately on an isolated worker. Only the caller may publish,
//! so a delayed OS completion can never overwrite a cancelled destination.
use crate::http_cancel;
use std::{fs, io::Write, path::PathBuf};
#[cfg(unix)]
mod stage;
#[cfg(unix)]
use stage::Stage;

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

struct Prepared {
    stage: Stage,
    destination: PathBuf,
}

pub(super) fn error(e: std::io::Error) -> String {
    format!("write-file error: {e}")
}

fn prepare(path: String, content: String) -> Result<Prepared, String> {
    // Resolve relative paths once. Normalizing components would turn
    // "file/." (a directory lookup) into "file" (a valid replacement).
    let mut destination = PathBuf::from(path);
    if !destination.is_absolute() {
        destination = std::env::current_dir().map_err(error)?.join(destination);
    }
    let parent = destination
        .parent()
        .ok_or("write-file error: missing directory")?;
    let existing = match fs::symlink_metadata(&destination) {
        Ok(info) => {
            if !info.is_file() {
                return Err("write-file error: expected regular file".into());
            }
            // A writable directory alone does not authorize overwriting a file.
            let mut options = fs::File::options();
            options.write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let metadata = options
                .open(&destination)
                .and_then(|f| f.metadata())
                .map_err(error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() != 1
                    || metadata.dev() != info.dev()
                    || metadata.ino() != info.ino()
                {
                    return Err("write-file error: linked or changed file".into());
                }
            }
            Some(metadata)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(error(e)),
    };

    http_cancel::check()?;
    let mut stage = Stage::new(parent)?;
    let file = &mut stage.file;
    for block in content.as_bytes().chunks(super::BLOCK) {
        http_cancel::check()?;
        file.write_all(block).map_err(error)?;
    }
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
    // the handler. The caller performs only the final check and rename.
    http_cancel::check()?;
    #[cfg(target_os = "linux")]
    stage.finish(parent)?;
    Ok(Prepared { stage, destination })
}

impl Prepared {
    fn commit(self) -> Result<(), String> {
        // Rename is the commit point. Never report cancellation after it.
        http_cancel::check()?;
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
