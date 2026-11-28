//! Single-instance guard: while one launcher is open, starting a second one
//! does nothing instead of stacking another panel.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// Take the session's launcher lock. `None` means another instance is open.
///
/// Without `XDG_RUNTIME_DIR`, or where the lock fails for a reason other than
/// "already held", there is no guard and the launcher starts as usual.
pub fn acquire() -> Option<File> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    lock(&dir)
}

/// Advisory `flock` on `<dir>/wlaunch.lock`. The kernel drops it when the
/// holder exits, so a crash cannot leave a stale lock behind.
fn lock(dir: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("wlaunch.lock"))
        .ok()?;
    match file.try_lock() {
        // Another launcher holds the lock.
        Err(TryLockError::WouldBlock) => None,
        // Locked, or locking is unsupported here (the filesystem): run.
        _ => Some(file),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second launcher must see the lock as taken; dropping the holder
    /// releases it, which is what happens when the first launcher exits.
    #[test]
    fn second_lock_is_refused_until_the_holder_is_dropped() {
        let dir = std::env::temp_dir().join(format!("wlaunch-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = lock(&dir).expect("first instance takes the lock");
        assert!(lock(&dir).is_none(), "second instance must be refused");
        drop(first);
        assert!(lock(&dir).is_some(), "lock is released with the holder");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
