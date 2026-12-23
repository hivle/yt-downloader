//! Finds, downloads and updates the two helper programs: yt-dlp and ffmpeg.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::store::rename_patiently;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A download that failed because of the connection, as opposed to a file that
/// arrived and couldn't be put in place.
#[derive(Debug)]
pub enum NoLuck {
    /// The other side couldn't be reached at all.
    Unreachable(String),
    /// The connection was lost on the way.
    BrokeOff(String),
}

impl std::fmt::Display for NoLuck {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            NoLuck::Unreachable(e) | NoLuck::BrokeOff(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for NoLuck {}

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

pub fn app_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("YtDownloader")
}

fn ytdlp_dir() -> PathBuf {
    app_dir().join("yt-dlp")
}

/// Release asset holding the unpacked ("onedir") yt-dlp build for this system.
/// The unpacked build starts much faster than the single-file one.
fn ytdlp_asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("yt-dlp_win.zip"),
        ("linux", "x86_64") => Some("yt-dlp_linux.zip"),
        ("linux", "aarch64") => Some("yt-dlp_linux_aarch64.zip"),
        ("macos", _) => Some("yt-dlp_macos.zip"),
        _ => None,
    }
}

/// The yt-dlp executable inside its folder, whatever this system's build calls it.
pub fn ytdlp_path() -> Option<PathBuf> {
    let dir = ytdlp_dir();
    ["yt-dlp.exe", "yt-dlp_linux", "yt-dlp_linux_aarch64", "yt-dlp_macos", "yt-dlp"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

pub fn ytdlp_version() -> Option<String> {
    fs::read_to_string(ytdlp_dir().join("VERSION.txt"))
        .ok()
        .map(|s| s.trim().to_string())
}

fn local_ffmpeg() -> PathBuf {
    app_dir().join(format!("ffmpeg{EXE}"))
}

/// ffmpeg next to the app, already on the system, or the copy this app downloaded.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let name = format!("ffmpeg{EXE}");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(&name));
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&paths).map(|d| d.join(&name)));
    }
    if cfg!(target_os = "macos") {
        // Apps started from Finder don't inherit the shell's PATH.
        candidates.push("/opt/homebrew/bin/ffmpeg".into());
        candidates.push("/usr/local/bin/ffmpeg".into());
    }
    candidates.push(local_ffmpeg());
    candidates.into_iter().find(|p| p.is_file())
}

/// The address to use from a Windows proxy setting, which is either one
/// "host:port" for everything or a list like "http=a:80;https=b:81;socks=c:82".
#[cfg(any(windows, test))]
pub(crate) fn pick_proxy(setting: &str) -> Option<String> {
    let setting = setting.trim();
    if setting.is_empty() {
        return None;
    }
    let with_scheme = |address: &str, scheme: &str| {
        if address.contains("://") { address.to_string() } else { format!("{scheme}://{address}") }
    };
    if !setting.contains('=') {
        return Some(with_scheme(setting, "http"));
    }
    let find = |name: &str| {
        setting.split(';').filter_map(|p| p.trim().split_once('=')).find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1.trim())
    };
    find("https")
        .or_else(|| find("http"))
        .map(|a| with_scheme(a, "http"))
        .or_else(|| find("socks").map(|a| with_scheme(a, "socks5")))
}

pub(crate) fn agent(follow_redirects: bool) -> ureq::Agent {
    #[allow(unused_mut)]
    let mut builder = ureq::AgentBuilder::new().try_proxy_from_env(true);
    // Browsers and yt-dlp follow the proxy set in Windows; so must setup.
    #[cfg(windows)]
    {
        let from_env = ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
            .iter()
            .any(|n| std::env::var_os(n).is_some_and(|v| !v.is_empty()));
        if !from_env {
            if let Some(proxy) = crate::win::system_proxy().and_then(|p| ureq::Proxy::new(p).ok()) {
                builder = builder.proxy(proxy);
            }
        }
    }
    builder
        .redirects(if follow_redirects { 8 } else { 0 })
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .user_agent("YtDownloader/1.0")
        .build()
}

