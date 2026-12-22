use std::fs::File;
use std::fs::OpenOptions;
use std::path::Path;
use std::path::PathBuf;

use yoondb_core::default_lock_path;

pub struct ServeLock {
    file: File,
    path: PathBuf,
}

impl ServeLock {
    pub fn acquire(db_path: &Path) -> Result<Self, String> {
        let lock_path = default_lock_path(db_path);
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create lock directory: {e}"))?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("failed to open lock file {}: {e}", lock_path.display()))?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|_| {
            format!(
                "database lock already held at {} (another `yoondb serve` instance is running)",
                lock_path.display()
            )
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ServeLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Non-blocking check for direct CLI access: errors with `--endpoint` guidance if `yoondb serve` owns the DB.
pub fn check_not_served(db_path: &Path) -> Result<(), String> {
    let lock_path = default_lock_path(db_path);
    if !lock_path.exists() {
        return Ok(());
    }
    let file = match OpenOptions::new().read(true).write(true).open(&lock_path) {
        Ok(f) => f,
        Err(_) => return Ok(()),
    };
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            Ok(())
        }
        Err(_) => Err(
            "Database is currently served by `yoondb serve`; pass `--endpoint http://127.0.0.1:4100` to connect"
                .to_string(),
        ),
    }
}
