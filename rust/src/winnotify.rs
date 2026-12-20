//! Windows: lets the app's notices carry its own name and icon. Windows only
//! names a notice's sender after an app it knows, and an app that wasn't put
//! in place by an installer is unknown, so notices would show up as coming from
//! "Windows PowerShell". Registering a name and icon for the app's id under the
//! user's own settings fixes that, with no installer and no admin rights.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::tools;

/// The id notices are sent under.
pub const APP_ID: &str = "YtDownloader.App";
const KEY: &str = r"HKCU\Software\Classes\AppUserModelId\YtDownloader.App";
const ICON: &[u8] = include_bytes!("../assets/icon.png");

static READY: AtomicBool = AtomicBool::new(false);

/// Whether notices can be sent under the app's own name.
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

fn reg(args: &[&str]) -> bool {
    Command::new("reg")
        .args(args)
        .creation_flags(0x0800_0000) // no console window
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Records the app's name and icon for its notices. Cheap, and safe to repeat.
pub fn register() {
    let dir = tools::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    let icon = dir.join("icon.png");
    if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
        let _ = std::fs::write(&icon, ICON);
    }
    let icon = icon.to_string_lossy().into_owned();
    let ok = reg(&["add", KEY, "/v", "DisplayName", "/t", "REG_SZ", "/d", "YT Downloader", "/f"])
        && reg(&["add", KEY, "/v", "IconUri", "/t", "REG_SZ", "/d", &icon, "/f"]);
    READY.store(ok, Ordering::Relaxed);
}

/// Takes the registration away again (Uninstall).
pub fn unregister() {
    let _ = reg(&["delete", KEY, "/f"]);
}