/// The file being fetched right now, as (what it is, bytes so far, total bytes
/// if the server said). Lets the window show progress during setup.
pub static DOWNLOAD_PROGRESS: std::sync::Mutex<Option<(&'static str, u64, Option<u64>)>> =
    std::sync::Mutex::new(None);

pub(crate) fn download(url: &str, dest: &Path) -> Res<()> {
    let what = if url.to_lowercase().contains("ffmpeg") {
        "ffmpeg"
    } else if url.contains("deno") {
        "the sign-in helper"
    } else if url.contains("YtDownloader") {
        "the new version"
    } else {
        "yt-dlp"
    };
    let result = (|| -> Res<()> {
        let resp = agent(true).get(url).call().map_err(|e| NoLuck::Unreachable(e.to_string()))?;
        let total = resp.header("content-length").and_then(|v| v.parse::<u64>().ok());
        let mut reader = resp.into_reader();
        let mut file = File::create(dest)?;
        let mut buffer = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        loop {
            let n = io::Read::read(&mut reader, &mut buffer).map_err(|e| NoLuck::BrokeOff(e.to_string()))?;
            if n == 0 {
                break;
            }
            io::Write::write_all(&mut file, &buffer[..n])?;
            done += n as u64;
            *DOWNLOAD_PROGRESS.lock().unwrap() = Some((what, done, total));
        }
        Ok(())
    })();
    *DOWNLOAD_PROGRESS.lock().unwrap() = None;
    result
}

/// Latest yt-dlp version, read from GitHub's "latest release" redirect.
fn latest_ytdlp_tag(asset: &str) -> Res<String> {
    let url = format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{asset}");
    let resp = agent(false).head(&url).call()?;
    let location = resp.header("location").unwrap_or_default().to_string();
    let tag = location
        .split("/releases/download/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("unexpected response from GitHub (HTTP {})", resp.status()))?;
    Ok(tag.to_string())
}

fn stamp_file() -> PathBuf {
    app_dir().join("last-update-check.txt")
}

fn younger_than(path: &Path, max_age: Duration) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|age| age < max_age)
        .unwrap_or(false)
}

#[cfg(unix)]
pub(crate) fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
}
#[cfg(not(unix))]
pub(crate) fn make_executable(_path: &Path) {}

