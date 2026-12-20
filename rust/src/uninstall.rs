//! Removes the app and everything it put on the computer. Downloaded videos
//! are never touched, nor is an ffmpeg the user installed themselves. Only runs
//! after the user confirms it in the window.

use std::fs;
use std::path::Path;

use crate::{tools, updates};

/// What the app keeps in its data folder. Only these are deleted, so anything
/// else a user may have put there survives.
const DATA_ITEMS: &[&str] = &[
    "yt-dlp",
    "thumbs",
    "ffmpeg",
    "ffmpeg.exe",
    "settings.json",
    "history.json",
    "last-update-check.txt",
    "log.txt",
    "icon.png",
];

fn remove(path: &Path) {
    let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
}

pub fn run() {
    let data = tools::app_dir();
    for item in DATA_ITEMS {
        remove(&data.join(item));
    }
    let _ = fs::remove_dir(&data); // only succeeds once it is empty

    #[cfg(target_os = "linux")]
    crate::linux::remove_launcher();
    #[cfg(windows)]
    crate::winnotify::unregister();

    let Ok(exe) = updates::exe_path() else { return };

    // A running program can't delete its own file on Windows, nor the log it
    // has open: a hidden command does both a moment after the app has closed.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let script = format!(
            "/C ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" & del /f /q \"{}\" & rmdir \"{}\"",
            exe.display(),
            data.join("log.txt").display(),
            data.display()
        );
        let _ = Command::new("cmd")
            .raw_arg(script)
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(windows))]
    {
        // On macOS the program sits inside an .app folder: remove that whole folder.
        let bundle = exe.ancestors().find(|p| p.extension().map(|e| e == "app").unwrap_or(false));
        match bundle {
            Some(app) if cfg!(target_os = "macos") => remove(app),
            _ => remove(&exe),
        }
    }
}
