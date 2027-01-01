//! Linux TOCTOU-free `sealed memfd` launcher for the verified Rattle authority ELF.
//!
//! Opens the target binary once (`O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`),
//! rejects symlinks/FIFOs/directories/non-regular files, streams bytes through
//! SHA-256 into an anonymous `memfd`, verifies `\x7fELF` header + execute mode +
//! optional SHA-256 pin, applies `fchmod(0o500)` and the 4 immutable seals
//! (`WRITE | SHRINK | GROW | SEAL`), reopens `/proc/self/fd/<fd>` read-only,
//! and spawns with `env_clear()`. Non-Linux targets fail closed.

use super::RattleAuthorityError;
use super::codec::normalize_sha256;
use super::sha256::Sha256;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;

/// Maximum authority ELF binary size accepted into an anonymous `memfd` (64 MiB).
pub const MAX_AUTHORITY_BINARY_BYTES: u64 = 64 * 1024 * 1024;

/// Computes the lowercase hex SHA-256 digest of a regular file on disk.
pub fn hash_file_sha256(path: &Path) -> Result<String, RattleAuthorityError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = read_chunk_retry_eintr(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

fn read_chunk_retry_eintr(src: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match src.read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(target_os = "linux")]
fn open_regular_authority_file(path: &Path) -> Result<(File, u32), RattleAuthorityError> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        RattleAuthorityError::NotRegularFile {
            path: path.to_path_buf(),
        }
    })?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `cpath` is a valid NUL-terminated C string; `open` returns an owned fd or -1.
    let raw = unsafe { libc::open(cpath.as_ptr(), flags) };
    if raw < 0 {
        return Err(map_open_error(path, io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    check_regular_metadata(path, file)
}

#[cfg(target_os = "linux")]
fn map_open_error(path: &Path, err: io::Error) -> RattleAuthorityError {
    if err.raw_os_error() == Some(libc::ELOOP) {
        return RattleAuthorityError::NotRegularFile {
            path: path.to_path_buf(),
        };
    }
    RattleAuthorityError::Io(err)
}

#[cfg(target_os = "linux")]
fn check_regular_metadata(path: &Path, file: File) -> Result<(File, u32), RattleAuthorityError> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(RattleAuthorityError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }
    if meta.len() > MAX_AUTHORITY_BINARY_BYTES {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "authority binary exceeds {} bytes: {}",
            MAX_AUTHORITY_BINARY_BYTES,
            path.display()
        )));
    }
    Ok((file, meta.permissions().mode()))
}

#[cfg(target_os = "linux")]
fn create_sealable_memfd() -> io::Result<File> {
    let name = c"crewmoor-rattle-authority";
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: `name` is a valid static CStr literal; `memfd_create` returns an owned fd or -1.
    let raw = unsafe { libc::memfd_create(name.as_ptr(), flags) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a freshly created valid memfd file descriptor.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}

#[cfg(target_os = "linux")]
fn copy_and_hash_to_memfd(
    path: &Path,
    src: &mut File,
    dst: &mut File,
) -> Result<(String, bool), RattleAuthorityError> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut header = [0u8; 4];
    let mut header_len = 0usize;
    let mut total = 0u64;
    loop {
        let n = read_chunk_retry_eintr(src, &mut buf)?;
        if n == 0 {
            break;
        }
        total = add_bounded_len(path, total, n)?;
        check_elf_header_prefix(path, &mut header, &mut header_len, &buf[..n])?;
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    Ok((
        hasher.finalize_hex(),
        header_len == 4 && &header == b"\x7fELF",
    ))
}

#[cfg(target_os = "linux")]
fn add_bounded_len(path: &Path, total: u64, chunk_len: usize) -> Result<u64, RattleAuthorityError> {
    let next = total.saturating_add(chunk_len as u64);
    if next > MAX_AUTHORITY_BINARY_BYTES {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "authority binary stream exceeds {} bytes: {}",
            MAX_AUTHORITY_BINARY_BYTES,
            path.display()
        )));
    }
    Ok(next)
}