fn unzip(zip_path: &Path, dest: &Path) -> Res<()> {
    let mut archive = zip::ZipArchive::new(File::open(zip_path)?)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else { continue };
        let out = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        io::copy(&mut entry, &mut File::create(&out)?)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

const YTDLP_NAMES: [&str; 5] = ["yt-dlp.exe", "yt-dlp_linux", "yt-dlp_linux_aarch64", "yt-dlp_macos", "yt-dlp"];

/// Where a new yt-dlp waits, complete, until it can take the old one's place.
fn ytdlp_staging() -> PathBuf {
    app_dir().join("yt-dlp.new")
}

/// Downloads and unpacks yt-dlp, beside the one in use.
fn stage_ytdlp(asset: &str, tag: Option<&str>) -> Res<()> {
    let url = match tag {
        Some(t) => format!("https://github.com/yt-dlp/yt-dlp/releases/download/{t}/{asset}"),
        None => format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{asset}"),
    };
    let zip_path = app_dir().join("yt-dlp-download.zip");
    let staging = ytdlp_staging();
    let result = (|| -> Res<()> {
        let _ = fs::remove_dir_all(&staging);
        download(&url, &zip_path)?;
        unzip(&zip_path, &staging)?;
        let exe = YTDLP_NAMES
            .iter()
            .map(|n| staging.join(n))
            .find(|p| p.is_file())
            .ok_or("yt-dlp program missing from the release zip")?;
        make_executable(&exe);
        // (written last: with it, the copy is complete)
        fs::write(staging.join("VERSION.txt"), tag.unwrap_or("unknown"))?;
        Ok(())
    })();
    let _ = fs::remove_file(&zip_path);
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Whether a new yt-dlp is waiting for `place_ytdlp`.
pub fn ytdlp_staged() -> bool {
    ytdlp_staging().join("VERSION.txt").is_file()
}

/// Puts the new yt-dlp in place by renaming folders, and the old one back if
/// that fails. Nothing may be running from the old one. Quick.
pub fn place_ytdlp(log: &dyn Fn(String)) -> Res<()> {
    let old = app_dir().join("yt-dlp.old");
    let (staging, target) = (ytdlp_staging(), ytdlp_dir());
    let _ = fs::remove_dir_all(&old);
    if target.exists() {
        rename_patiently(&target, &old)?;
    }
    if let Err(e) = rename_patiently(&staging, &target) {
        if old.exists() && !target.exists() {
            let _ = fs::rename(&old, &target);
        }
        return Err(e.into());
    }
    let _ = fs::remove_dir_all(&old);
    let _ = fs::write(stamp_file(), "checked");
    log(format!("yt-dlp {} installed.", ytdlp_version().unwrap_or_default()));
    Ok(())
}

/// Whether a ready-made yt-dlp exists for this kind of computer at all.
pub fn ytdlp_available() -> bool {
    ytdlp_asset().is_some()
}

/// Whether yt-dlp is missing or hasn't been compared with the newest one today.
pub fn ytdlp_check_due() -> bool {
    ytdlp_available() && (ytdlp_path().is_none() || !younger_than(&stamp_file(), Duration::from_secs(24 * 3600)))
}

/// Makes the next `ensure_ytdlp` really look for a newer yt-dlp, even if one
/// was already looked for today. With `broken`, the copy that is there counts
/// as damaged and is replaced whatever its version.
pub fn recheck_ytdlp(broken: bool) {
    let _ = fs::remove_file(stamp_file());
    if broken {
        let _ = fs::remove_file(ytdlp_dir().join("VERSION.txt"));
    }
}

/// Looks for a newer yt-dlp, or for one at all, and gets it ready to be put in
/// place (see `ytdlp_staged`). Doesn't touch the one in use.
pub fn fetch_ytdlp(log: &dyn Fn(String)) -> Res<()> {
    fs::create_dir_all(app_dir())?;
    let current = ytdlp_path().map(|_| ytdlp_version().unwrap_or_else(|| "unknown".into()));
    let asset = ytdlp_asset().ok_or("yt-dlp has no ready-made build for this kind of computer")?;
    let latest = latest_ytdlp_tag(asset);
    match (&current, latest) {
        (Some(cur), Ok(new)) if *cur == new => {
            log(format!("yt-dlp {cur} is up to date."));
            let _ = fs::write(stamp_file(), "checked");
            Ok(())
        }
        (Some(cur), Ok(new)) => {
            log(format!("Updating yt-dlp {cur} → {new}…"));
            stage_ytdlp(asset, Some(&new))
        }
        (Some(_), Err(e)) => Err(NoLuck::Unreachable(format!("the update check failed: {e}")).into()),
        (None, latest) => {
            log("Downloading yt-dlp…".into());
            stage_ytdlp(asset, latest.ok().as_deref())
        }
    }
}

fn local_deno() -> PathBuf {
    app_dir().join(format!("deno{EXE}"))
}

/// What YouTube downloads need when signed in: yt-dlp has to run a piece of the
/// site's own JavaScript, and Deno is what it runs it with. Without a login
/// yt-dlp manages without. The app's own copy, if it has been fetched.
pub fn deno_path() -> Option<PathBuf> {
    Some(local_deno()).filter(|p| p.is_file())
}

/// Fetches Deno (about 40 MB, once) unless it is there or on the system, where
/// yt-dlp finds it by itself. Downloads that need it at the same time wait for
/// the one that fetches it.
pub fn ensure_deno(log: &dyn Fn(String)) -> Res<()> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("deno{EXE}");
    let on_system = std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(&name).is_file()));
    if on_system || deno_path().is_some() {
        return Ok(());
    }
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => return Err("the sign-in helper has no ready-made build for this kind of computer".into()),
    };
    let archive = app_dir().join("deno-download.zip");
    let staged = app_dir().join("deno.new");
    let result = (|| -> Res<()> {
        fs::create_dir_all(app_dir())?;
        log("Downloading the sign-in helper (Deno)…".into());
        download(&format!("https://github.com/denoland/deno/releases/latest/download/deno-{target}.zip"), &archive)?;
        let mut zip = zip::ZipArchive::new(File::open(&archive)?)?;
        io::copy(&mut zip.by_name(&name)?, &mut File::create(&staged)?)?;
        make_executable(&staged);
        rename_patiently(&staged, &local_deno())?;
        log("Sign-in helper ready.".into());
        Ok(())
    })();
    let _ = fs::remove_file(&archive);
    let _ = fs::remove_file(&staged);
    result
}

