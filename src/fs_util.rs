//! Private, atomic file writes and bounded I/O helpers shared across modules.
use crate::Result;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

/// Atomically create a brand-new `0o600` file so unlocked readers never observe partial bytes.
pub(crate) fn write_new_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_new_atomic_opt(path, bytes, false)
}

/// Atomically create and `sync_all` a brand-new `0o600` file (used for quarantine evidence).
pub(crate) fn write_new_atomic_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    write_new_atomic_opt(path, bytes, true)
}

fn write_new_atomic_opt(path: &Path, bytes: &[u8], sync: bool) -> Result<()> {
    let parent = parent_dir(path)?;
    let name = file_name(path)?;
    let staged = parent.join(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let written = write_staged(&staged, bytes, 0o600, sync);
    if let Err(error) = written {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    let linked = fs::hard_link(&staged, path);
    let _ = fs::remove_file(&staged);
    linked?;
    sync_dir_if(parent, sync)
}

fn parent_dir(path: &Path) -> Result<&Path> {
    let parent = path.parent().ok_or("target file has no parent directory")?;
    if parent.as_os_str().is_empty() {
        return Ok(Path::new("."));
    }
    Ok(parent)
}

/// Atomically replace `directory/file` via a unique sibling file with `0o600` permissions.
pub(crate) fn replace_atomic(directory: &Path, file: &str, bytes: &[u8], sync: bool) -> Result<()> {
    replace_atomic_mode(directory, file, bytes, 0o600, sync)
}

/// Atomically replace `directory/file` with explicit masked Unix mode and optional `sync_all`.
pub(crate) fn replace_atomic_mode(
    directory: &Path,
    file: &str,
    bytes: &[u8],
    mode: u32,
    sync: bool,
) -> Result<()> {
    let staged = directory.join(format!(".{file}.{}", uuid::Uuid::new_v4().simple()));
    let result = write_staged(&staged, bytes, mode & 0o777, sync)
        .and_then(|()| Ok(fs::rename(&staged, directory.join(file))?));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
        return result;
    }
    sync_dir_if(directory, sync)
}

fn sync_dir_if(dir: &Path, sync: bool) -> Result<()> {
    if sync {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

fn write_staged(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)?;
    if mode != 0o600 {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    if sync {
        file.sync_all()?;
    }
    Ok(())
}

fn file_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "target path must have a UTF-8 file name".into())
}

/// Read at most `limit` bytes before decoding UTF-8, avoiding mid-codepoint truncation errors.
pub(crate) fn read_bounded(reader: impl Read, limit: u64, label: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("{label} exceeds {limit} bytes").into());
    }
    Ok(bytes)
}

/// Open an existing regular file without following symlinks or blocking on FIFOs,
/// returning `Ok(None)` if missing or failing closed if non-regular or exceeding `limit`.
pub(crate) fn read_regular_bounded_optional(
    path: &Path,
    limit: u64,
    label: &str,
) -> Result<Option<Vec<u8>>> {
    let Some(file) = open_regular_nofollow_optional(path, label)? else {
        return Ok(None);
    };
    Ok(Some(read_bounded(file, limit, label)?))
}

fn open_regular_nofollow_optional(path: &Path, label: &str) -> Result<Option<fs::File>> {
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return Err(format!("{label} must be a regular file").into());
        }
        Err(err) => return Err(err.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(format!("{label} must be a regular file").into());
    }
    Ok(Some(file))
}

/// POSIX single-quoted shell word for a path (lossy UTF-8, infallible).
pub(crate) fn quote_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// POSIX single-quoted shell word for a UTF-8 path free of control characters.
pub(crate) fn quote_posix(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or("path must be valid UTF-8 for shell command")?;
    if text.chars().any(char::is_control) {
        return Err("path contains control characters".into());
    }
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

/// Whether `path` resolves to a regular file with at least one execute bit set.
pub(crate) fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_new_atomic_creates_once_and_cleans_up_on_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("record.json");
        write_new_atomic(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        assert!(write_new_atomic(&target, b"second").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"first");
        let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn replace_atomic_mode_masks_bits_syncs_and_cleans_staging_on_error() {
        let dir = tempfile::tempdir().unwrap();
        replace_atomic_mode(dir.path(), "cfg.json", b"v1", 0o4644, true).unwrap();
        let path = dir.path().join("cfg.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o644
        );
        assert_eq!(fs::read(&path).unwrap(), b"v1");
        let subdir = dir.path().join("subdir");
        fs::create_dir(&subdir).unwrap();
        assert!(replace_atomic(dir.path(), "subdir", b"fail", false).is_err());
        let hidden: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(hidden.is_empty());
    }

    #[test]
    fn read_bounded_and_quote_posix_validate_limits_and_characters() {
        let utf8_over = "中".repeat(4);
        let err = read_bounded(utf8_over.as_bytes(), 5, "payload").unwrap_err();
        assert!(err.to_string().contains("exceeds 5 bytes"));
        assert_eq!(read_bounded(b"ok".as_slice(), 5, "payload").unwrap(), b"ok");
        assert_eq!(
            quote_posix(Path::new("/tmp/a'b")).unwrap(),
            "'/tmp/a'\\''b'"
        );
        assert!(quote_posix(Path::new("/tmp/bad\nline")).is_err());
        assert!(is_executable(Path::new("/bin/sh")));
        assert!(!is_executable(dir_missing()));

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        assert_eq!(
            read_regular_bounded_optional(&missing, 16, "probe").unwrap(),
            None
        );
        let reg = dir.path().join("ok.txt");
        fs::write(&reg, b"hi").unwrap();
        assert_eq!(
            read_regular_bounded_optional(&reg, 16, "probe").unwrap(),
            Some(b"hi".to_vec())
        );
        assert!(read_regular_bounded_optional(&reg, 1, "probe").is_err());
        assert!(read_regular_bounded_optional(dir.path(), 16, "probe").is_err());
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&reg, &link).unwrap();
        assert!(read_regular_bounded_optional(&link, 16, "probe").is_err());
    }

    fn dir_missing() -> &'static Path {
        Path::new("/nonexistent-crewmoor-probe-path")
    }
}
