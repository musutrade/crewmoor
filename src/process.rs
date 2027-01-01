//! Live process identity. A running process is the same process while its PID,
//! start time and loaded executable image `(st_dev, st_ino)` are unchanged; the
//! `/proc/<pid>/exe` path text is only a diagnostic snapshot, because an on-disk
//! upgrade (rename to `.old`, unlink as `(deleted)`, or a version symlink switch)
//! changes it while the kernel keeps the same open image.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Identity {
    pub pid: u32,
    pub start_ticks: String,
    /// Diagnostic snapshot of `/proc/<pid>/exe`; compared only for legacy records.
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe_dev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe_ino: Option<u64>,
}
/// The executable file selected at launch: canonical path plus its kernel file identity.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}
impl Executable {
    pub fn capture(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let metadata = fs::metadata(&path)?;
        Ok(Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            path,
        })
    }
}
/// What a located Agent process must be running.
pub enum Expected<'a> {
    /// The executable image recorded at launch; immune to later on-disk upgrades.
    Image(&'a Executable),
    /// Legacy records without a launch image: the live canonical disk path.
    Path(&'a Path),
}
impl Expected<'_> {
    pub fn pick<'a>(image: Option<&'a Executable>, path: &'a Path) -> Expected<'a> {
        match image {
            Some(image) => Expected::Image(image),
            None => Expected::Path(path),
        }
    }
    fn check(&self, actual: &Identity) -> Result<()> {
        let (matched, expected) = match self {
            Self::Image(image) => (
                actual.image() == Some((image.dev, image.ino)),
                format!(
                    "dev:ino={}:{}, exe={}",
                    image.dev,
                    image.ino,
                    image.path.display()
                ),
            ),
            Self::Path(path) => {
                let path = path.canonicalize()?;
                (actual.executable == path, format!("exe={}", path.display()))
            }
        };
        if !matched {
            return Err(format!(
                "Agent executable changed: expected({expected}) actual({})",
                actual.describe()
            )
            .into());
        }
        Ok(())
    }
}
impl Identity {
    /// Same live process and same loaded executable image. Legacy records without a
    /// recorded image keep the original exact path comparison.
    pub fn same_process(&self, actual: &Self) -> bool {
        if self.pid != actual.pid || self.start_ticks != actual.start_ticks {
            return false;
        }
        match (self.image(), actual.image()) {
            (Some(expected), Some(current)) => expected == current,
            _ => self.executable == actual.executable,
        }
    }
    pub fn image(&self) -> Option<(u64, u64)> {
        Some((self.exe_dev?, self.exe_ino?))
    }
    pub fn describe(&self) -> String {
        let image = self
            .image()
            .map_or_else(|| "unknown".into(), |(dev, ino)| format!("{dev}:{ino}"));
        format!(
            "pid={}, start_ticks={}, dev:ino={image}, exe={}",
            self.pid,
            self.start_ticks,
            self.executable.display()
        )
    }
}
pub fn mismatch(subject: &str, expected: &Identity, actual: &Identity) -> String {
    format!(
        "{subject} process changed; refusing operation: expected({}) actual({})",
        expected.describe(),
        actual.describe()
    )
}
pub fn start_ticks(stat: &str) -> Result<String> {
    let (_, rest) = stat.rsplit_once(") ").ok_or("invalid /proc stat")?;
    Ok(rest
        .split_whitespace()
        .nth(19)
        .ok_or("missing process start time")?
        .into())
}
pub fn identity(pid: u32) -> Result<Identity> {
    let base = PathBuf::from(format!("/proc/{pid}"));
    let start = start_ticks(&fs::read_to_string(base.join("stat"))?)?;
    let executable = fs::read_link(base.join("exe"))?;
    // stat(2) through the magic link reaches the open image even after rename/unlink.
    let image = fs::metadata(base.join("exe"))?;
    if start_ticks(&fs::read_to_string(base.join("stat"))?)? != start {
        return Err(format!("process {pid} was replaced while being identified").into());
    }
    Ok(Identity {
        pid,
        start_ticks: start,
        executable,
        exe_dev: Some(image.dev()),
        exe_ino: Some(image.ino()),
    })
}
pub fn same(expected: &Identity) -> Result<()> {
    same_as("recorded", expected)
}
/// Refuse unless `expected` is still the same live process and image; `subject` names it.
pub fn same_as(subject: &str, expected: &Identity) -> Result<()> {
    let actual = identity(expected.pid).map_err(|error| {
        format!(
            "{subject} process unavailable ({error}); refusing operation: expected({})",
            expected.describe()
        )
    })?;
    if !expected.same_process(&actual) {
        return Err(mismatch(subject, expected, &actual).into());
    }
    Ok(())
}
pub fn agent_identity(pid: u32, expected: Expected<'_>, cwd: &Path) -> Result<Identity> {
    let result = identity(pid)?;
    expected.check(&result)?;
    verify_cwd(&result, cwd)?;
    Ok(result)
}
pub fn verify_cwd(expected: &Identity, cwd: &Path) -> Result<()> {
    verify_cwd_as("Agent", expected, cwd)
}
/// Same live process and image, still in the registered working directory.
pub fn verify_cwd_as(subject: &str, expected: &Identity, cwd: &Path) -> Result<()> {
    same_as(subject, expected)?;
    let actual = fs::read_link(format!("/proc/{}/cwd", expected.pid))?;
    let wanted = cwd.canonicalize()?;
    if actual != wanted {
        return Err(format!(
            "{subject} cwd changed: expected({}) actual({})",
            wanted.display(),
            actual.display()
        )
        .into());
    }
    same_as(subject, expected)
}
pub fn remember(expected: &mut Option<Identity>, current: Option<Identity>) -> Result<bool> {
    let Some(current) = current else {
        return Ok(false);
    };
    if let Some(previous) = expected.as_ref()
        && !previous.same_process(&current)
    {
        return Err(format!(
            "Agent process replaced; refusing adoption: expected({}) actual({})",
            previous.describe(),
            current.describe()
        )
        .into());
    }
    *expected = Some(current);
    Ok(true)
}

pub fn exited(expected: &Identity) -> Result<bool> {
    let path = format!("/proc/{}/stat", expected.pid);
    match fs::read_to_string(path) {
        Ok(stat) => ended_stat(expected, &stat),
        Err(error) if is_process_gone(&error) => Ok(true),
        Err(error) => Err(error.into()),
    }
}
fn is_process_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}
pub fn ended_stat(expected: &Identity, stat: &str) -> Result<bool> {
    if start_ticks(stat)? != expected.start_ticks {
        return Ok(true);
    }
    let (_, rest) = stat.rsplit_once(") ").ok_or("invalid process stat")?;
    Ok(matches!(rest.split_whitespace().next(), Some("Z" | "X")))
}
pub fn wait_exited(expected: &Identity) -> Result<()> {
    wait_exited_within(expected, std::time::Duration::from_secs(2))
}
pub fn wait_exited_within(expected: &Identity, limit: std::time::Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if exited(expected)? {
            return Ok(());
        }
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return Err(format!(
                "process {} exit unconfirmed; binding retained",
                expected.pid
            )
            .into());
        };
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_process_gone_treats_not_found_and_esrch_as_exited() {
        assert!(is_process_gone(&std::io::Error::from(
            std::io::ErrorKind::NotFound
        )));
        #[cfg(target_os = "linux")]
        assert!(is_process_gone(&std::io::Error::from_raw_os_error(
            libc::ESRCH
        )));
        assert!(!is_process_gone(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
    }
}