/// Where to get a ready-made ffmpeg for this system: (url, kind).
fn ffmpeg_source() -> Option<(&'static str, &'static str)> {
    const YTDLP_BUILDS: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest";
    const MAC_BUILDS: &str = "https://github.com/eugeneware/ffmpeg-static/releases/latest/download";
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some((const_format(YTDLP_BUILDS, "ffmpeg-master-latest-win64-gpl.zip"), "zip")),
        ("linux", "x86_64") => Some((const_format(YTDLP_BUILDS, "ffmpeg-master-latest-linux64-gpl.tar.xz"), "tar.xz")),
        ("linux", "aarch64") => Some((const_format(YTDLP_BUILDS, "ffmpeg-master-latest-linuxarm64-gpl.tar.xz"), "tar.xz")),
        ("macos", "aarch64") => Some((const_format(MAC_BUILDS, "ffmpeg-darwin-arm64.gz"), "gz")),
        ("macos", "x86_64") => Some((const_format(MAC_BUILDS, "ffmpeg-darwin-x64.gz"), "gz")),
        _ => None,
    }
}

fn const_format(base: &str, file: &str) -> &'static str {
    Box::leak(format!("{base}/{file}").into_boxed_str())
}

fn extract_ffmpeg(archive: &Path, kind: &str, dest: &Path) -> Res<()> {
    let wanted = format!("bin/ffmpeg{EXE}");
    match kind {
        "zip" => {
            let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
            let name = zip
                .file_names()
                .find(|n| n.ends_with(&wanted))
                .map(str::to_string)
                .ok_or("ffmpeg not found inside the download")?;
            io::copy(&mut zip.by_name(&name)?, &mut File::create(dest)?)?;
        }
        "tar.xz" => {
            let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(File::open(archive)?));
            let mut found = false;
            for entry in tar.entries()? {
                let mut entry = entry?;
                if entry.path()?.to_string_lossy().ends_with(&wanted) {
                    io::copy(&mut entry, &mut File::create(dest)?)?;
                    found = true;
                    break;
                }
            }
            if !found {
                return Err("ffmpeg not found inside the download".into());
            }
        }
        _ => {
            let mut gz = flate2::read::GzDecoder::new(File::open(archive)?);
            let mut out = File::create(dest)?;
            let mut buf = [0u8; 1 << 16];
            loop {
                let n = gz.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                io::Write::write_all(&mut out, &buf[..n])?;
            }
        }
    }
    make_executable(dest);
    Ok(())
}

/// Gets ffmpeg if this computer has none.
pub fn ensure_ffmpeg(log: &dyn Fn(String)) -> Res<()> {
    if let Some(p) = find_ffmpeg() {
        log(format!("Using ffmpeg at {}.", p.display()));
        return Ok(());
    }
    log("ffmpeg not found — downloading (large, one-time)…".into());
    install_ffmpeg(log)
}

