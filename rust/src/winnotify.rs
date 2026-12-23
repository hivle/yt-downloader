//! Windows: lets the app's notices carry its own name and icon. Windows only
//! names a notice's sender after an app it knows, and an app that wasn't put
//! in place by an installer is unknown, so notices would show up as coming from
//! "Windows PowerShell". Registering a name and icon for the app's id under the
//! user's own settings fixes that, with no installer and no admin rights.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{store, tools, win};

/// The id notices are sent under.
pub const APP_ID: &str = "YtDownloader.App";
const KEY: &str = r"Software\Classes\AppUserModelId\YtDownloader.App";
const ICON: &[u8] = include_bytes!("../assets/icon.png");

static READY: AtomicBool = AtomicBool::new(false);

/// Whether notices can be sent under the app's own name.
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

/// Records the app's name and icon for its notices. Cheap, and safe to repeat.
pub fn register() {
    let dir = tools::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    let icon = dir.join("icon.png");
    if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
        let _ = store::write(&icon, ICON);
    }
    let icon = icon.to_string_lossy().into_owned();
    let ok = win::set_user_text(KEY, "DisplayName", "YT Downloader") && win::set_user_text(KEY, "IconUri", &icon);
    READY.store(ok, Ordering::Relaxed);
}

/// Takes the registration away again (Uninstall).
pub fn unregister() {
    win::delete_user_key(KEY);
}