#[cfg(target_os = "linux")]
fn check_elf_header_prefix(
    path: &Path,
    header: &mut [u8; 4],
    header_len: &mut usize,
    chunk: &[u8],
) -> Result<(), RattleAuthorityError> {
    if *header_len < header.len() {
        let take = (header.len() - *header_len).min(chunk.len());
        header[*header_len..*header_len + take].copy_from_slice(&chunk[..take]);
        *header_len += take;
    }
    if *header_len == 4 && header != b"\x7fELF" {
        return Err(RattleAuthorityError::NotElfBinary {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_binary_properties(
    path: &Path,
    expected: Option<String>,
    actual: String,
    is_elf: bool,
    mode: u32,
) -> Result<(), RattleAuthorityError> {
    if !is_elf {
        return Err(RattleAuthorityError::NotElfBinary {
            path: path.to_path_buf(),
        });
    }
    verify_sha256_match(path, expected, actual)?;
    verify_exec_mode(path, mode)
}

#[cfg(target_os = "linux")]
fn verify_sha256_match(
    path: &Path,
    expected: Option<String>,
    actual: String,
) -> Result<(), RattleAuthorityError> {
    if let Some(exp) = expected
        && actual != exp
    {
        return Err(RattleAuthorityError::Sha256Mismatch {
            path: path.to_path_buf(),
            expected: exp,
            actual,
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_exec_mode(path: &Path, mode: u32) -> Result<(), RattleAuthorityError> {
    if (mode & 0o111) == 0 {
        return Err(RattleAuthorityError::SpawnFailed {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "rattle authority file is not executable",
            ),
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn seal_and_reopen_readonly(memfd: File) -> io::Result<File> {
    let fd = memfd.as_raw_fd();
    // SAFETY: `fd` is an open owned memfd descriptor; applying mode 0o500 and immutable seals.
    if unsafe { libc::fchmod(fd, 0o500) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    // SAFETY: `fd` is an open sealable memfd; `F_ADD_SEALS` takes one `c_int` bitmask.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Reopen read-only and drop writable descriptor so `i_writecount == 0` (prevents ETXTBSY).
    let ro_file = File::open(format!("/proc/self/fd/{fd}"))?;
    drop(memfd);
    Ok(ro_file)
}

#[cfg(target_os = "linux")]
fn prepare_sealed_authority(
    path: &Path,
    expected_sha256: Option<&str>,
) -> Result<File, RattleAuthorityError> {
    let (mut src, mode) = open_regular_authority_file(path)?;
    let expected = expected_sha256.map(normalize_sha256).transpose()?;
    let mut memfd = create_sealable_memfd()?;
    let (actual, is_elf) = copy_and_hash_to_memfd(path, &mut src, &mut memfd)?;
    verify_binary_properties(path, expected, actual, is_elf, mode)?;
    Ok(seal_and_reopen_readonly(memfd)?)
}

/// Validates and spawns one short-lived Rattle authority subprocess.
pub fn spawn_authority_process(
    path: &Path,
    expected_sha256: Option<&str>,
) -> Result<Child, RattleAuthorityError> {
    #[cfg(target_os = "linux")]
    {
        let ro_file = prepare_sealed_authority(path, expected_sha256)?;
        let mut cmd = Command::new(format!("/proc/self/fd/{}", ro_file.as_raw_fd()));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear();
        let child = cmd
            .spawn()
            .map_err(|source| RattleAuthorityError::SpawnFailed {
                path: path.to_path_buf(),
                source,
            });
        drop(ro_file);
        child
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = expected_sha256;
        Err(RattleAuthorityError::SpawnFailed {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::Unsupported,
                "rattle authority is only supported on Linux x86-64",
            ),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    struct FlakyRead(u8);
    impl Read for FlakyRead {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                2 => {
                    buf[0] = b'x';
                    Ok(1)
                }
                _ => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            }
        }
    }

    #[test]
    fn spawn_helpers_cover_eintr_bounds_header_and_error_mapping() {
        let mut flaky = FlakyRead(0);
        let mut buf = [0u8; 4];
        assert_eq!(read_chunk_retry_eintr(&mut flaky, &mut buf).ok(), Some(1));
        assert!(read_chunk_retry_eintr(&mut flaky, &mut buf).is_err());

        let path = Path::new("/tmp/fake.elf");
        assert_eq!(add_bounded_len(path, 10, 5).ok(), Some(15));
        assert!(add_bounded_len(path, MAX_AUTHORITY_BINARY_BYTES, 1).is_err());

        let mut hdr = [0u8; 4];
        let mut hdr_len = 0usize;
        assert!(check_elf_header_prefix(path, &mut hdr, &mut hdr_len, b"\x7fE").is_ok());
        assert!(check_elf_header_prefix(path, &mut hdr, &mut hdr_len, b"LF").is_ok());
        assert!(check_elf_header_prefix(path, &mut hdr, &mut hdr_len, b"more").is_ok());

        assert!(matches!(
            map_open_error(path, io::Error::from_raw_os_error(libc::ELOOP)),
            RattleAuthorityError::NotRegularFile { .. }
        ));
        assert!(matches!(
            map_open_error(path, io::Error::from_raw_os_error(libc::ENOENT)),
            RattleAuthorityError::Io(_)
        ));
    }
}
