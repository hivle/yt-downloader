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
    "deno",
    "deno.exe",
    "last-ffmpeg-check.txt",
    "history.bad.json",
    "running.lock",
    "open-request.txt",
    // Only there while something is being fetched or was broken off.
    "yt-dlp.new",
    "yt-dlp.old",
    "yt-dlp-download.zip",
    "ffmpeg.new",
    "ffmpeg-download.tmp",
    "deno.new",
    "deno-download.zip",
    "settings.json.tmp",
    "history.json.tmp",
];

fn remove(path: &Path) {
    let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
}

pub fn run() {
    crate::store::stop_writing();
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

    // The version before an update that hasn't been restarted into yet.
    let previous = updates::sibling(&exe, ".old");
    remove(&previous);

    // A running program can't delete its own file on Windows, nor can anything
    // that is still in use be deleted: a hidden command does the rest a moment
    // after the app has closed.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut steps = vec!["ping -n 3 127.0.0.1 >nul".to_string()];
        let mut cmd = Command::new(crate::win::system_program("cmd.exe"));
        // Each path is handed over in a variable of its own: written into the
        // command itself, a % or & in a folder's name would change its meaning.
        let mut step = |what: &str, path: &Path| {
            let name = format!("YTD_PATH_{}", steps.len());
            steps.push(format!("{what} \"%{name}%\""));
            cmd.env(name, path);
        };
        step("del /f /q", &exe);
        step("del /f /q", &previous);
        for item in DATA_ITEMS {
            let path = data.join(item);
            if path.is_dir() {
                step("rmdir /s /q", &path);
            } else if path.exists() {
                step("del /f /q", &path);
            }
        }
        step("rmdir", &data);
        let _ = cmd
            .raw_arg(format!("/D /V:OFF /S /C \"{}\"", steps.join(" & ")))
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