/// Whether the app's own ffmpeg is in use and more than a month old. Asked for
/// at most once a day, so that a refresh that keeps failing isn't repeated.
pub fn ffmpeg_refresh_due() -> bool {
    let local = local_ffmpeg();
    let asked = app_dir().join("last-ffmpeg-check.txt");
    let due = find_ffmpeg() == Some(local.clone())
        && !younger_than(&local, Duration::from_secs(30 * 24 * 3600))
        && !younger_than(&asked, Duration::from_secs(24 * 3600));
    if due {
        let _ = fs::write(asked, "checked");
    }
    due
}

/// Fetches ffmpeg and puts it in place, over an older copy if there is one.
/// The older copy stays until the new one is complete.
pub fn install_ffmpeg(log: &dyn Fn(String)) -> Res<()> {
    let (url, kind) = ffmpeg_source().ok_or("no ready-made ffmpeg for this kind of computer; please install ffmpeg")?;
    fs::create_dir_all(app_dir())?;
    let archive = app_dir().join("ffmpeg-download.tmp");
    let staged = app_dir().join("ffmpeg.new");

    let result = (|| -> Res<()> {
        download(url, &archive)?;
        log("Extracting ffmpeg…".into());
        extract_ffmpeg(&archive, kind, &staged)?;
        rename_patiently(&staged, &local_ffmpeg())?;
        Ok(())
    })();
    let _ = fs::remove_file(&archive);
    let _ = fs::remove_file(&staged);
    result?;
    log("ffmpeg ready.".into());
    Ok(())
}

/// Maps a browser identifier from the operating system to the name yt-dlp expects.
fn browser_from_id(id: &str) -> Option<&'static str> {
    let id = id.to_lowercase();
    // Order matters: "chromium" must be tested before "chrome".
    [
        ("chromium", "chromium"),
        ("chrome", "chrome"),
        ("msedge", "edge"),
        ("edge", "edge"),
        ("firefox", "firefox"),
        ("brave", "brave"),
        ("opera", "opera"),
        ("vivaldi", "vivaldi"),
        ("safari", "safari"),
    ]
    .iter()
    .find(|(needle, _)| id.contains(needle))
    .map(|(_, name)| *name)
}

#[cfg(not(windows))]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The system's default web browser, as a yt-dlp browser name, if it is one yt-dlp can read.
#[cfg(windows)]
pub fn default_browser() -> Option<&'static str> {
    browser_from_id(&crate::win::user_text(
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    )?)
}

/// The system's default web browser, as a yt-dlp browser name, if it is one yt-dlp can read.
#[cfg(target_os = "macos")]
pub fn default_browser() -> Option<&'static str> {
    // No handler recorded for https means the user never changed it from Safari.
    let out = command_output(
        "defaults",
        &["read", "com.apple.LaunchServices/com.apple.launchservices.secure", "LSHandlers"],
    )
    .unwrap_or_default();
    let mut handler: Option<String> = None;
    for block in out.split('}') {
        if block.contains("LSHandlerURLScheme = https;") {
            handler = block
                .lines()
                .find(|l| l.contains("LSHandlerRoleAll"))
                .and_then(|l| l.split('=').nth(1))
                .map(|v| v.trim().trim_matches(|c| c == '"' || c == ';').to_string());
        }
    }
    match handler {
        Some(id) => browser_from_id(&id),
        None => Some("safari"),
    }
}

/// The system's default web browser, as a yt-dlp browser name, if it is one yt-dlp can read.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn default_browser() -> Option<&'static str> {
    let out = command_output("xdg-settings", &["get", "default-web-browser"])?;
    browser_from_id(out.trim())
}

#[cfg(test)]
mod tests {
    use super::{browser_from_id, pick_proxy};

