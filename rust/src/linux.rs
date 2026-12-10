//! Linux desktop integration. A Linux program file can't carry an icon, so the
//! window, dock and app menu take theirs from a launcher entry. This writes one
//! (and the icon) into the user's own data folder, pointing at wherever the
//! program currently lives.

use std::fs;
use std::path::Path;

/// Must match the window's application id so desktops pair the two.
pub const APP_ID: &str = "yt-downloader";

const ICON: &[u8] = include_bytes!("../assets/icon.png");

/// Quotes a path for the Exec line of a desktop entry.
fn exec_quote(path: &Path) -> String {
    let mut out = String::from("\"");
    for ch in path.to_string_lossy().chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn write_if_changed(path: &Path, contents: &[u8]) {
    if fs::read(path).map(|old| old == contents).unwrap_or(false) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, contents);
}

/// Installs or refreshes the launcher entry and icon. Failures are ignored: the
/// app works without them, just with a generic icon.
/// Removes what `install_launcher` wrote.
pub fn remove_launcher() {
    let Some(data) = dirs::data_dir() else { return };
    let _ = std::fs::remove_file(data.join("icons/hicolor/256x256/apps").join(format!("{APP_ID}.png")));
    let _ = std::fs::remove_file(data.join("applications").join(format!("{APP_ID}.desktop")));
}

pub fn install_launcher() {
    let Some(data) = dirs::data_dir() else { return };
    let Ok(exe) = std::env::current_exe() else { return };

    write_if_changed(
        &data.join("icons/hicolor/256x256/apps").join(format!("{APP_ID}.png")),
        ICON,
    );
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=YT Downloader\n\
         Comment=Download videos and audio with yt-dlp\n\
         Exec={} %u\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=AudioVideo;Network;\n\
         StartupWMClass={APP_ID}\n",
        exec_quote(&exe)
    );
    write_if_changed(
        &data.join("applications").join(format!("{APP_ID}.desktop")),
        entry.as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::exec_quote;
    use std::path::Path;

    #[test]
    fn quotes_awkward_paths() {
        assert_eq!(exec_quote(Path::new("/opt/yt downloader/app")), "\"/opt/yt downloader/app\"");
        assert_eq!(exec_quote(Path::new("/a/b$c\"d")), "\"/a/b\\$c\\\"d\"");
    }
}
