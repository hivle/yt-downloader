//! Tells the user when a newer build of the app exists. Nothing here ever
//! installs by itself: `install` only runs when the user presses the button.

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::store::rename_patiently;
use crate::tools;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The app's public page, where every system's download is.
pub const DOWNLOAD_PAGE: &str = "https://henrywu.app/yt-downloader/";

/// Answers with the newest published build number and nothing else.
const LATEST_URL: &str = "https://henrywu.app/download/yt-downloader-version.txt";

/// Where the newest version's files are. Always the newest: the site takes
/// them from the same release as the number above.
const FILES_URL: &str = "https://henrywu.app/download";

/// Where the program file lives, captured at startup. After an update the running
/// program has been renamed aside, and asking the system then gives the old name.
static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn remember_exe() {
    EXE.get_or_init(|| std::env::current_exe().ok());
}

pub(crate) fn exe_path() -> Res<PathBuf> {
    EXE.get_or_init(|| std::env::current_exe().ok())
        .clone()
        .ok_or_else(|| "couldn't find the program's own file".into())
}

/// Build number baked in by the release build. Local builds have none and never
/// report updates.
pub fn current_build() -> Option<u64> {
    option_env!("YTD_BUILD").and_then(|s| s.trim().parse().ok())
}

/// The newest build number, if it is newer than this one.
pub fn newer_build() -> Res<Option<u64>> {
    let Some(current) = current_build() else { return Ok(None) };
    let text = tools::agent(true).get(LATEST_URL).call()?.into_string()?;
    let latest: u64 = text.trim().parse()?;
    Ok((latest > current).then_some(latest))
}

fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("YtDownloader-windows.exe"),
        ("linux", "x86_64") => Some("YtDownloader-linux-x64.tar.gz"),
        _ => None,
    }
}

/// Whether this system can replace its own program file. Elsewhere (macOS app
/// bundles, other processors) the user is sent to the download page instead.
pub fn can_self_install() -> bool {
    asset_name().is_some()
}

pub(crate) fn sibling(exe: &PathBuf, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

/// Downloads the newest version and swaps it in for the running program file.
/// The new version starts being used the next time the app is launched.
pub fn install() -> Res<()> {
    let asset = asset_name().ok_or("this system can't update itself")?;
    let exe = exe_path()?;
    let url = format!("{FILES_URL}/{asset}");
    let download = sibling(&exe, ".download");
    let new = sibling(&exe, ".new");
    let old = sibling(&exe, ".old");

    let result = (|| -> Res<()> {
        tools::download(&url, &download)?;
        if asset.ends_with(".tar.gz") {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(&download)?));
            let mut found = false;
            for entry in tar.entries()? {
                let mut entry = entry?;
                if entry.path()?.file_name().and_then(|n| n.to_str()) == Some("yt-downloader") {
                    std::io::copy(&mut entry, &mut fs::File::create(&new)?)?;
                    found = true;
                    break;
                }
            }
            if !found {
                return Err("the download didn't contain the app".into());
            }
        } else {
            rename_patiently(&download, &new)?;
        }
        if fs::metadata(&new)?.len() < 1_000_000 {
            return Err("the download looks incomplete".into());
        }
        tools::make_executable(&new);

        // A running program can be renamed but not overwritten (on Windows), so
        // move it aside, put the new one in place, and undo that if it fails.
        let _ = fs::remove_file(&old);
        rename_patiently(&exe, &old)?;
        if let Err(e) = rename_patiently(&new, &exe) {
            let _ = rename_patiently(&old, &exe);
            return Err(e.into());
        }
        Ok(())
    })();

    let _ = fs::remove_file(&download);
    let _ = fs::remove_file(&new);
    result
}

/// Removes the previous version left behind by an update.
pub fn cleanup_after_update() {
    if let Ok(exe) = exe_path() {
        let _ = fs::remove_file(sibling(&exe, ".old"));
    }
}

/// Tells a new copy that the one starting it is about to end.
pub const RELAUNCHED: &str = "--relaunched";

/// Starts the (possibly just updated) program again.
pub fn relaunch() -> Res<()> {
    std::process::Command::new(exe_path()?).arg(RELAUNCHED).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DOWNLOAD_PAGE, FILES_URL, LATEST_URL};

    #[test]
    fn everything_comes_from_the_apps_own_site() {
        for address in [DOWNLOAD_PAGE, FILES_URL, LATEST_URL] {
            assert!(address.starts_with("https://henrywu.app/"), "{address}");
        }
    }
}
