use super::ticket::{SOCKET, Ticket};
use crate::Result;
use std::{
    fs, io,
    os::{fd::AsRawFd, unix::net::UnixListener},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// `sockaddr_un.sun_path` holds 108 bytes on Linux, including the terminator.
const SUN_PATH_LIMIT: usize = 100;

/// Short-lived wake socket; the Hook connects after it settled the ticket.
pub(super) struct Wake {
    listener: UnixListener,
    path: PathBuf,
}
impl Wake {
    pub(super) fn bind(ticket: &Ticket) -> Result<Self> {
        let handle = fs::File::open(&ticket.directory)?;
        let name = ticket.name(SOCKET);
        let listener = UnixListener::bind(address(&ticket.directory, &handle, &name))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path: ticket.path(SOCKET),
        })
    }
    pub(super) fn wait(&self, ticket: &Ticket, window: Duration) -> Result<()> {
        let end = Instant::now() + window;
        while !ticket.is_settled() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.poll(left)?;
        }
        Ok(())
    }
    pub(super) fn poll(&self, left: Duration) -> Result<()> {
        let millis = i32::try_from(left.as_millis().saturating_add(1)).unwrap_or(i32::MAX);
        let mut descriptor = libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: descriptor is a live pollfd and its listener remains open across this call.
        if unsafe { libc::poll(&mut descriptor, 1, millis) } < 0 {
            let error = io::Error::last_os_error();
            return interrupted(error);
        }
        // Any connection is only a hint; the ticket files decide the outcome.
        let _ = self.listener.accept();
        Ok(())
    }
}
impl Drop for Wake {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn interrupted(error: io::Error) -> Result<()> {
    if error.kind() == io::ErrorKind::Interrupted {
        return Ok(());
    }
    Err(error.into())
}

/// A deep registry keeps a short socket address through the open directory descriptor.
pub(super) fn address(directory: &Path, handle: &fs::File, name: &str) -> PathBuf {
    let direct = directory.join(name);
    if direct.as_os_str().len() < SUN_PATH_LIMIT {
        return direct;
    }
    Path::new("/proc/self/fd")
        .join(handle.as_raw_fd().to_string())
        .join(name)
}
