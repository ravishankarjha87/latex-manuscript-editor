use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LockError {
    #[error("A LaTeX build is currently in progress; deferring package update.")]
    BuildInProgress,
    #[error("I/O error acquiring TeX lock: {0}")]
    Io(#[from] std::io::Error),
}

/// Coordinates LaTeX builds and TeX Live package updates across processes using
/// BSD `flock` on Linux.
///
/// Builds acquire a shared lock (`LOCK_SH`) so multiple builds do not block each other,
/// while package updates attempt a non-blocking exclusive lock (`LOCK_EX | LOCK_NB`)
/// and defer immediately if any build holds the lock.
pub struct TexLockGuard {
    _file: File,
    meta_path: Option<PathBuf>,
}

impl TexLockGuard {
    /// Acquires a shared lock for a LaTeX compilation build, waiting if an update
    /// currently holds the exclusive lock.
    pub fn acquire_build(lock_path: &Path) -> Result<Self, LockError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;

        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
        if rc != 0 {
            return Err(LockError::Io(std::io::Error::last_os_error()));
        }

        let meta_path = lock_path.with_extension("active_build");
        if let Ok(mut mf) = File::create(&meta_path) {
            let _ = writeln!(mf, "pid={}", std::process::id());
        }

        Ok(Self {
            _file: file,
            meta_path: Some(meta_path),
        })
    }

    /// Attempts to acquire an exclusive lock for a TeX Live package update without blocking.
    /// Returns `Err(LockError::BuildInProgress)` if a build currently holds the lock.
    pub fn try_acquire_updater(lock_path: &Path) -> Result<Self, LockError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;

        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) || err.raw_os_error() == Some(libc::EAGAIN) {
                return Err(LockError::BuildInProgress);
            }
            return Err(LockError::Io(err));
        }

        Ok(Self {
            _file: file,
            meta_path: None,
        })
    }
}

impl Drop for TexLockGuard {
    fn drop(&mut self) {
        if let Some(ref meta_path) = self.meta_path {
            let _ = fs::remove_file(meta_path);
        }
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn active_build_defers_updater_then_allows_after_drop() {
        let dir = tempdir().unwrap();
        let lock_path = dir.path().join("texlive.lock");

        let build_guard = TexLockGuard::acquire_build(&lock_path).unwrap();
        let updater_attempt = TexLockGuard::try_acquire_updater(&lock_path);
        assert!(matches!(updater_attempt, Err(LockError::BuildInProgress)));

        drop(build_guard);

        let updater_guard = TexLockGuard::try_acquire_updater(&lock_path);
        assert!(updater_guard.is_ok());
    }
}