    #[test]
    fn reads_every_form_of_the_windows_proxy_setting() {
        assert_eq!(pick_proxy("10.0.0.1:8080").as_deref(), Some("http://10.0.0.1:8080"));
        assert_eq!(pick_proxy("http=a:80;https=b:81;socks=c:82").as_deref(), Some("http://b:81"));
        assert_eq!(pick_proxy("http=a:80").as_deref(), Some("http://a:80"));
        assert_eq!(pick_proxy("socks=127.0.0.1:1080").as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(pick_proxy("socks5://c:82").as_deref(), Some("socks5://c:82"));
        assert_eq!(pick_proxy("ftp=a:21"), None);
        assert_eq!(pick_proxy("  "), None);
    }

    #[test]
    fn maps_system_browser_ids() {
        assert_eq!(browser_from_id("ChromeHTML"), Some("chrome"));
        assert_eq!(browser_from_id("MSEdgeHTM"), Some("edge"));
        assert_eq!(browser_from_id("FirefoxURL-308046B0AF4A39CB"), Some("firefox"));
        assert_eq!(browser_from_id("BraveHTML"), Some("brave"));
        assert_eq!(browser_from_id("ChromiumHTM"), Some("chromium"));
        assert_eq!(browser_from_id("com.google.chrome"), Some("chrome"));
        assert_eq!(browser_from_id("com.apple.safari"), Some("safari"));
        assert_eq!(browser_from_id("com.microsoft.edgemac"), Some("edge"));
        assert_eq!(browser_from_id("chromium-browser.desktop"), Some("chromium"));
        assert_eq!(browser_from_id("vivaldi-stable.desktop"), Some("vivaldi"));
        assert_eq!(browser_from_id("some-unknown-thing"), None);
    }
}

/// Browsers on this computer whose saved logins yt-dlp can read, most promising
/// first: the default browser, then Firefox (its logins are the easiest to
/// read), then the rest.
pub fn installed_browsers() -> Vec<&'static str> {
    let home = dirs::home_dir().unwrap_or_default();
    let local = dirs::data_local_dir().unwrap_or_default();
    let config = dirs::config_dir().unwrap_or_default();
    let candidates: Vec<(&'static str, PathBuf)> = if cfg!(windows) {
        vec![
            ("firefox", config.join("Mozilla/Firefox/Profiles")),
            ("chrome", local.join("Google/Chrome/User Data")),
            ("edge", local.join("Microsoft/Edge/User Data")),
            ("brave", local.join("BraveSoftware/Brave-Browser/User Data")),
            ("vivaldi", local.join("Vivaldi/User Data")),
            ("opera", config.join("Opera Software/Opera Stable")),
            ("chromium", local.join("Chromium/User Data")),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            ("firefox", config.join("Firefox/Profiles")),
            ("chrome", config.join("Google/Chrome")),
            ("edge", config.join("Microsoft Edge")),
            ("brave", config.join("BraveSoftware/Brave-Browser")),
            ("vivaldi", config.join("Vivaldi")),
            ("opera", config.join("com.operasoftware.Opera")),
            ("chromium", config.join("Chromium")),
            ("safari", home.join("Library/Safari")),
        ]
    } else {
        vec![
            ("firefox", home.join(".mozilla/firefox")),
            ("firefox", home.join("snap/firefox/common/.mozilla/firefox")),
            ("chrome", config.join("google-chrome")),
            ("edge", config.join("microsoft-edge")),
            ("brave", config.join("BraveSoftware/Brave-Browser")),
            ("vivaldi", config.join("vivaldi")),
            ("opera", config.join("opera")),
            ("chromium", config.join("chromium")),
        ]
    };

    let mut found: Vec<&'static str> = Vec::new();
    for (name, path) in candidates {
        if path.is_dir() && !found.contains(&name) {
            found.push(name);
        }
    }
    if let Some(default) = default_browser() {
        if let Some(pos) = found.iter().position(|b| *b == default) {
            let b = found.remove(pos);
            found.insert(0, b);
        }
    }
    found
}
