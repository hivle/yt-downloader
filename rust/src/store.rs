//! Writing the app's own small files so that they are never left half-written.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once Uninstall has started: from then on nothing may be written again.
static GONE: AtomicBool = AtomicBool::new(false);

pub fn stop_writing() {
    GONE.store(true, Ordering::SeqCst);
}

pub fn stopped() -> bool {
    GONE.load(Ordering::SeqCst)
}

/// Replaces `path` in one step: a crash or power cut leaves the old file or
/// the new one, never a part of it.
pub fn write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if stopped() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let staged: PathBuf = path.with_file_name(name);
    std::fs::write(&staged, contents)?;
    std::fs::rename(&staged, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })
}

/// Renames, trying again for a few seconds: on Windows a virus scanner often
/// holds a file for a moment right after it was written.
pub fn rename_patiently(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(_) if cfg!(windows) && tries < 10 && from.exists() => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn replaces_a_file_and_leaves_nothing_else() {
        let dir = std::env::temp_dir().join(format!("ytd-store-{}", std::process::id()));
        let file = dir.join("a.json");
        super::write(&file, b"one").unwrap();
        super::write(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
