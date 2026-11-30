//! Scratch files: what a command writes for the mock to read back. A spec
//! given inline through `MOCKFORGE_CONFIG`, one downloaded from
//! `MOCKFORGE_OPENAPI_SPEC_URL`, one merged from several or written under
//! `--base-path`, and a reality profile pack's manifest on its way to being
//! installed.
//!
//! Each is a file in a directory of its own. The directory's name cannot be
//! guessed, and on Unix it is open to this user alone. Both go away when the
//! [`File`] is dropped: a command keeps the file for as long as it keeps the
//! mock running, and no longer.
//!
//! `std::env::temp_dir()` is shared by every user of the machine. A file left
//! there can be read by any of them, and under a name that can be guessed it
//! can be a link of theirs to a file of this user's, which the write follows.
//! Every file `serve` wrote there stayed for good, and a spec given through
//! `MOCKFORGE_CONFIG` went to one fixed path, which every mock on the host
//! wrote over.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// A file written for the mock to read, removed with its directory when this
/// is dropped.
pub(crate) struct File {
    directory: Option<tempfile::TempDir>,
    path: PathBuf,
}

impl Drop for File {
    fn drop(&mut self) {
        // The directory goes with what is in it. Nothing can be done about a
        // failure here, so it is said at the debug level and no more.
        if let Some(directory) = self.directory.take() {
            if let Err(error) = directory.close() {
                tracing::debug!(
                    "Could not remove the directory of {}: {}",
                    self.path.display(),
                    error
                );
            }
        }
    }
}

impl File {
    /// Writes `content` to a file called `name`.
    pub(crate) fn write(name: &str, content: impl AsRef<[u8]>) -> io::Result<Self> {
        let file = Self::reserved(name)?;
        std::fs::write(&file.path, content)?;
        file.private();
        Ok(file)
    }

    /// Writes `content` to a file called `name`, from an async context.
    pub(crate) async fn write_async(name: &str, content: impl AsRef<[u8]>) -> io::Result<Self> {
        let file = Self::reserved(name)?;
        tokio::fs::write(&file.path, content).await?;
        file.private();
        Ok(file)
    }

    /// A file called `name` that is not written yet: [`Self::path`] says where
    /// to write it. What the caller writes there is as protected as the
    /// directory it is in.
    pub(crate) fn reserved(name: &str) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("mockforge-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir()?;
        // Only the name: a path in `name` would lead out of the directory.
        let name = Path::new(name).file_name().unwrap_or(OsStr::new("file"));
        let path = directory.path().join(name);
        Ok(Self {
            directory: Some(directory),
            path,
        })
    }

    /// Where the mock reads the file.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// On Unix, the file is made readable by this user alone, as its directory
    /// already is.
    #[cfg(unix)]
    fn private(&self) {
        use std::os::unix::fs::PermissionsExt;
        let alone = std::fs::Permissions::from_mode(0o600);
        if let Err(error) = std::fs::set_permissions(&self.path, alone) {
            tracing::debug!("Could not make {} this user's alone: {}", self.path.display(), error);
        }
    }

    #[cfg(not(unix))]
    fn private(&self) {}
}

#[cfg(test)]
mod tests {
    use super::File;

    #[test]
    fn the_file_holds_what_was_given_and_goes_with_its_owner() {
        let file = File::write("spec.json", b"{\"openapi\": \"3.0.0\"}").expect("written");
        let path = file.path().to_path_buf();
        let directory = path.parent().expect("a directory of its own").to_path_buf();
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("spec.json"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"openapi\": \"3.0.0\"}");
        assert!(directory.exists());

        drop(file);
        assert!(!path.exists());
        assert!(!directory.exists(), "the directory of its own goes too");
    }

    #[test]
    fn two_files_of_one_name_are_two_files() {
        let first = File::write("spec.json", "first").unwrap();
        let second = File::write("spec.json", "second").unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(std::fs::read(first.path()).unwrap(), b"first");
        assert_eq!(std::fs::read(second.path()).unwrap(), b"second");
    }

    #[test]
    fn a_file_reserved_is_where_the_caller_writes() {
        let file = File::reserved("pack.yaml").unwrap();
        assert!(!file.path().exists());
        std::fs::write(file.path(), "name: pack").unwrap();
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "name: pack");
    }

    #[test]
    fn a_name_that_is_a_path_stays_in_the_directory() {
        let file = File::write("../../etc/passwd", "x").unwrap();
        let directory = file.path().parent().unwrap().to_path_buf();
        assert_eq!(file.path().parent(), Some(directory.as_path()));
        assert_eq!(file.path().file_name().and_then(|n| n.to_str()), Some("passwd"));
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_the_directory_and_the_file_are_this_user_s_alone() {
        use std::os::unix::fs::PermissionsExt;
        let file = File::write("spec.json", "{}").unwrap();
        let directory = file.path().parent().unwrap();
        assert_eq!(std::fs::metadata(directory).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[tokio::test]
    async fn the_async_form_writes_the_same_file() {
        let file = File::write_async("spec.json", "from a URL").await.expect("written");
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "from a URL");
    }
}
