//! Guarded file reads and atomic file publication shared by image, LUT, preset
//! and export I/O.
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// Open `path` for reading only if it is a regular file, never waiting on a pipe
/// or device. `what` names the file in errors ("image", "LUT", ...).
pub fn open_regular(path: &Path, what: &str) -> Result<File> {
    ensure!(
        std::fs::metadata(path)
            .with_context(|| format!("Could not inspect {what} file"))?
            .is_file(),
        "The {what} must be a regular file"
    );
    let mut options = File::options();
    options.read(true);
    // Prevent an open from blocking if a regular path becomes a FIFO between
    // the path check and open. Check the opened descriptor as well.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .with_context(|| format!("Could not open {what} file"))?;
    ensure!(
        file.metadata()
            .with_context(|| format!("Could not inspect {what} file"))?
            .is_file(),
        "The {what} must be a regular file"
    );
    Ok(file)
}

/// Read a regular file of at most `limit` bytes. The read is bounded again after
/// the metadata size check because the file can grow in between.
pub fn read_regular(path: &Path, what: &str, limit: usize, too_large: &str) -> Result<Vec<u8>> {
    let file = open_regular(path, what)?;
    ensure!(file.metadata()?.len() <= limit as u64, "{too_large}");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Could not read {what} file"))?;
    ensure!(bytes.len() <= limit, "{too_large}");
    Ok(bytes)
}

/// Atomically replace `path` with the bytes `write` produces. The caller owns
/// overwrite confirmation. Failure, or `cancelled()` returning true before the
/// final rename, leaves an existing destination untouched.
///
/// An existing final-component symlink is resolved first so the link keeps
/// pointing at its updated target instead of being replaced; broken links are
/// errors rather than silently replacing the link itself. Unix permission bits
/// of a replaced file are preserved.
pub fn publish(
    path: &Path,
    what: &str,
    cancelled: impl Fn() -> bool,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let resolved = resolve_link(path, what)?;
    let path = resolved.as_deref().unwrap_or(path);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".photo-filter-");
    #[cfg(unix)]
    let existing_mode = {
        use std::os::unix::fs::PermissionsExt;
        let mode = match std::fs::metadata(path) {
            Ok(metadata) => Some(metadata.permissions().mode() & 0o777),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("Could not inspect {what} destination"));
            }
        };
        // Keep replacements private while writing; restore their original bits
        // only once complete. New files use normal creation/umask defaults.
        builder.permissions(std::fs::Permissions::from_mode(if mode.is_some() {
            0o600
        } else {
            0o666
        }));
        mode
    };
    let mut temporary = builder
        .tempfile_in(parent)
        .with_context(|| format!("Could not create {what} temporary file"))?;
    write(temporary.as_file_mut())?;
    #[cfg(unix)]
    if let Some(mode) = existing_mode {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("Could not preserve {what} destination permissions"))?;
    }
    temporary
        .as_file()
        .sync_all()
        .with_context(|| format!("Could not flush {what} file"))?;
    ensure!(!cancelled(), filter_core::Cancelled);
    temporary
        .persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("Could not replace {what} destination"))?;
    Ok(())
}

fn resolve_link(path: &Path, what: &str) -> Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path)
            .map(Some)
            .with_context(|| format!("Could not resolve {what} destination link")),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Could not inspect {what} destination")),
    }
}
