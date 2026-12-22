#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
#[cfg(target_os = "linux")]
mod linux;
mod tools;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod uninstall;
mod updates;
#[cfg(windows)]
mod winnotify;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

slint::include_modules!();

const INFO_PREFIX: &str = "YTDL_INFO::";
const FILE_PREFIX: &str = "YTDL_FILE::";
const THUMB_PREFIX: &str = "YTDL_THUMB::";
const HEIGHT_PREFIX: &str = "YTDL_HEIGHT::";

/// (label, video height or "" for best, audio format or "", MP3 bitrate or "",
/// whether this is the higher-bitrate 1080p that YouTube gives Premium members).
/// Settings store a position in this list, so new entries go at the end.
const QUALITIES: &[(&str, &str, &str, &str, bool)] = &[
    ("Video – best available", "", "", "", false),
    ("Video – 2160p (4K)", "2160", "", "", false),
    ("Video – 1440p", "1440", "", "", false),
    ("Video – 1080p", "1080", "", "", false),
    ("Video – 720p", "720", "", "", false),
    ("Video – 480p", "480", "", "", false),
    ("Video – 360p", "360", "", "", false),
    ("Audio – best quality (original format)", "", "best", "", false),
    ("Audio – M4A (fast, no conversion)", "", "m4a", "", false),
    ("Audio – MP3 320 kbps", "", "mp3", "320K", false),
    ("Audio – MP3 192 kbps", "", "mp3", "192K", false),
    ("Audio – MP3 128 kbps", "", "mp3", "128K", false),
    ("Video – Premium", "", "", "", true),
];
/// The three lists the window can show, as (position in QUALITIES, name).
/// Video, short: what most people need.
const VIDEO_SHORT: &[(usize, &str)] = &[
    (12, "Premium · sign-in required"),
    (0, "Best"),
    (3, "Medium · 1080p"),
    (5, "Low · 480p"),
];
/// Video, with "More options": every resolution.
const VIDEO_FULL: &[(usize, &str)] = &[
    (12, "Premium · sign-in required"),
    (0, "Best available"),
    (1, "2160p (4K)"),
    (2, "1440p"),
    (3, "1080p"),
    (4, "720p"),
    (5, "480p"),
    (6, "360p"),
];
/// Audio only (music note lit), with the exact quality of each choice.
const AUDIO: &[(usize, &str)] = &[
    (7, "Best available (original format)"),
    (8, "M4A (no conversion)"),
    (9, "MP3 320 kbps"),
    (10, "MP3 192 kbps"),
    (11, "MP3 128 kbps"),
];
/// Each quality in a word or two, for the label beside the link box.
const SHORT_NAMES: [&str; 13] = [
    "Best", "4K", "1440p", "1080p", "720p", "480p", "360p", "Original", "M4A", "MP3 320", "MP3 192", "MP3 128",
    "Premium",
];
const DEFAULT_AUDIO: usize = 8;
const PREMIUM_NOTE: &str = "Requires sign-in and YouTube Premium";

fn is_audio(quality: usize) -> bool {
    !QUALITIES[quality].2.is_empty()
}

fn quality_view(audio: bool, full: bool) -> &'static [(usize, &'static str)] {
    match (audio, full) {
        (true, _) => AUDIO,
        (false, true) => VIDEO_FULL,
        (false, false) => VIDEO_SHORT,
    }
}

/// Position in QUALITIES of the entry selected in the window's list.
fn selected_quality(ui: &AppWindow) -> usize {
    let view = quality_view(ui.get_audio_mode(), ui.get_show_all_qualities());
    view[(ui.get_quality_index().max(0) as usize).min(view.len() - 1)].0
}

/// Fills the list for the current mode (video or audio; short or full) and
/// selects the remembered choice for that mode.
fn refresh_quality_list(ui: &AppWindow) {
    let audio = ui.get_audio_mode();
    let view = quality_view(audio, ui.get_show_all_qualities());
    let wanted = if audio { ui.get_audio_quality() } else { ui.get_video_quality() } as usize;
    let fallback = if audio { DEFAULT_AUDIO } else { DEFAULT_QUALITY };
    let index = view
        .iter()
        .position(|q| q.0 == wanted)
        .or_else(|| view.iter().position(|q| q.0 == fallback))
        .unwrap_or(0);
    let labels: Vec<SharedString> = view.iter().map(|q| q.1.into()).collect();
    ui.set_qualities(ModelRc::new(VecModel::from(labels)));
    ui.set_quality_index(index as i32);
    remember_selection(ui);
}

/// Records the list's current selection as the choice for the current mode.
fn remember_selection(ui: &AppWindow) {
    let quality = selected_quality(ui);
    if ui.get_audio_mode() {
        ui.set_audio_quality(quality as i32);
    } else {
        ui.set_video_quality(quality as i32);
    }
    ui.set_quality_short(SHORT_NAMES[quality].into());
    ui.set_quality_note(if QUALITIES[quality].4 { PREMIUM_NOTE } else { "" }.into());
}

/// Index into QUALITIES: 1080p. A video without 1080p gets the best it has below that.
const DEFAULT_QUALITY: usize = 3;
/// The default used to be 480p (index 5).
const OLD_DEFAULT_QUALITY: usize = 5;

/// Sign-in choices. Index 0: when a site demands a login, retry with the browser
/// logins found on this computer. Index 1: never use them.
const SIGN_IN: &[&str] = &["Automatic (only when a video needs it)", "Off"];

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    save_dir: Option<String>,
    quality: Option<usize>,
    sign_in_auto: Option<bool>,
    /// Bumped when a default changes, so the old default can be moved along once.
    defaults_version: Option<u32>,
    /// Show every resolution instead of the short list.
    more_qualities: Option<bool>,
    /// The audio choice (a position in QUALITIES), kept separately from the video one.
    audio_quality: Option<usize>,
    /// Whether "audio only" (the music note) is switched on.
    audio_mode: Option<bool>,
    on_top: Option<bool>,
    /// The window as it was last time: size of the full window, where it stood,
    /// and whether it was in mini mode.
    win_w: Option<f32>,
    win_h: Option<f32>,
    win_x: Option<i32>,
    win_y: Option<i32>,
    mini: Option<bool>,
    /// The "still running in the tray" notice has been shown once.
    tray_told: Option<bool>,
}

/// The quality to start with. Settings saved before the default moved from 480p
/// to 1080p still hold 480p; those are moved to 1080p once. A quality the user
/// picks after that is always kept, including 480p.
fn starting_quality(settings: &Settings) -> usize {
    match settings.quality.filter(|&i| i < QUALITIES.len()) {
        Some(q) if q == OLD_DEFAULT_QUALITY && settings.defaults_version.unwrap_or(0) < 1 => DEFAULT_QUALITY,
        Some(q) => q,
        None => DEFAULT_QUALITY,
    }
}

fn settings_path() -> PathBuf {
    tools::app_dir().join("settings.json")
}

fn load_settings() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_settings(ui: &AppWindow) {
    // The window's place and size are written separately, when the app closes.
    let old = load_settings();
    let s = Settings {
        win_w: old.win_w,
        win_h: old.win_h,
        win_x: old.win_x,
        win_y: old.win_y,
        mini: old.mini,
        tray_told: old.tray_told,
        save_dir: Some(ui.get_save_dir().to_string()),
        quality: Some(ui.get_video_quality().max(0) as usize),
        audio_quality: Some(ui.get_audio_quality().max(0) as usize),
        audio_mode: Some(ui.get_audio_mode()),
        sign_in_auto: Some(ui.get_browser_index() == 0),
        defaults_version: Some(1),
        more_qualities: Some(ui.get_show_all_qualities()),
        on_top: Some(ui.get_on_top()),
    };
    let _ = std::fs::create_dir_all(tools::app_dir());
    if let Ok(json) = serde_json::to_string_pretty(&s) {
        let _ = std::fs::write(settings_path(), json);
    }
}

/// Remembers the window for next time. `full_size` is the full window's size
/// while it is shrunk to mini mode.
fn save_window(ui: &AppWindow, full_size: Option<slint::LogicalSize>) {
    let window = ui.window();
    let mut s = load_settings();
    let mini = ui.get_mini();
    let size = if mini { full_size } else { Some(window.size().to_logical(window.scale_factor())) };
    // A maximized window's size isn't one to come back to.
    if let Some(size) = size.filter(|_| mini || !window.is_maximized()) {
        s.win_w = Some(size.width);
        s.win_h = Some(size.height);
    }
    let position = window.position();
    s.win_x = Some(position.x);
    s.win_y = Some(position.y);
    s.mini = Some(mini);
    if let Ok(json) = serde_json::to_string_pretty(&s) {
        let _ = std::fs::write(settings_path(), json);
    }
}

/// The end of a folder path, which is the part that tells folders apart.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if path.chars().count() <= 36 || parts.len() <= 2 {
        return path.to_string();
    }
    let sep = if path.contains('\\') { '\\' } else { '/' };
    format!("…{sep}{}{sep}{}", parts[parts.len() - 2], parts[parts.len() - 1])
}

fn set_save_dir(ui: &AppWindow, dir: &str) {
    ui.set_save_dir(dir.into());
    ui.set_save_dir_short(short_path(dir).into());
}

/// A file size in words: "34 MB", "1.2 GB".
fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

/// What a finished row says: what was saved and how big it is.
fn done_text(req: &Request, height: Option<&str>, files: &[PathBuf], note: Option<String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(note);
    if files.len() > 1 {
        parts.push(format!("{} files", files.len()));
    } else {
        match (req.audio.as_str(), height) {
            ("m4a", _) => parts.push("M4A".into()),
            ("mp3", _) => parts.push(format!("MP3 {} kbps", req.audio_quality.trim_end_matches(['K', 'k']))),
            ("best", _) => parts.push("Audio".into()),
            (_, Some(h)) if !h.is_empty() => parts.push(format!("{h}p")),
            _ => {}
        }
    }
    let bytes: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    if bytes > 0 {
        parts.push(size_text(bytes));
    }
    if parts.is_empty() { "Done".into() } else { parts.join(" · ") }
}

/// A system notice, used when a download ends while the window is out of sight.
fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        if let Err(e) = show_notice(&title, &body) {
            log_line(&format!("Couldn't show a notification: {e}"));
        }
    });
}

fn show_notice(title: &str, body: &str) -> Result<(), String> {
    let mut notice = notify_rust::Notification::new();
    notice.summary(title).body(body).appname("YT Downloader");
    #[cfg(target_os = "linux")]
    notice.icon(linux::APP_ID);
    // Under the app's own name where Windows knows it (see winnotify).
    #[cfg(windows)]
    if winnotify::ready() {
        notice.app_id(winnotify::APP_ID);
    }
    notice.show().map(|_| ()).map_err(|e| e.to_string())
}

fn default_save_dir() -> String {
    dirs::video_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Videos")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("YouTube")
        .to_string_lossy()
        .into_owned()
}

#[derive(Clone, Serialize, Deserialize)]
struct Request {
    url: String,
    out_dir: String,
    height: String,
    audio: String,
    audio_quality: String,
    /// Take the best resolution and, at that resolution, the higher-bitrate
    /// version YouTube keeps for Premium members when there is one.
    premium: bool,
    /// Mark the file name as Premium (set once a check confirmed it is).
    premium_name: bool,
    playlist: bool,
    /// Browser whose saved login this attempt uses, if any.
    #[serde(skip)]
    browser: Option<String>,
    /// If the site demands a login, retry with the browser logins on this computer.
    auto_sign_in: bool,
}

/// State shared between the window and the download threads.
struct Shared {
    setup_done: (Mutex<bool>, Condvar),
    free_slots: (Mutex<usize>, Condvar),
    max_parallel: usize,
    cancelled: Mutex<HashSet<i32>>,
    running: Mutex<HashMap<i32, u32>>, // job id -> process id
    files: Mutex<HashMap<i32, Vec<PathBuf>>>, // job id -> files it saved
    /// Premium downloads that were stopped because no signed-in Premium account
    /// was found. Value: the request, why (see PremiumBlock), and browsers checked.
    premium_blocked: Mutex<HashMap<i32, (Request, PremiumBlock, Vec<String>)>>,
    /// Extra words for the "Done" line, e.g. which quality was actually obtained.
    notes: Mutex<HashMap<i32, String>>,
    /// Downloads that failed because the site wanted a login, kept so they can be retried.
    /// Value: the request, and the browsers whose logins were already tried.
    needs_sign_in: Mutex<HashMap<i32, (Request, Vec<String>)>>,
    /// Where each job's picture is kept on disk.
    thumbs: Mutex<HashMap<i32, PathBuf>>,
    /// Jobs whose picture is already being fetched.
    thumb_started: Mutex<HashSet<i32>>,
    /// The resolution each download turned out to have, for its "done" line.
    heights: Mutex<HashMap<i32, String>>,
    /// Downloads that ended while the window was out of sight, waiting to be
    /// reported in one notice: how many finished, how many failed, and a title.
    unseen: Mutex<(usize, usize, String)>,
    /// The video page the browser is on, while Grab from browser is lit for it.
    browser_url: Mutex<Option<String>>,
    /// The new links on the clipboard that the Download button is offering.
    clip_urls: Mutex<Vec<String>>,
    /// Kept up to date by the browser check, which pauses while this is set.
    minimized: AtomicBool,
    /// Failed downloads, kept so they can be retried.
    failed_requests: Mutex<HashMap<i32, Request>>,
    /// Links already taken in this session (see `request_key`), so the Download
    /// button doesn't keep offering a link that is still on the clipboard.
    taken: Mutex<HashSet<String>>,
    /// Whether to keep checking the browser so the Grab button can light up.
    watch_browser: AtomicBool,
    /// Set while the window is hidden in the tray: no point checking then.
    window_hidden: AtomicBool,
}

impl Shared {
    fn is_cancelled(&self, id: i32) -> bool {
        self.cancelled.lock().unwrap().contains(&id)
    }
}

fn kill_tree(pid: u32) {
    #[cfg(unix)]
    unsafe {
        // The child leads its own process group, so this also stops ffmpeg.
        libc::kill(-(pid as i32), libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn url_has_playlist(url: &str) -> bool {
    let l = url.to_lowercase();
    l.contains("list=") || l.contains("/playlist")
}

/// A link to a playlist itself, as opposed to one video that sits in a playlist.
fn url_is_playlist_only(url: &str) -> bool {
    let l = url.to_lowercase();
    l.contains("/playlist") || (l.contains("list=") && !l.contains("v=") && !l.contains("youtu.be/"))
}

/// The Download button's words for a piece of text; empty when it holds no link.
fn download_label(text: &str, audio: bool) -> String {
    let urls = extract_urls(text);
    match urls.as_slice() {
        [] => String::new(),
        [url] if url_is_youtube_channel(url) => "Download channel".into(),
        [url] if url_is_playlist_only(url) => "Download playlist".into(),
        [_] if audio => "Download audio".into(),
        [_] => "Download".into(),
        many => format!("Download {} links", many.len()),
    }
}

/// The same for links found on the clipboard. `compact` is for when the button
/// shares its row with Grab from browser and has half the width.
fn clipboard_label(urls: &[String], compact: bool) -> String {
    match (urls, compact) {
        ([], _) => String::new(),
        ([url], true) if url_is_youtube_channel(url) => "Clipboard channel".into(),
        ([url], false) if url_is_youtube_channel(url) => "Download channel from clipboard".into(),
        ([url], true) if url_is_playlist_only(url) => "Clipboard playlist".into(),
        ([url], false) if url_is_playlist_only(url) => "Download playlist from clipboard".into(),
        ([_], true) => "From clipboard".into(),
        ([_], false) => "Download from clipboard".into(),
        (many, true) => format!("{} clipboard links", many.len()),
        (many, false) => format!("Download {} links from clipboard", many.len()),
    }
}

/// YouTube offers every picture in several sizes; a small JPEG is plenty for a row.
fn small_thumbnail(url: &str) -> String {
    let re = Regex::new(r"^https://i\d*\.ytimg\.com/vi(?:_webp)?/([\w-]{6,20})/").unwrap();
    match re.captures(url) {
        Some(c) => format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", &c[1]),
        None => url.to_string(),
    }
}

/// Fetches the picture for a row, once per download, and shows it.
fn fetch_thumbnail(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, url: &str) {
    if !url.starts_with("http") || !shared.thumb_started.lock().unwrap().insert(id) {
        return;
    }
    let url = small_thumbnail(url);
    let weak = weak.clone();
    let shared = shared.clone();
    std::thread::spawn(move || {
        let dir = tools::app_dir().join("thumbs");
        let _ = std::fs::create_dir_all(&dir);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("{stamp}-{id}.jpg"));
        let fetched = (|| -> Result<(), Box<dyn std::error::Error>> {
            use std::io::Read;
            let resp = tools::agent(true).get(&url).call()?;
            let mut bytes = Vec::new();
            resp.into_reader().take(4_000_000).read_to_end(&mut bytes)?;
            // Keep only what the row shows (72 x 44, doubled for sharp screens):
            // a few kilobytes on disk and in memory instead of the full picture.
            let small = image::load_from_memory(&bytes)?
                .resize_to_fill(144, 88, image::imageops::FilterType::Triangle)
                .to_rgb8();
            let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, 82).encode_image(&small)?;
            Ok(())
        })();
        if let Err(e) = fetched {
            log_line(&format!("Couldn't fetch the picture for a download: {e}"));
            let _ = std::fs::remove_file(&path);
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| match slint::Image::load_from_path(&path) {
            Ok(image) => {
                shared.thumbs.lock().unwrap().insert(id, path);
                with_jobs(&ui, |jobs| {
                    if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                        let mut job = jobs.row_data(row).unwrap();
                        job.thumb = image;
                        job.has_thumb = true;
                        jobs.set_row_data(row, job);
                    }
                });
                save_history(&ui, &shared);
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
            }
        });
    });
}

/// One finished download, as remembered between sessions.
#[derive(Serialize, Deserialize)]
struct HistoryEntry {
    title: String,
    status: String,
    failed: bool,
    files: Vec<PathBuf>,
    thumb: Option<PathBuf>,
    /// The full error text of a failed download.
    #[serde(default)]
    detail: String,
    /// What a failed download was asked to do, so it can be tried again later.
    #[serde(default)]
    retry: Option<Request>,
}

const HISTORY_LIMIT: usize = 200;

fn history_path() -> PathBuf {
    tools::app_dir().join("history.json")
}

/// Writes the finished rows of the list to disk, so they are there next time.
fn save_history(ui: &AppWindow, shared: &Shared) {
    let files = shared.files.lock().unwrap();
    let thumbs = shared.thumbs.lock().unwrap();
    let failed = shared.failed_requests.lock().unwrap();
    let mut entries: Vec<HistoryEntry> = Vec::new();
    with_jobs(ui, |jobs| {
        entries = jobs
            .iter()
            .filter(|j| !j.active)
            .take(HISTORY_LIMIT)
            .map(|j| HistoryEntry {
                title: j.title.to_string(),
                status: j.status.to_string(),
                failed: j.failed,
                files: files.get(&j.id).cloned().unwrap_or_default(),
                thumb: thumbs.get(&j.id).cloned(),
                detail: j.detail.to_string(),
                retry: failed.get(&j.id).cloned(),
            })
            .collect();
    });
    let _ = std::fs::create_dir_all(tools::app_dir());
    if let Ok(json) = serde_json::to_string(&entries) {
        let _ = std::fs::write(history_path(), json);
    }
}

/// Puts the remembered downloads back in the list. Returns the highest id used.
fn load_history(ui: &AppWindow, shared: &Shared) -> i32 {
    let entries: Vec<HistoryEntry> = std::fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut id = 0;
    let mut kept: HashSet<PathBuf> = HashSet::new();
    with_jobs(ui, |jobs| {
        for entry in entries {
            id += 1;
            let image = entry.thumb.as_ref().and_then(|p| slint::Image::load_from_path(p).ok());
            if let (Some(path), Some(_)) = (&entry.thumb, &image) {
                shared.thumbs.lock().unwrap().insert(id, path.clone());
                kept.insert(path.clone());
            }
            jobs.push(Job {
                id,
                title: entry.title.into(),
                status: entry.status.into(),
                progress: if entry.failed { 0.0 } else { 1.0 },
                active: false,
                failed: entry.failed,
                has_file: !entry.files.is_empty(),
                has_thumb: image.is_some(),
                thumb: image.unwrap_or_default(),
                can_retry: entry.failed && entry.retry.is_some(),
                detail: entry.detail.into(),
            });
            shared.files.lock().unwrap().insert(id, entry.files);
            if let Some(req) = entry.retry.filter(|_| entry.failed) {
                shared.failed_requests.lock().unwrap().insert(id, req);
            }
        }
    });
    // Pictures that no remembered download uses any more.
    if let Ok(dir) = std::fs::read_dir(tools::app_dir().join("thumbs")) {
        for file in dir.flatten() {
            if !kept.contains(&file.path()) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
    id
}

/// Asks yt-dlp, without downloading anything, whether it finds a video on the
/// page. Only used for pages on known video sites where the address alone
/// doesn't settle it (a post that may or may not hold a video, say).
fn page_has_video(url: &str) -> bool {
    let Some(ytdlp) = tools::ytdlp_path() else { return false };
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--no-warnings", "--simulate", "--flat-playlist", "--playlist-items", "1", "--print", "id", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    // Give it a quarter of a minute; a page that takes longer stays unlit.
    for _ in 0..75 {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                }
                return status.success() && !out.trim().is_empty();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Lights Grab from browser when the browser is on a video page, unless that
/// video was already downloaded at the current quality, or its link has been
/// copied: then the Download button is already offering it, and two glowing
/// buttons for one video only raise the question of which.
fn refresh_grab_light(ui: &AppWindow, shared: &Shared) {
    let page = shared.browser_url.lock().unwrap().clone();
    let copied = shared.clip_urls.lock().unwrap();
    let taken = shared.taken.lock().unwrap();
    let ready = page
        .map(|p| {
            !taken.contains(&request_key(&p, &current_choice(ui)))
                && !copied.iter().any(|c| page_id(c) == page_id(&p))
        })
        .unwrap_or(false);
    if ui.get_grab_ready() != ready {
        ui.set_grab_ready(ready);
    }
}

/// Forgets a row's picture, in memory and on disk.
fn drop_thumbnail(shared: &Shared, id: i32) {
    if let Some(path) = shared.thumbs.lock().unwrap().remove(&id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Opens the folder holding `file` with the file selected where the system can do that.
fn show_in_folder(file: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("explorer").raw_arg(format!("/select,\"{}\"", file.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg("-R").arg(file).spawn();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(dir) = file.parent() {
            let _ = open::that(dir);
        }
    }
}

fn url_is_youtube_channel(url: &str) -> bool {
    let l = url.to_lowercase();
    let rest = l.split("://").nth(1).unwrap_or(&l);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !(host == "youtube.com" || host.ends_with(".youtube.com")) {
        return false;
    }
    ["@", "channel/", "c/", "user/"].iter().any(|p| path.starts_with(p))
}

fn extract_url(text: &str) -> Option<String> {
    extract_urls(text).into_iter().next()
}

/// Every web link in the text, in order, without repeats.
fn extract_urls(text: &str) -> Vec<String> {
    let re = Regex::new(r#"https?://[^\s<>"']+"#).unwrap();
    let mut urls: Vec<String> = Vec::new();
    for m in re.find_iter(text) {
        // Punctuation right after a link belongs to the sentence, not the link.
        let url = m.as_str().trim_end_matches(|c| matches!(c, ',' | '.' | ';' | ')' | ']')).to_string();
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// Detailed output (everything yt-dlp prints) goes to a file in the app's data
/// folder, for troubleshooting. Problems the user needs to see are shown in the
/// window itself: on the download's row or in the status bar.
fn log_line(line: &str) {
    use std::io::Write;
    static LOG: std::sync::OnceLock<Mutex<Option<std::fs::File>>> = std::sync::OnceLock::new();
    let file = LOG.get_or_init(|| {
        let _ = std::fs::create_dir_all(tools::app_dir());
        // Start fresh each launch so the file can't grow without limit.
        Mutex::new(std::fs::File::create(tools::app_dir().join("log.txt")).ok())
    });
    if let Some(f) = file.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

fn append_log(_ui: &AppWindow, line: &str) {
    log_line(line);
}

fn log_from_thread(_weak: &Weak<AppWindow>, line: String) {
    log_line(&line);
}

/// Shows a message in the status bar that clears itself after a few seconds.
fn flash_status(ui: &AppWindow, text: &str, ok: bool) {
    ui.set_status(text.into());
    ui.set_status_ok(ok);
    let weak = ui.as_weak();
    let text = text.to_string();
    slint::Timer::single_shot(Duration::from_secs(if ok { 5 } else { 9 }), move || {
        if let Some(ui) = weak.upgrade() {
            // Leave it if something else has been written there since.
            if ui.get_status() == text.as_str() {
                ui.set_status("".into());
                ui.set_status_ok(true);
            }
        }
    });
}

fn with_jobs(ui: &AppWindow, f: impl FnOnce(&VecModel<Job>)) {
    let model = ui.get_jobs();
    if let Some(vec) = model.as_any().downcast_ref::<VecModel<Job>>() {
        f(vec);
    }
}

fn update_job(weak: &Weak<AppWindow>, id: i32, f: impl FnOnce(&mut Job) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        with_jobs(&ui, |jobs| {
            if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                let mut job = jobs.row_data(row).unwrap();
                f(&mut job);
                jobs.set_row_data(row, job);
            }
        });
        refresh_summary(&ui);
    });
}

/// One-line overall progress, shown in mini mode.
fn refresh_summary(ui: &AppWindow) {
    let mut active: Vec<Job> = Vec::new();
    let mut total = 0;
    with_jobs(ui, |jobs| {
        total = jobs.row_count();
        active = jobs.iter().filter(|j| j.active).collect();
    });
    let mut failed = 0;
    with_jobs(ui, |jobs| failed = jobs.iter().filter(|j| !j.active && j.failed).count());
    let (text, progress) = match active.len() {
        0 if total == 0 => ("Ready".to_string(), 0.0),
        0 if failed == total => (format!("{failed} failed"), 1.0),
        0 if failed > 0 => (format!("{} done · {failed} failed", total - failed), 1.0),
        0 => (format!("{total} done"), 1.0),
        // While it downloads, the percentage is shown beside this line, so the
        // title gets the room. Before and after, say what is going on.
        1 if active[0].progress > 0.0 && active[0].progress < 1.0 => (active[0].title.to_string(), active[0].progress),
        1 => (format!("{} · {}", active[0].status, active[0].title), active[0].progress),
        n => {
            let avg = active.iter().map(|j| j.progress).sum::<f32>() / n as f32;
            (format!("{n} downloading"), avg)
        }
    };
    // Red only once everything has stopped and something went wrong.
    ui.set_mini_failed(active.is_empty() && failed > 0);
    ui.set_mini_status(text.into());
    ui.set_mini_progress(progress);
}

/// Part of the file name that tells qualities apart, so downloading the same
/// video again at another quality makes a new file instead of being skipped as
/// "already downloaded". Video gets its real resolution (" 1080p"), filled in by
/// yt-dlp and left out when the site doesn't report one; MP3 gets its bitrate.
fn quality_suffix(req: &Request) -> String {
    match req.audio.as_str() {
        "" if req.premium_name => "%(height& {}p|)s premium".to_string(),
        "" => "%(height& {}p|)s".to_string(),
        "mp3" if !req.audio_quality.is_empty() => format!(" {}", req.audio_quality.to_lowercase()),
        _ => String::new(),
    }
}

const PREMIUM_SORT: &str = "res,fps,source";

/// Asks yt-dlp which version it would pick for this video with the given browser
/// login, without downloading, and whether that is a Premium-only one.
fn premium_offered(req: &Request, browser: &str) -> bool {
    let Some(ytdlp) = tools::ytdlp_path() else { return false };
    tools::command_output(
        &ytdlp.to_string_lossy(),
        &[
            "--no-warnings",
            "--encoding",
            "utf-8",
            "--no-playlist",
            "--skip-download",
            "-f",
            "bestvideo*+bestaudio/best",
            "-S",
            PREMIUM_SORT,
            "--print",
            "%(format_note)s",
            "--cookies-from-browser",
            browser,
            &req.url,
        ],
    )
    .map(|out| out.contains("Premium"))
    .unwrap_or(false)
}

fn build_args(req: &Request, ffmpeg: Option<&PathBuf>) -> Vec<String> {
    let out = PathBuf::from(&req.out_dir);
    let suffix = quality_suffix(req);
    let template = if req.playlist {
        out.join("%(playlist_title|)s")
            .join(format!("%(playlist_index)03d - %(title)s [%(id)s]{suffix}.%(ext)s"))
    } else {
        out.join(format!("%(title)s [%(id)s]{suffix}.%(ext)s"))
    };

    let format = if req.audio == "m4a" {
        "bestaudio[ext=m4a]/bestaudio/best".to_string()
    } else if !req.audio.is_empty() {
        "bestaudio/best".to_string()
    } else if ffmpeg.is_none() {
        // Without ffmpeg nothing can be merged, so take a ready-made single file.
        if req.height.is_empty() { "best".to_string() } else { format!("best[height<={0}]/best", req.height) }
    } else if req.height.is_empty() {
        "bestvideo*+bestaudio/best".to_string()
    } else {
        format!("bestvideo[height<={0}]+bestaudio/best[height<={0}]/best", req.height)
    };

    let mut args: Vec<String> = [
        "--newline",
        "--no-warnings",
        // On Windows, yt-dlp drops every character outside the system code page
        // from piped output unless told to write UTF-8.
        "--encoding",
        "utf-8",
        "--no-restrict-filenames",
        "--windows-filenames",
        // Real title and playlist position before each file. --print implies
        // --quiet, so --progress keeps the progress lines coming.
        "--print",
        "before_dl:YTDL_INFO::%(playlist_index|)s::%(n_entries|)s::%(playlist_title|)s::%(title)s",
        "--progress",
        "--progress-delta",
        "0.5",
        // Final location of each saved file, so it can be deleted from the app later.
        "--print",
        "after_move:YTDL_FILE::%(filepath)s",
        "--print",
        "before_dl:YTDL_THUMB::%(thumbnail|)s",
        "--print",
        "before_dl:YTDL_HEIGHT::%(height|)s",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    args.push("-f".into());
    args.push(format);
    args.push("-o".into());
    args.push(template.to_string_lossy().into_owned());
    args.push(if req.playlist { "--yes-playlist" } else { "--no-playlist" }.into());

    match req.audio.as_str() {
        "m4a" => args.extend(["-x", "--audio-format", "m4a"].map(String::from)),
        "mp3" => {
            args.extend(["-x", "--audio-format", "mp3", "--audio-quality"].map(String::from));
            args.push(if req.audio_quality.is_empty() { "192K".into() } else { req.audio_quality.clone() });
        }
        // Keep whatever the site serves (usually Opus): best quality, no re-encoding.
        "best" => args.push("-x".into()),
        // Resolution first, then frame rate, then "source", which is how yt-dlp
        // ranks YouTube's Premium-only version above the regular one.
        _ if req.premium && ffmpeg.is_some() => {
            args.extend(["-S", PREMIUM_SORT, "--merge-output-format", "mp4"].map(String::from))
        }
        _ if ffmpeg.is_some() => {
            // Prefer H.264/AAC at the chosen resolution: plays smoothly on weak hardware.
            args.extend(["-S", "res,vcodec:h264,acodec:aac", "--merge-output-format", "mp4"].map(String::from))
        }
        _ => {}
    }
    if let Some(b) = &req.browser {
        args.push("--cookies-from-browser".into());
        args.push(b.clone());
    }
    if let Some(f) = ffmpeg {
        args.push("--ffmpeg-location".into());
        args.push(f.to_string_lossy().into_owned());
    }
    args.push(req.url.clone());
    args
}

/// Why a Premium download couldn't go ahead.
#[derive(Clone, Copy, PartialEq)]
enum PremiumBlock {
    /// Sign in is switched off in settings.
    SignInOff,
    /// No browser with a saved login exists on this computer.
    NoBrowser,
    /// Logins were checked and none produced a Premium version.
    NotOffered,
}

const PREMIUM_BLOCKED_MESSAGE: &str = "Premium quality needs a signed-in YouTube Premium account";

enum Pending {
    Download(Request),
    /// Removing a finished download from the list; a tick box decides whether
    /// its file is deleted too.
    Remove(i32),
    /// A Premium download that was stopped; the answer decides what happens instead.
    PremiumUnavailable { id: i32, req: Request, block: PremiumBlock },
    /// Removing the app and everything it installed.
    Uninstall,
    /// Emptying the list of finished downloads.
    Clear,
    /// The full message of a failed download; answering yes retries it.
    Failed(i32),
    /// A download that failed because the site wants a login; answering yes retries it.
    SignIn { id: i32, req: Request },
}

enum Outcome {
    Done,
    Cancelled,
    Failed(String),
}

/// A yt-dlp error in plain words for the row. The full text stays available
/// behind the row's message.
fn friendly_error(raw: &str) -> String {
    let m = raw.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    if error_needs_sign_in(raw) {
        "This video needs you to be signed in".into()
    } else if has(&["http error 404"]) {
        "Not found: the link is wrong or the video was removed".into()
    } else if has(&["video unavailable", "has been removed", "no longer available", "account associated with this video"]) {
        "This video is unavailable".into()
    } else if has(&["unsupported url", "no video formats found", "no media found"]) {
        "No downloadable video was found on this page".into()
    } else if has(&["is not a valid url"]) {
        "That isn't a valid link".into()
    } else if has(&["not available in your country", "geo-restricted", "geo restricted"]) {
        "This video isn't available in your country".into()
    } else if has(&["timed out", "name resolution", "getaddrinfo", "connection refused", "network is unreachable", "connection reset", "failed to resolve"]) {
        "No connection: check your internet, then retry".into()
    } else if has(&["http error 429", "too many requests"]) {
        "The site is limiting downloads right now. Try again later".into()
    } else if has(&["http error 403"]) {
        "The site refused the download. Try again; restarting the app updates yt-dlp".into()
    } else if has(&["requested format is not available"]) {
        "That quality isn't available for this video".into()
    } else if has(&["live event will begin", "premieres in"]) {
        "This hasn't started yet".into()
    } else if has(&["no space left"]) {
        "The disk is full".into()
    } else {
        // Unknown: drop the "ERROR: [site] id:" lead-in and show the rest.
        let rest = raw.trim_start_matches("ERROR:").trim();
        let rest = match rest.strip_prefix('[').and_then(|r| r.split_once("] ")) {
            Some((_, after)) => after.split_once(": ").map(|p| p.1).unwrap_or(after),
            None => rest,
        };
        rest.to_string()
    }
}

/// The same video has many addresses on YouTube (short links, a time to start
/// at, the playlist it was opened from): this is one name for all of them.
fn page_id(url: &str) -> String {
    let re = Regex::new(
        r"^https?://(?:(?:www\.|m\.|music\.)?youtube\.com/(?:watch\?(?:[^#]*&)?v=|shorts/|live/)|youtu\.be/)([\w-]+)",
    )
    .unwrap();
    match re.captures(url) {
        Some(c) => format!("youtube:{}", &c[1]),
        None => url.trim_end_matches('/').to_string(),
    }
}

/// The current choices in the window, as a request without a link: for asking
/// whether a link was already taken with these.
fn current_choice(ui: &AppWindow) -> Request {
    let q = QUALITIES[selected_quality(ui)];
    Request {
        url: String::new(),
        out_dir: String::new(),
        height: q.1.into(),
        audio: q.2.into(),
        audio_quality: q.3.into(),
        premium: q.4,
        premium_name: false,
        playlist: false,
        browser: None,
        auto_sign_in: false,
    }
}

/// What tells two downloads apart: the same link at another quality is a new one.
fn request_key(url: &str, req: &Request) -> String {
    let url = page_id(url);
    format!("{url}|{}|{}|{}|{}", req.height, req.audio, req.audio_quality, req.premium)
}

/// Whether a yt-dlp error means "this needs an account": age-restricted,
/// private, members-only, or the site asking to confirm you're not a bot.
fn error_needs_sign_in(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "sign in to confirm",
        "age-restricted",
        "age restricted",
        "confirm your age",
        "login required",
        "log in to",
        "cookies-from-browser",
        "private video",
        "members-only",
        "members only",
        "requires authentication",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn run_job(weak: Weak<AppWindow>, shared: Arc<Shared>, id: i32, req: Request) {
    let outcome = run_job_inner(&weak, &shared, id, &req);
    let ask_sign_in = shared.needs_sign_in.lock().unwrap().contains_key(&id);
    shared.running.lock().unwrap().remove(&id);
    shared.cancelled.lock().unwrap().remove(&id);
    let has_file = shared.files.lock().unwrap().get(&id).map(|f| !f.is_empty()).unwrap_or(false);
    let note = shared.notes.lock().unwrap().remove(&id);
    if !matches!(outcome, Outcome::Done) {
        // Not downloaded after all: let the Download button offer the link again.
        shared.taken.lock().unwrap().remove(&request_key(&req.url, &req));
    }
    if matches!(outcome, Outcome::Failed(_)) {
        let mut again = req.clone();
        again.browser = None;
        again.premium_name = false;
        shared.failed_requests.lock().unwrap().insert(id, again);
    }
    let height = shared.heights.lock().unwrap().remove(&id);
    let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
    let done = done_text(&req, height.as_deref(), &files, note);
    let (ok, cancelled) = (matches!(outcome, Outcome::Done), matches!(outcome, Outcome::Cancelled));
    update_job(&weak, id, move |job| {
        job.active = false;
        job.has_file = has_file;
        match outcome {
            Outcome::Done => {
                job.progress = 1.0;
                job.status = done.into();
            }
            Outcome::Cancelled => job.status = "Cancelled".into(),
            Outcome::Failed(msg) => {
                job.failed = true;
                job.can_retry = true;
                job.status = friendly_error(&msg).into();
                job.detail = msg.into();
            }
        }
    });
    {
        let shared = shared.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            save_history(&ui, &shared);
            // Out of sight: tell the user through the system instead, with one
            // notice once everything has stopped rather than one per download.
            let hidden = shared.window_hidden.load(Ordering::Relaxed) || ui.window().is_minimized();
            let (mut title, mut active) = (String::new(), 0);
            with_jobs(&ui, |jobs| {
                title = jobs.iter().find(|j| j.id == id).map(|j| j.title.to_string()).unwrap_or_default();
                active = jobs.iter().filter(|j| j.active).count();
            });
            let mut unseen = shared.unseen.lock().unwrap();
            if hidden && !cancelled {
                if ok { unseen.0 += 1 } else { unseen.1 += 1 }
                unseen.2 = title;
            }
            if active == 0 {
                let (done, failed, title) = std::mem::take(&mut *unseen);
                if hidden {
                    match (done, failed) {
                        (0, 0) => {}
                        (1, 0) => notify("Download finished", &title),
                        (0, 1) => notify("Download failed", &title),
                        (n, 0) => notify("Downloads finished", &format!("{n} downloads are done.")),
                        (0, n) => notify("Downloads failed", &format!("{n} downloads failed.")),
                        (d, f) => notify("Downloads finished", &format!("{d} done, {f} failed.")),
                    }
                }
            }
        });
    }
    if ask_sign_in {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_sign_in_needed(id));
    }
    if shared.premium_blocked.lock().unwrap().contains_key(&id) {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_premium_unavailable(id));
    }
}

fn run_job_inner(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    // 1. Wait until yt-dlp / ffmpeg are in place.
    {
        let (lock, cv) = &shared.setup_done;
        let mut done = lock.lock().unwrap();
        if !*done {
            update_job(weak, id, |j| j.status = "Waiting for first-time setup…".into());
        }
        while !*done {
            if shared.is_cancelled(id) {
                return Outcome::Cancelled;
            }
            done = cv.wait_timeout(done, Duration::from_millis(300)).unwrap().0;
        }
    }

    // 2. Wait for a free download slot.
    {
        let (lock, cv) = &shared.free_slots;
        let mut free = lock.lock().unwrap();
        if *free == 0 {
            let n = shared.max_parallel;
            update_job(weak, id, move |j| j.status = format!("Queued — {n} downloads already running").into());
        }
        while *free == 0 {
            if shared.is_cancelled(id) {
                return Outcome::Cancelled;
            }
            free = cv.wait_timeout(free, Duration::from_millis(300)).unwrap().0;
        }
        *free -= 1;
    }
    // Premium quality only exists for a signed-in Premium account, so it needs a
    // browser login from the start. For each login, check whether YouTube offers
    // a Premium version; if one does, download with it. Otherwise download the
    // best regular quality and say so on the row.
    let mut regular = req.clone();
    regular.premium = false;
    let mut premium_result: Option<Outcome> = None;
    if req.premium {
        let mut checked: Vec<String> = Vec::new();
        let block = if !req.auto_sign_in {
            PremiumBlock::SignInOff
        } else {
            let browsers = tools::installed_browsers();
            checked = browsers.iter().map(|b| b.to_string()).collect();
            for browser in &browsers {
                if shared.is_cancelled(id) {
                    premium_result = Some(Outcome::Cancelled);
                    break;
                }
                let name = browser.to_string();
                update_job(weak, id, move |j| {
                    j.status = format!("Checking for Premium quality with your {name} login…").into();
                });
                // A playlist can't be checked video by video up front, so it is
                // simply downloaded signed in, without the Premium file name.
                let confirmed = !req.playlist && premium_offered(req, browser);
                if !confirmed && !req.playlist {
                    continue;
                }
                let mut attempt = req.clone();
                attempt.browser = Some(browser.to_string());
                attempt.premium_name = confirmed;
                match download(weak, shared, id, &attempt) {
                    Outcome::Failed(_) => {}
                    Outcome::Done => {
                        let note = if confirmed { "Premium quality".to_string() } else { format!("signed in with {browser}") };
                        shared.notes.lock().unwrap().insert(id, note);
                        premium_result = Some(Outcome::Done);
                        break;
                    }
                    Outcome::Cancelled => {
                        premium_result = Some(Outcome::Cancelled);
                        break;
                    }
                }
            }
            if browsers.is_empty() {
                PremiumBlock::NoBrowser
            } else {
                PremiumBlock::NotOffered
            }
        };
        if premium_result.is_none() {
            // Don't quietly download something else: stop, and let a message
            // explain why and offer the regular best quality instead.
            shared.premium_blocked.lock().unwrap().insert(id, (req.clone(), block, checked));
            premium_result = Some(Outcome::Failed(PREMIUM_BLOCKED_MESSAGE.into()));
        }
    }
    let req = &regular;
    let mut outcome = match premium_result {
        Some(result) => result,
        None => download(weak, shared, id, req),
    };

    // The site wants a login. With automatic sign-in, retry with each browser
    // login found on this computer until one works.
    let first_error = match &outcome {
        Outcome::Failed(msg) if error_needs_sign_in(msg) => Some(msg.clone()),
        _ => None,
    };
    if let Some(first_error) = first_error {
        let mut tried: Vec<String> = Vec::new();
        if req.auto_sign_in && req.browser.is_none() {
            for browser in tools::installed_browsers() {
                if shared.is_cancelled(id) {
                    outcome = Outcome::Cancelled;
                    break;
                }
                update_job(weak, id, move |j| {
                    j.progress = 0.0;
                    j.status = format!("This video needs a login — trying your {browser} login…").into();
                });
                tried.push(browser.to_string());
                let mut attempt = req.clone();
                attempt.browser = Some(browser.to_string());
                match download(weak, shared, id, &attempt) {
                    Outcome::Failed(_) => {}
                    other => {
                        outcome = other;
                        break;
                    }
                }
            }
        }
        if matches!(outcome, Outcome::Failed(_)) {
            // Keep the site's own message on the row, and explain in a pop-up.
            outcome = Outcome::Failed(first_error);
            shared.needs_sign_in.lock().unwrap().insert(id, (req.clone(), tried));
        }
    }
    {
        let (lock, cv) = &shared.free_slots;
        *lock.lock().unwrap() += 1;
        cv.notify_all();
    }
    outcome
}

fn download(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    if shared.is_cancelled(id) {
        return Outcome::Cancelled;
    }
    let Some(ytdlp) = tools::ytdlp_path() else {
        return Outcome::Failed("yt-dlp is missing — check your internet connection and restart".into());
    };
    if let Err(e) = std::fs::create_dir_all(&req.out_dir) {
        return Outcome::Failed(format!("Can't create the save folder: {e}"));
    }
    let ffmpeg = tools::find_ffmpeg();
    update_job(weak, id, |j| j.status = "Starting…".into());

    let mut cmd = Command::new(&ytdlp);
    cmd.args(build_args(req, ffmpeg.as_ref()))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Failed(format!("Couldn't start yt-dlp: {e}")),
    };
    shared.running.lock().unwrap().insert(id, child.id());
    if shared.is_cancelled(id) {
        kill_tree(child.id());
    }

    // Errors arrive on stderr; keep the last one to show on the row.
    let last_error = Arc::new(Mutex::new(String::new()));
    let stderr_thread = child.stderr.take().map(|stderr| {
        let weak = weak.clone();
        let last_error = last_error.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).trim_end().to_string();
                if line.is_empty() {
                    continue;
                }
                if line.starts_with("ERROR") {
                    *last_error.lock().unwrap() = line.clone();
                }
                log_from_thread(&weak, line);
            }
        })
    });

    let progress_re =
        Regex::new(r"^\[download\]\s+([\d.]+)%\s+of\s+~?\s*\S+\s+at\s+(\S+)(?:\s+ETA\s+(\S+))?").unwrap();
    let finished_re = Regex::new(r"^\[download\]\s+100(?:\.0)?%\s+of\b").unwrap();
    let mut position = String::new(); // "[2/10] " inside a playlist

    if let Some(stdout) = child.stdout.take() {
        for raw in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&raw).trim_end().to_string();

            if let Some(info) = line.strip_prefix(INFO_PREFIX) {
                let parts: Vec<&str> = info.splitn(4, "::").collect();
                if parts.len() == 4 {
                    position = match (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                        (Ok(i), Ok(n)) => format!("[{i}/{n}] "),
                        _ => String::new(),
                    };
                    let title = if req.playlist && !parts[2].trim().is_empty() {
                        parts[2].trim().to_string()
                    } else {
                        parts[3].trim().to_string()
                    };
                    if !title.is_empty() {
                        update_job(weak, id, move |j| j.title = title.into());
                    }
                }
                continue;
            }

            if let Some(height) = line.strip_prefix(HEIGHT_PREFIX) {
                shared.heights.lock().unwrap().insert(id, height.trim().to_string());
                continue;
            }

            if let Some(url) = line.strip_prefix(THUMB_PREFIX) {
                fetch_thumbnail(weak, shared, id, url.trim());
                continue;
            }

            if let Some(path) = line.strip_prefix(FILE_PREFIX) {
                let path = PathBuf::from(path.trim());
                if !path.as_os_str().is_empty() {
                    shared.files.lock().unwrap().entry(id).or_default().push(path);
                }
                continue;
            }

            if let Some(c) = progress_re.captures(&line) {
                let pct: f32 = c[1].parse().unwrap_or(0.0);
                let eta = c.get(3).map(|m| format!(" · {} left", m.as_str())).unwrap_or_default();
                let status = format!("{position}{pct:.1}% · {}{eta}", &c[2]);
                update_job(weak, id, move |j| {
                    j.progress = pct / 100.0;
                    j.status = status.into();
                });
                continue;
            }

            if finished_re.is_match(&line) {
                let status = format!("{position}Processing…");
                update_job(weak, id, move |j| {
                    j.progress = 1.0;
                    j.status = status.into();
                });
            }
            if !line.is_empty() {
                log_from_thread(weak, line);
            }
        }
    }

    let status = child.wait();
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }

    if shared.is_cancelled(id) {
        return Outcome::Cancelled;
    }
    match status {
        Ok(s) if s.success() => Outcome::Done,
        Ok(_) => {
            let err = last_error.lock().unwrap().clone();
            Outcome::Failed(if err.is_empty() { "Download failed — see the log".into() } else { err })
        }
        Err(e) => Outcome::Failed(format!("yt-dlp stopped unexpectedly: {e}")),
    }
}

fn start_setup(weak: Weak<AppWindow>, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let log = |line: String| log_from_thread(&weak, line);
        let set_status = |text: String, ok: bool| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_status(text.into());
                ui.set_status_ok(ok);
            });
        };

        set_status("Setting up yt-dlp and ffmpeg…".into(), true);
        // While a helper is being fetched, say which one and how far along it is.
        let setting_up = Arc::new(AtomicBool::new(true));
        let ticker = std::thread::spawn({
            let setting_up = setting_up.clone();
            let weak = weak.clone();
            move || {
                let mut downloading = false;
                while setting_up.load(Ordering::Relaxed) {
                    let progress = *tools::DOWNLOAD_PROGRESS.lock().unwrap();
                    if progress.is_none() && downloading {
                        // The file has arrived and is being put in place.
                        let _ = weak.upgrade_in_event_loop(|ui| ui.set_status("Setting up: unpacking…".into()));
                    }
                    downloading = progress.is_some();
                    if let Some((what, done, total)) = progress {
                        let mb = |b: u64| b / 1_048_576;
                        let text = match total {
                            Some(total) if total > 0 => {
                                format!("Setting up: downloading {what}, {} of {} MB", mb(done), mb(total))
                            }
                            _ => format!("Setting up: downloading {what}, {} MB so far", mb(done)),
                        };
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            ui.set_status(text.into());
                            ui.set_status_ok(true);
                        });
                    }
                    std::thread::sleep(Duration::from_millis(400));
                }
            }
        });
        if let Err(e) = tools::ensure_ytdlp(&log) {
            log(format!("yt-dlp setup error: {e}"));
        }
        if let Err(e) = tools::ensure_ffmpeg(&log) {
            log(format!("ffmpeg setup error: {e}"));
        }
        setting_up.store(false, Ordering::Relaxed);
        let _ = ticker.join();

        if tools::ytdlp_path().is_none() {
            set_status("yt-dlp is missing — check your internet connection, then restart.".into(), false);
        } else if tools::find_ffmpeg().is_none() {
            set_status("Ready, but ffmpeg is missing: quality is limited and audio conversion won't work.".into(), false);
        } else {
            // Nothing to report: keep the status bar empty. Version details live in settings.
            set_status(String::new(), true);
        }

        let version = format!(
            "yt-dlp {}{}",
            tools::ytdlp_version().unwrap_or_else(|| "not installed".into()),
            updates::current_build().map(|b| format!(" · app version {b}")).unwrap_or_default()
        );
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_version_text(version.into()));

        let (lock, cv) = &shared.setup_done;
        *lock.lock().unwrap() = true;
        cv.notify_all();

        // Only a reminder: nothing is downloaded or installed here. Checked at
        // start and every few hours after, so a long-running app hears too.
        updates::cleanup_after_update();
        loop {
            match updates::newer_build() {
                Ok(Some(build)) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        // Not again for a version already offered (and perhaps
                        // put off with "Later"), nor while one is installing.
                        if build as i32 <= ui.get_update_build() || ui.get_update_done() {
                            return;
                        }
                        ui.set_update_build(build as i32);
                        ui.set_update_text(format!("A newer version of the app is available (version {build}).").into());
                        ui.set_update_button(
                            if updates::can_self_install() { "Update now" } else { "Open download page" }.into(),
                        );
                    });
                }
                Ok(None) => {}
                Err(e) => log(format!("Couldn't check for a newer app version: {e}")),
            }
            std::thread::sleep(Duration::from_secs(3 * 3600));
        }
    });
}

/// Windows 11 draws frameless windows square and without a shadow unless asked.
#[cfg(windows)]
fn round_window_corners(ui: &AppWindow) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const core::ffi::c_void, size: u32) -> i32;
    }
    ui.window().with_winit_window(|w| {
        if let Ok(handle) = w.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                let round: u32 = 2; // DWMWCP_ROUND
                // 33 = DWMWA_WINDOW_CORNER_PREFERENCE; ignored on Windows 10.
                unsafe {
                    DwmSetWindowAttribute(h.hwnd.get(), 33, &round as *const u32 as *const _, 4);
                }
            }
        }
    });
}

fn main() -> Result<(), slint::PlatformError> {
    updates::remember_exe();

    // Diagnostic: show a test notice, then exit.
    if std::env::args().nth(1).as_deref() == Some("--test-notify") {
        #[cfg(windows)]
        winnotify::register();
        match show_notice("YT Downloader", "Test notice") {
            Ok(()) => println!("notice shown"),
            Err(e) => println!("notice failed: {e}"),
        }
        std::thread::sleep(Duration::from_secs(2));
        return Ok(());
    }

    // Off the start-up path: the window shouldn't wait for it.
    #[cfg(windows)]
    std::thread::spawn(winnotify::register);

    // Diagnostic: print the address "Grab from browser" would use, then exit.
    if std::env::args().nth(1).as_deref() == Some("--print-browser-url") {
        println!("{}", browser::grab_url().unwrap_or_else(|| "(none found)".into()));
        return Ok(());
    }

    // Diagnostic: print what the Grab button's light goes by, then exit.
    if std::env::args().nth(1).as_deref() == Some("--print-front-url") {
        println!("window: {}", browser::front_window().unwrap_or_else(|| "(no browser in sight)".into()));
        println!("address: {}", browser::front_url().unwrap_or_else(|| "(none)".into()));
        return Ok(());
    }

    // macOS keeps its own close/minimize/zoom buttons, laid over the app's header.
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::WindowAttributesExtMacOS;
        let _ = slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attrs| {
                attrs
                    .with_titlebar_transparent(true)
                    .with_fullsize_content_view(true)
                    .with_title_hidden(true)
            })
            .select();
    }

    let ui = AppWindow::new()?;
    // Linux: give the window an identity and register a launcher with the app's
    // icon, so the dock, taskbar and app menu show it instead of a generic one.
    #[cfg(target_os = "linux")]
    {
        let _ = slint::set_xdg_app_id(linux::APP_ID);
        linux::install_launcher();
    }
    ui.set_custom_frame(!cfg!(target_os = "macos"));
    ui.set_mac_titlebar(cfg!(target_os = "macos"));
    let settings = load_settings();

    let max_parallel = std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(2)
        .clamp(2, 4);
    let shared = Arc::new(Shared {
        setup_done: (Mutex::new(false), Condvar::new()),
        free_slots: (Mutex::new(max_parallel), Condvar::new()),
        max_parallel,
        cancelled: Mutex::new(HashSet::new()),
        running: Mutex::new(HashMap::new()),
        files: Mutex::new(HashMap::new()),
        premium_blocked: Mutex::new(HashMap::new()),
        notes: Mutex::new(HashMap::new()),
        needs_sign_in: Mutex::new(HashMap::new()),
        unseen: Mutex::new((0, 0, String::new())),
        browser_url: Mutex::new(None),
        clip_urls: Mutex::new(Vec::new()),
        minimized: AtomicBool::new(false),
        heights: Mutex::new(HashMap::new()),
        failed_requests: Mutex::new(HashMap::new()),
        taken: Mutex::new(HashSet::new()),
        thumbs: Mutex::new(HashMap::new()),
        thumb_started: Mutex::new(HashSet::new()),
        // On macOS, asking a browser for its address shows a permission prompt,
        // so only start watching there after the user has pressed Grab once.
        watch_browser: AtomicBool::new(cfg!(windows)),
        window_hidden: AtomicBool::new(false),
    });

    // Earlier versions kept video and audio in one list, so a saved choice may be
    // an audio one: that then becomes the audio choice with audio switched on.
    let saved = starting_quality(&settings);
    let (video, legacy_audio) = if is_audio(saved) { (DEFAULT_QUALITY, Some(saved)) } else { (saved, None) };
    let audio = settings
        .audio_quality
        .filter(|&q| q < QUALITIES.len() && is_audio(q))
        .or(legacy_audio)
        .unwrap_or(DEFAULT_AUDIO);
    ui.set_video_quality(video as i32);
    ui.set_audio_quality(audio as i32);
    ui.set_audio_mode(settings.audio_mode.unwrap_or(legacy_audio.is_some()));
    // Start in the short list unless the saved video choice only exists in the full one.
    ui.set_show_all_qualities(
        settings.more_qualities.unwrap_or(false) || !VIDEO_SHORT.iter().any(|q| q.0 == video),
    );
    refresh_quality_list(&ui);
    let browsers: Vec<SharedString> = SIGN_IN.iter().map(|b| (*b).into()).collect();
    ui.set_browsers(ModelRc::new(VecModel::from(browsers)));
    // Off unless the user turned it on: the app asks the first time a video needs a login.
    ui.set_browser_index(if settings.sign_in_auto.unwrap_or(false) { 0 } else { 1 });
    set_save_dir(&ui, &settings.save_dir.clone().unwrap_or_else(default_save_dir));
    ui.set_on_top(settings.on_top.unwrap_or(false));
    ui.set_jobs(ModelRc::new(VecModel::<Job>::default()));
    let last_id = load_history(&ui, &shared);
    refresh_summary(&ui);
    ui.set_grab_supported(browser::supported());

    // Mini mode: a small always-on-top strip. Remembers the full window's size.
    let full_size: Rc<RefCell<Option<slint::LogicalSize>>> = Rc::new(RefCell::new(None));
    let set_mini = {
        let weak = ui.as_weak();
        let full_size = full_size.clone();
        Rc::new(move |mini: bool| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_mini() == mini {
                return;
            }
            let window = ui.window();
            if mini {
                window.set_maximized(false);
                *full_size.borrow_mut() = Some(window.size().to_logical(window.scale_factor()));
                ui.set_mini(true);
                let height = if ui.get_grab_supported() { 132.0 } else { 126.0 };
                window.set_size(slint::LogicalSize::new(360.0, height));
            } else {
                ui.set_mini(false);
                let size = (*full_size.borrow()).unwrap_or(slint::LogicalSize::new(440.0, 500.0));
                window.set_size(size);
            }
        })
    };
    // Open the way it was left: same size, same place, mini mode if it was on.
    if let (Some(w), Some(h)) = (settings.win_w, settings.win_h) {
        ui.window().set_size(slint::LogicalSize::new(w.clamp(360.0, 3000.0), h.clamp(340.0, 2000.0)));
    }
    {
        let weak = ui.as_weak();
        let set_mini = set_mini.clone();
        let place = settings.win_x.zip(settings.win_y);
        let was_mini = settings.mini.unwrap_or(false);
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((x, y)) = place {
                // Only if that spot is still on a screen (a monitor may be gone).
                let mut on_screen = false;
                ui.window().with_winit_window(|w| {
                    on_screen = w.available_monitors().any(|m| {
                        let (p, s) = (m.position(), m.size());
                        x + 60 >= p.x && x + 60 < p.x + s.width as i32 && y >= p.y && y + 30 < p.y + s.height as i32
                    });
                });
                if on_screen {
                    ui.window().set_position(slint::PhysicalPosition::new(x, y));
                }
            }
            if was_mini {
                set_mini(true);
            }
        });
    }

    ui.on_toggle_mini({
        let weak = ui.as_weak();
        let set_mini = set_mini.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                set_mini(!ui.get_mini());
            }
        }
    });

    // New-version reminder. Installing only ever happens from this button.
    let update_installed = Rc::new(RefCell::new(false));
    ui.on_update_dismissed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_update_text("".into());
            }
        }
    });
    ui.on_update_clicked({
        let weak = ui.as_weak();
        let update_installed = update_installed.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if *update_installed.borrow() {
                match updates::relaunch() {
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => ui.set_update_text(format!("Couldn't restart ({e}). Close and reopen the app.").into()),
                }
                return;
            }
            let build = ui.get_update_build();
            if build <= 0 || !updates::can_self_install() {
                let _ = open::that(updates::DOWNLOAD_PAGE);
                return;
            }
            ui.set_update_text(format!("Downloading version {build}…").into());
            ui.set_update_button("".into());
            let weak = weak.clone();
            std::thread::spawn(move || {
                let result = updates::install().map_err(|e| e.to_string());
                let _ = weak.upgrade_in_event_loop(move |ui| match result {
                    Ok(()) => {
                        ui.set_update_text(format!("Version {build} is installed. Restart the app to start using it.").into());
                        ui.set_update_button("Restart now".into());
                        ui.set_update_done(true);
                    }
                    Err(e) => {
                        // The technical reason goes to the log; the banner says
                        // what to do about it.
                        log_line(&format!("The update didn't install: {e}"));
                        let text = if e.contains("status code") {
                            format!("Version {build} couldn't be downloaded just now. Try again later, or get it from the download page.")
                        } else if e.contains("ermission") || e.contains("denied") || e.contains("in use") {
                            "The update couldn't replace the app's file. Get it from the download page instead.".to_string()
                        } else {
                            "The update couldn't be downloaded. Check your internet connection, or get it from the download page.".to_string()
                        };
                        ui.set_update_text(text.into());
                        ui.set_update_button("Open download page".into());
                        ui.set_update_build(0);
                    }
                });
            });
        }
    });
    // The click handler runs on the window's thread; mirror "installed" into its flag.
    ui.on_update_done_changed({
        let update_installed = update_installed.clone();
        move |done| *update_installed.borrow_mut() = done
    });

    let next_id = Rc::new(RefCell::new(last_id));
    // What the open question is about: a download waiting for the playlist /
    // channel answer, or a finished job whose files are about to be deleted.
    let pending: Rc<RefCell<Option<Pending>>> = Rc::new(RefCell::new(None));

    let start_job = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        let next_id = next_id.clone();
        Rc::new(move |req: Request| {
            let Some(ui) = weak.upgrade() else { return };
            let id = {
                let mut n = next_id.borrow_mut();
                *n += 1;
                *n
            };
            with_jobs(&ui, |jobs| {
                jobs.insert(0, Job {
                    id,
                    title: req.url.clone().into(),
                    status: "Starting…".into(),
                    progress: 0.0,
                    active: true,
                    failed: false,
                    has_file: false,
                    has_thumb: false,
                    thumb: Default::default(),
                    can_retry: false,
                    detail: Default::default(),
                });
            });
            shared.taken.lock().unwrap().insert(request_key(&req.url, &req));
            ui.set_url("".into());
            refresh_summary(&ui);
            let weak = weak.clone();
            let shared = shared.clone();
            std::thread::spawn(move || run_job(weak, shared, id, req));
        })
    };

    // Starts downloads for the links found in `text`. One link gets the usual
    // playlist / channel question. Several links start straight away, each as a
    // single video; whole channels are left out of a bulk download.
    let queue_links = {
        let weak = ui.as_weak();
        let pending = pending.clone();
        let start_job = start_job.clone();
        let set_mini = set_mini.clone();
        Rc::new(move |text: String, nothing_found: &str| -> bool {
            let Some(ui) = weak.upgrade() else { return false };
            let urls = extract_urls(&text);
            if urls.is_empty() {
                flash_status(&ui, nothing_found, false);
                return false;
            }
            let q = QUALITIES[selected_quality(&ui)];
            let request = |url: &str| Request {
                url: url.to_string(),
                out_dir: ui.get_save_dir().to_string(),
                height: q.1.to_string(),
                audio: q.2.to_string(),
                audio_quality: q.3.to_string(),
                premium: q.4,
                premium_name: false,
                playlist: false,
                browser: None,
                auto_sign_in: ui.get_browser_index() == 0,
            };

            if urls.len() > 1 {
                let (channels, videos): (Vec<&String>, Vec<&String>) =
                    urls.iter().partition(|u| url_is_youtube_channel(u));
                for url in &videos {
                    let mut req = request(url);
                    // A playlist link among them is downloaded whole, into its own folder.
                    req.playlist = url_is_playlist_only(url);
                    start_job(req);
                }
                let mut status = format!("Started {} downloads.", videos.len());
                if !channels.is_empty() {
                    status.push_str(&format!(
                        " Left out {} channel link(s): download a channel on its own.",
                        channels.len()
                    ));
                }
                flash_status(&ui, &status, channels.is_empty());
                return true;
            }

            let url = urls[0].clone();
            let mut req = request(&url);
            ui.set_status("".into());
            ui.set_status_ok(true);

            // The question below doesn't fit in the mini window.
            if url_is_youtube_channel(&url) || url_has_playlist(&url) {
                set_mini(false);
            }

            if url_is_youtube_channel(&url) {
                req.playlist = true;
                *pending.borrow_mut() = Some(Pending::Download(req));
                ui.set_dialog_title("This link is a whole channel".into());
                ui.set_dialog_text("Downloading it gets every video on the channel. That can be hundreds of files and many gigabytes.".into());
                ui.set_dialog_primary("Download the whole channel".into());
                ui.set_dialog_secondary("".into());
                ui.set_dialog_check_label("".into());
                ui.set_dialog_visible(true);
            } else if url_is_playlist_only(&url) {
                req.playlist = true;
                *pending.borrow_mut() = Some(Pending::Download(req));
                ui.set_dialog_title("Download this whole playlist?".into());
                ui.set_dialog_text("Every video in the playlist is downloaded, into a folder named after the playlist inside your save folder.".into());
                ui.set_dialog_primary("Download playlist".into());
                ui.set_dialog_secondary("".into());
                ui.set_dialog_check_label("".into());
                ui.set_dialog_visible(true);
            } else if url_has_playlist(&url) {
                *pending.borrow_mut() = Some(Pending::Download(req));
                ui.set_dialog_title("This link contains a playlist".into());
                ui.set_dialog_text("Download every video in the playlist (into a folder named after the playlist), or only this one video?".into());
                ui.set_dialog_primary("Whole playlist".into());
                ui.set_dialog_secondary("Just this video".into());
                ui.set_dialog_check_label("".into());
                ui.set_dialog_visible(true);
            } else {
                start_job(req);
            }
            true
        })
    };

    ui.on_download_label(|text, audio| download_label(&text, audio).into());

    // The window passes along what is on the clipboard so the Download button
    // can show whether there is a link to take. Only that yes/no is kept.
    ui.on_clipboard_checked({
        let weak = ui.as_weak();
        let shared = shared.clone();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                // A link already downloaded at the current quality isn't offered
                // again just because it is still on the clipboard.
                let probe = current_choice(&ui);
                let taken = shared.taken.lock().unwrap();
                let fresh: Vec<String> =
                    extract_urls(&text).into_iter().filter(|u| !taken.contains(&request_key(u, &probe))).collect();
                drop(taken);
                let label = clipboard_label(&fresh, ui.get_grab_supported());
                *shared.clip_urls.lock().unwrap() = fresh;
                refresh_grab_light(&ui, &shared);
                if ui.get_clipboard_label() != label.as_str() {
                    ui.set_clipboard_label(label.into());
                }
            }
        }
    });

    // The Download button: the window has just copied the clipboard into `url`.
    ui.on_download({
        let weak = ui.as_weak();
        let queue_links = queue_links.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_url().to_string();
            ui.set_url("".into());
            queue_links(text, "No link in the box or on the clipboard. Copy a video link, then press Download.");
        }
    });

    ui.on_premium_unavailable({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let pending = pending.clone();
        let set_mini = set_mini.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((req, block, checked)) = shared.premium_blocked.lock().unwrap().remove(&id) else { return };
            if ui.get_dialog_visible() {
                return; // another question is open; the row still shows why it stopped
            }
            set_mini(false);

            const WHY: &str = "YouTube only offers Premium quality to an account that is signed in and has \
                               YouTube Premium.";
            let (text, primary, secondary) = match block {
                PremiumBlock::SignInOff => (
                    format!("{WHY}\n\nSign in is switched off in settings, so the app didn't look for your login."),
                    "Turn on Sign in and retry",
                    "Download best available instead",
                ),
                PremiumBlock::NoBrowser => (
                    format!(
                        "{WHY}\n\nThe app found no browser login on this computer. Sign in to YouTube with \
                         your Premium account in your browser, then download again."
                    ),
                    "Download best available instead",
                    "",
                ),
                PremiumBlock::NotOffered => (
                    format!(
                        "{WHY}\n\nThe app checked your logins in {} and none gave a Premium version. Either \
                         you aren't signed in to a Premium account there, or this video has no Premium \
                         version. Sign in to YouTube with your Premium account in your browser, then \
                         download again.",
                        checked.join(", ")
                    ),
                    "Download best available instead",
                    "",
                ),
            };
            *pending.borrow_mut() = Some(Pending::PremiumUnavailable { id, req, block });
            ui.set_dialog_title("Premium quality isn't available".into());
            ui.set_dialog_text(text.into());
            ui.set_dialog_primary(primary.into());
            ui.set_dialog_secondary(secondary.into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });

    ui.on_sign_in_needed({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let pending = pending.clone();
        let set_mini = set_mini.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((req, tried)) = shared.needs_sign_in.lock().unwrap().remove(&id) else { return };
            if ui.get_dialog_visible() {
                return; // another question is open; the row still shows the error
            }
            set_mini(false);

            const WHY: &str = "The site only shows this video to signed-in accounts. That usually means it is \
                               age-restricted, private or members-only.";
            let (title, text, primary) = if !req.auto_sign_in {
                (
                    "This video needs you to be signed in",
                    format!(
                        "{WHY}\n\nThe app can use the site login saved in a browser on this computer. \
                         Sign in is currently off. Turning it on keeps it on for later downloads; you \
                         can switch it off again in settings."
                    ),
                    "Turn on Sign in and retry",
                )
            } else if tried.is_empty() {
                (
                    "This video needs you to be signed in",
                    format!(
                        "{WHY}\n\nThe app looked for a browser login to use (Chrome, Edge, Firefox, Brave, \
                         Opera, Vivaldi) and found none on this computer. Sign in to the site in one of \
                         those browsers, then try again."
                    ),
                    "Try again",
                )
            } else {
                (
                    "Signing in didn't work",
                    format!(
                        "{WHY}\n\nThe app tried the logins from {} and the site still refused. Sign in to the \
                         site in one of those browsers, then try again. Closing the browser first can help, \
                         and Firefox logins tend to work most reliably.",
                        tried.join(", ")
                    ),
                    "Try again",
                )
            };
            *pending.borrow_mut() = Some(Pending::SignIn { id, req });
            ui.set_dialog_title(title.into());
            ui.set_dialog_text(text.into());
            ui.set_dialog_primary(primary.into());
            ui.set_dialog_secondary("".into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });

    ui.on_dialog_result({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let pending = pending.clone();
        let start_job = start_job.clone();
        move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_dialog_visible(false);
            match pending.borrow_mut().take() {
                Some(Pending::Download(mut req)) => {
                    match choice {
                        1 => req.playlist = true,
                        2 => req.playlist = false,
                        _ => return,
                    }
                    start_job(req);
                }
                Some(Pending::PremiumUnavailable { id, mut req, block }) if choice != 0 => {
                    // Either way the stopped row goes and a new download starts.
                    with_jobs(&ui, |jobs| {
                        if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                            jobs.remove(row);
                        }
                    });
                    if choice == 1 && block == PremiumBlock::SignInOff {
                        // Turn Sign in on and try for Premium again.
                        ui.set_browser_index(0);
                        save_settings(&ui);
                        req.auto_sign_in = true;
                    } else {
                        // Best regular quality instead.
                        req.premium = false;
                    }
                    start_job(req);
                }
                Some(Pending::SignIn { id, mut req }) if choice == 1 => {
                    // Make sure automatic sign-in is on, drop the failed row, and try again.
                    ui.set_browser_index(0);
                    save_settings(&ui);
                    with_jobs(&ui, |jobs| {
                        if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                            jobs.remove(row);
                        }
                    });
                    req.auto_sign_in = true;
                    req.browser = None;
                    start_job(req);
                }
                Some(Pending::Failed(id)) if choice == 1 => ui.invoke_job_retry(id),
                Some(Pending::Clear) if choice == 1 => {
                    let mut gone: Vec<i32> = Vec::new();
                    with_jobs(&ui, |jobs| {
                        for i in (0..jobs.row_count()).rev() {
                            if let Some(job) = jobs.row_data(i).filter(|j| !j.active) {
                                gone.push(job.id);
                                jobs.remove(i);
                            }
                        }
                    });
                    for id in gone {
                        shared.files.lock().unwrap().remove(&id);
                        shared.failed_requests.lock().unwrap().remove(&id);
                        drop_thumbnail(&shared, id);
                    }
                    save_history(&ui, &shared);
                    refresh_summary(&ui);
                }
                Some(Pending::Uninstall) if choice == 1 => {
                    shared.cancelled.lock().unwrap().extend(shared.running.lock().unwrap().keys());
                    for pid in shared.running.lock().unwrap().values() {
                        kill_tree(*pid);
                    }
                    uninstall::run();
                    let _ = slint::quit_event_loop();
                }
                Some(Pending::Remove(id)) if choice == 1 => {
                    let files = shared.files.lock().unwrap().remove(&id).unwrap_or_default();
                    let also_delete = ui.get_dialog_checked();
                    let mut failed = 0;
                    for file in files.iter().filter(|f| also_delete && f.exists()) {
                        // Permanent: the file does not go to the recycle bin.
                        match std::fs::remove_file(file) {
                            Ok(()) => append_log(&ui, &format!("Deleted: {}", file.display())),
                            Err(e) => {
                                failed += 1;
                                append_log(&ui, &format!("Couldn't delete {}: {e}", file.display()));
                            }
                        }
                    }
                    if failed > 0 {
                        flash_status(&ui, &format!("{failed} file(s) couldn't be deleted — see the log."), false);
                    }
                    with_jobs(&ui, |jobs| {
                        if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                            jobs.remove(row);
                        }
                    });
                    drop_thumbnail(&shared, id);
                    save_history(&ui, &shared);
                    refresh_summary(&ui);
                }
                _ => {}
            }
        }
    });

    // The one button on each row: stop a running download, or remove a finished
    // one. Removing asks first when there is a file that could be deleted too.
    ui.on_job_action({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let pending = pending.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut ask_about: Option<String> = None;
            let mut removed = false;
            with_jobs(&ui, |jobs| {
                let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) else { return };
                let mut job = jobs.row_data(row).unwrap();
                if job.active {
                    shared.cancelled.lock().unwrap().insert(id);
                    if let Some(pid) = shared.running.lock().unwrap().get(&id).copied() {
                        kill_tree(pid);
                    }
                    job.status = "Cancelling…".into();
                    jobs.set_row_data(row, job);
                    return;
                }
                let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let existing = files.iter().filter(|f| f.exists()).count();
                if existing == 0 {
                    // Nothing on disk to decide about: just drop the entry.
                    shared.files.lock().unwrap().remove(&id);
                    jobs.remove(row);
                    removed = true;
                } else if existing == 1 {
                    ask_about = Some("Also delete the file permanently".to_string());
                } else {
                    ask_about = Some(format!("Also delete its {existing} files permanently"));
                }
            });
            if let Some(label) = ask_about {
                if ui.get_dialog_visible() {
                    return;
                }
                *pending.borrow_mut() = Some(Pending::Remove(id));
                ui.set_dialog_title("Remove this download from the list?".into());
                ui.set_dialog_text("Deleted files do not go to the recycle bin and cannot be recovered.".into());
                ui.set_dialog_check_label(label.into());
                ui.set_dialog_checked(false);
                ui.set_dialog_primary("Remove".into());
                ui.set_dialog_secondary("".into());
                ui.set_dialog_visible(true);
            }
            if removed {
                drop_thumbnail(&shared, id);
                save_history(&ui, &shared);
            }
            refresh_summary(&ui);
        }
    });

    ui.on_uninstall({
        let weak = ui.as_weak();
        let pending = pending.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            *pending.borrow_mut() = Some(Pending::Uninstall);
            ui.set_dialog_title("Uninstall YT Downloader?".into());
            ui.set_dialog_text(
                "This removes the app and everything it put on this computer: yt-dlp, ffmpeg, your settings \
                 and the downloads list. Running downloads are stopped.\n\nYour downloaded videos are kept."
                    .into(),
            );
            ui.set_dialog_primary("Uninstall".into());
            ui.set_dialog_secondary("".into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });

    // A failed row: its message opens the full text, its arrow tries again.
    ui.on_job_detail({
        let weak = ui.as_weak();
        let pending = pending.clone();
        let shared = shared.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut found: Option<Job> = None;
            with_jobs(&ui, |jobs| found = jobs.iter().find(|j| j.id == id));
            let Some(job) = found.filter(|j| j.failed) else { return };
            let can_retry = shared.failed_requests.lock().unwrap().contains_key(&id);
            *pending.borrow_mut() = Some(Pending::Failed(id));
            ui.set_dialog_title(job.status.clone());
            ui.set_dialog_text(
                if job.detail.is_empty() { "No further details were recorded.".into() } else { job.detail.clone() },
            );
            ui.set_dialog_primary(if can_retry { "Try again" } else { "" }.into());
            ui.set_dialog_secondary("".into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });
    ui.on_job_retry({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let start_job = start_job.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(req) = shared.failed_requests.lock().unwrap().remove(&id) else { return };
            with_jobs(&ui, |jobs| {
                if let Some(row) = (0..jobs.row_count()).find(|&i| jobs.row_data(i).map(|j| j.id) == Some(id)) {
                    jobs.remove(row);
                }
            });
            drop_thumbnail(&shared, id);
            start_job(req);
        }
    });

    // Play a finished download, or show it in its folder.
    let job_file = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        Rc::new(move |id: i32| -> Option<PathBuf> {
            let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
            let found = files.into_iter().find(|f| f.exists());
            if found.is_none() {
                if let Some(ui) = weak.upgrade() {
                    flash_status(&ui, "The file isn't there any more: it was moved or deleted.", false);
                }
            }
            found
        })
    };
    ui.on_job_play({
        let job_file = job_file.clone();
        move |id| {
            if let Some(file) = job_file(id) {
                if let Err(e) = open::that(&file) {
                    log_line(&format!("Couldn't open {}: {e}", file.display()));
                }
            }
        }
    });
    ui.on_job_show({
        let job_file = job_file.clone();
        move |id| {
            if let Some(file) = job_file(id) {
                show_in_folder(&file);
            }
        }
    });

    ui.on_clear_finished({
        let weak = ui.as_weak();
        let pending = pending.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut finished = 0;
            with_jobs(&ui, |jobs| finished = jobs.iter().filter(|j| !j.active).count());
            if finished == 0 || ui.get_dialog_visible() {
                return;
            }
            *pending.borrow_mut() = Some(Pending::Clear);
            ui.set_dialog_title("Clear the list?".into());
            ui.set_dialog_text(
                "Finished and failed downloads are removed from the list. Your files are kept.".into(),
            );
            ui.set_dialog_primary("Clear".into());
            ui.set_dialog_secondary("".into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });

    // Light up the Grab button while a browser that can be seen on screen is on
    // a page with a video. The address is held only while it is
    // lit, and is not saved or sent anywhere.
    if browser::supported() {
        let weak = ui.as_weak();
        let shared = shared.clone();
        std::thread::spawn(move || {
            // Reading an address is the costly part (on macOS it asks the
            // browser), so in between only the window and its title are looked at.
            const READ_EVERY: Duration = Duration::from_millis(2500);
            let tick = Duration::from_millis(if cfg!(windows) { 700 } else { 2500 });
            let mut last: Option<String> = None;
            let mut seen: Option<String> = None;
            let mut address: Option<String> = None;
            let mut read_at = std::time::Instant::now();
            // Pages already checked for a video, so each is asked about once.
            // No answer yet: still being checked, and dark until then.
            let checked: Arc<Mutex<HashMap<String, Option<bool>>>> = Arc::default();
            loop {
                std::thread::sleep(tick);
                // Find out whether the window is minimized; nothing to light then.
                {
                    let shared = shared.clone();
                    if weak
                        .upgrade_in_event_loop(move |ui| {
                            shared.minimized.store(ui.window().is_minimized(), Ordering::Relaxed);
                            // (a download or another quality may have changed the answer)
                            refresh_grab_light(&ui, &shared);
                        })
                        .is_err()
                    {
                        break; // the window is gone
                    }
                }
                let watching = shared.watch_browser.load(Ordering::Relaxed)
                    && !shared.window_hidden.load(Ordering::Relaxed)
                    && !shared.minimized.load(Ordering::Relaxed);
                let window = if watching { browser::front_window() } else { None };
                if window.is_none() {
                    address = None;
                } else if window != seen || read_at.elapsed() >= READ_EVERY {
                    address = browser::front_url().filter(|u| browser::is_grab_target(u));
                    read_at = std::time::Instant::now();
                }
                seen = window;
                let page = address.clone().filter(|url| {
                    if browser::surely_video(url) {
                        return true;
                    }
                    if tools::ytdlp_path().is_none() {
                        return false; // still setting up: ask again next time round
                    }
                    let mut known = checked.lock().unwrap();
                    if let Some(answer) = known.get(url) {
                        return *answer == Some(true);
                    }
                    // One check at a time; the light must not wait for it.
                    if known.values().any(|answer| answer.is_none()) {
                        return false;
                    }
                    if known.len() > 300 {
                        known.clear();
                    }
                    known.insert(url.clone(), None);
                    let (checked, url) = (checked.clone(), url.clone());
                    std::thread::spawn(move || {
                        let answer = page_has_video(&url);
                        checked.lock().unwrap().insert(url, Some(answer));
                    });
                    false
                });
                if page != last {
                    last = page.clone();
                    let shared = shared.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        *shared.browser_url.lock().unwrap() = page;
                        refresh_grab_light(&ui, &shared);
                    });
                }
            }
        });
    }

    ui.on_grab({
        let weak = ui.as_weak();
        let shared = shared.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_status("Looking for a browser tab…".into());
            ui.set_status_ok(true);
            let weak = weak.clone();
            let shared = shared.clone();
            // Off the window's thread: reading another program's window can take a moment.
            std::thread::spawn(move || {
                let found = browser::grab_url();
                let _ = weak.upgrade_in_event_loop(move |ui| match found {
                    Some(url) => {
                        shared.watch_browser.store(true, Ordering::Relaxed);
                        ui.set_status("".into());
                        ui.set_url(url.into());
                        ui.invoke_download();
                    }
                    None => {
                        flash_status(&ui, "Couldn't find an open browser tab. Open the video in your browser, then try again.", false);
                    }
                });
            });
        }
    });

    ui.on_browse({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut dialog = rfd::FileDialog::new().set_title("Choose where to save downloads");
            let current = PathBuf::from(ui.get_save_dir().as_str());
            if current.is_dir() {
                dialog = dialog.set_directory(current);
            }
            if let Some(dir) = dialog.pick_folder() {
                set_save_dir(&ui, &dir.to_string_lossy());
                save_settings(&ui);
            }
        }
    });

    ui.on_open_folder({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let dir = ui.get_save_dir().to_string();
            let _ = std::fs::create_dir_all(&dir);
            if let Err(e) = open::that(&dir) {
                append_log(&ui, &format!("Couldn't open the folder: {e}"));
            }
        }
    });

    ui.on_settings_changed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                remember_selection(&ui);
                save_settings(&ui);
            }
        }
    });
    // "More options" ticked or unticked, or the music note pressed: swap the
    // list, restoring the choice remembered for that mode.
    ui.on_qualities_mode_changed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                refresh_quality_list(&ui);
                save_settings(&ui);
            }
        }
    });

    ui.on_start_drag({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        }
    });
    ui.on_start_resize({
        let weak = ui.as_weak();
        move |dir| {
            use winit::window::ResizeDirection as D;
            let direction = match dir {
                0 => D::North,
                1 => D::South,
                2 => D::West,
                3 => D::East,
                4 => D::NorthWest,
                5 => D::NorthEast,
                6 => D::SouthWest,
                _ => D::SouthEast,
            };
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(direction);
                });
            }
        }
    });
    // The window can hide to an icon: the system tray on Windows (minimize
    // button; close still quits) and the menu bar on macOS (red close button;
    // Quit is in the icon's menu). Elsewhere, or if the icon couldn't be made,
    // minimize and close behave normally.
    let has_tray = Rc::new(std::cell::Cell::new(false));
    let hide_to_tray = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        // The notice that says where the window went is shown once, ever.
        let told = Rc::new(std::cell::Cell::new(load_settings().tray_told.unwrap_or(false)));
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            shared.window_hidden.store(true, Ordering::Relaxed);
            ui.window().with_winit_window(|w| w.set_visible(false));
            ui.set_window_hidden(true);
            if !told.replace(true) {
                let mut s = load_settings();
                s.tray_told = Some(true);
                if let Ok(json) = serde_json::to_string_pretty(&s) {
                    let _ = std::fs::write(settings_path(), json);
                }
                // A system notice, like the old Windows tray bubble, once the
                // window is already out of the way.
                if cfg!(target_os = "macos") {
                    notify("YT Downloader is still running", "Click its icon in the menu bar to open it again.");
                } else {
                    notify("YT Downloader is still running", "Click its icon in the system tray to open it again.");
                }
            }
        })
    };

    ui.on_minimize({
        let weak = ui.as_weak();
        let has_tray = has_tray.clone();
        let hide_to_tray = hide_to_tray.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if has_tray.get() {
                hide_to_tray();
            } else {
                ui.window().set_minimized(true);
            }
        }
    });

    // macOS: the system's red close button hides to the menu bar instead of quitting.
    ui.window().on_close_requested({
        let has_tray = has_tray.clone();
        let hide_to_tray = hide_to_tray.clone();
        move || {
            if cfg!(target_os = "macos") && has_tray.get() {
                hide_to_tray();
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
        }
    });

    #[cfg(any(windows, target_os = "macos"))]
    let _tray_timers = {
        let slot: Rc<RefCell<Option<tray::Tray>>> = Rc::new(RefCell::new(None));

        // Create the icon once the event loop is running (macOS requires that).
        let create = slint::Timer::default();
        create.start(slint::TimerMode::SingleShot, Duration::from_millis(200), {
            let slot = slot.clone();
            let has_tray = has_tray.clone();
            let weak = ui.as_weak();
            move || {
                if let Some(tray) = tray::Tray::new() {
                    *slot.borrow_mut() = Some(tray);
                    has_tray.set(true);
                    if let Some(ui) = weak.upgrade() {
                        ui.set_tray_available(true);
                    }
                }
            }
        });

        let poll = slint::Timer::default();
        poll.start(slint::TimerMode::Repeated, Duration::from_millis(150), {
            let weak = ui.as_weak();
            let shared = shared.clone();
            move || {
                let action = slot.borrow().as_ref().and_then(|t| t.poll());
                match action {
                    Some(tray::Action::Show) => {
                        shared.window_hidden.store(false, Ordering::Relaxed);
                        if let Some(ui) = weak.upgrade() {
                            ui.set_window_hidden(false);
                            ui.window().with_winit_window(|w| {
                                w.set_visible(true);
                                w.set_minimized(false);
                                w.focus_window();
                            });
                        }
                    }
                    Some(tray::Action::Quit) => {
                        let _ = slint::quit_event_loop();
                    }
                    None => {}
                }
            }
        });
        (create, poll)
    };
    ui.on_toggle_maximize({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let w = ui.window();
                w.set_maximized(!w.is_maximized());
            }
        }
    });
    ui.on_close_window(|| {
        let _ = slint::quit_event_loop();
    });

    #[cfg(windows)]
    {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(50), move || {
            if let Some(ui) = weak.upgrade() {
                round_window_corners(&ui);
            }
        });
    }

    start_setup(ui.as_weak(), shared.clone());

    // A link passed on the command line starts downloading straight away.
    if let Some(url) = std::env::args().nth(1).and_then(|a| extract_url(&a)) {
        ui.set_url(url.into());
        ui.invoke_download();
    }

    let result = ui.run();
    save_window(&ui, *full_size.borrow());

    // Don't leave downloads running after the window closes.
    for pid in shared.running.lock().unwrap().values() {
        kill_tree(*pid);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{error_needs_sign_in, extract_urls, quality_suffix, starting_quality, Request, Settings, QUALITIES};

    #[test]
    fn finds_every_link_once() {
        let text = "https://youtu.be/a\nsome words https://vimeo.com/1, and\nhttps://youtu.be/a again\n";
        assert_eq!(extract_urls(text), vec!["https://youtu.be/a", "https://vimeo.com/1"]);
        assert!(extract_urls("no links here").is_empty());
    }

    #[test]
    fn button_words_follow_the_link() {
        use super::{clipboard_label, download_label, small_thumbnail};
        assert_eq!(download_label("hello", false), "");
        assert_eq!(download_label("https://youtu.be/a", false), "Download");
        assert_eq!(download_label("https://youtu.be/a", true), "Download audio");
        assert_eq!(download_label("https://www.youtube.com/playlist?list=PL1", false), "Download playlist");
        // One video that happens to sit in a playlist: the question comes after pressing.
        assert_eq!(download_label("https://www.youtube.com/watch?v=a&list=PL1", false), "Download");
        assert_eq!(download_label("https://www.youtube.com/@someone", false), "Download channel");
        assert_eq!(download_label("https://youtu.be/a https://youtu.be/b", false), "Download 2 links");
        let links = |text: &str| extract_urls(text);
        assert_eq!(clipboard_label(&links("nothing"), true), "");
        assert_eq!(clipboard_label(&links("https://youtu.be/a"), false), "Download from clipboard");
        assert_eq!(clipboard_label(&links("https://youtu.be/a"), true), "From clipboard");
        assert_eq!(clipboard_label(&links("https://www.youtube.com/playlist?list=PL1"), true), "Clipboard playlist");
        assert_eq!(
            small_thumbnail("https://i.ytimg.com/vi_webp/abc-_123XYZ/maxresdefault.webp"),
            "https://i.ytimg.com/vi/abc-_123XYZ/mqdefault.jpg"
        );
        assert_eq!(small_thumbnail("https://example.com/t.jpg"), "https://example.com/t.jpg");
    }

    #[test]
    fn one_video_has_one_name() {
        use super::page_id;
        let id = page_id("https://www.youtube.com/watch?v=ab-_1");
        for same in [
            "https://youtu.be/ab-_1?si=xyz",
            "https://www.youtube.com/watch?v=ab-_1&t=42s",
            "https://m.youtube.com/watch?list=PL1&v=ab-_1",
            "https://www.youtube.com/shorts/ab-_1",
        ] {
            assert_eq!(page_id(same), id, "{same}");
        }
        assert_ne!(page_id("https://youtu.be/other"), id);
        assert_ne!(page_id("https://www.youtube.com/playlist?list=PL1"), id);
        assert_eq!(page_id("https://vimeo.com/1/"), "https://vimeo.com/1");
    }

    #[test]
    fn errors_are_put_in_plain_words() {
        use super::friendly_error;
        assert!(friendly_error("ERROR: [generic] Unable to download webpage: HTTP Error 404: File not found").starts_with("Not found"));
        assert_eq!(friendly_error("ERROR: [youtube] abc: Video unavailable"), "This video is unavailable");
        assert!(friendly_error("ERROR: Unsupported URL: https://example.com/").starts_with("No downloadable video"));
        assert!(friendly_error("ERROR: [youtube] abc: Sign in to confirm your age").contains("signed in"));
        // Anything unrecognised keeps its own words, without the lead-in.
        assert_eq!(friendly_error("ERROR: [youtube] abc: Something new happened"), "Something new happened");
        assert_eq!(friendly_error("yt-dlp stopped unexpectedly: boom"), "yt-dlp stopped unexpectedly: boom");
    }

    #[test]
    fn default_quality_is_1080p_and_old_default_moves_once() {
        assert_eq!(QUALITIES[starting_quality(&Settings::default())].1, "1080");
        // Saved by an older version, still on the old 480p default: moved up.
        let old = Settings { quality: Some(5), ..Default::default() };
        assert_eq!(QUALITIES[starting_quality(&old)].1, "1080");
        // Chosen after the change: 480p is respected.
        let chosen = Settings { quality: Some(5), defaults_version: Some(1), ..Default::default() };
        assert_eq!(QUALITIES[starting_quality(&chosen)].1, "480");
        // Any other saved choice is kept.
        let other = Settings { quality: Some(4), ..Default::default() };
        assert_eq!(QUALITIES[starting_quality(&other)].1, "720");
    }

    fn request(audio: &str, audio_quality: &str) -> Request {
        Request {
            url: String::new(),
            out_dir: String::new(),
            height: "1080".into(),
            audio: audio.into(),
            audio_quality: audio_quality.into(),
            premium: false,
            premium_name: false,
            playlist: false,
            browser: None,
            auto_sign_in: false,
        }
    }

    #[test]
    fn file_names_differ_by_quality() {
        assert_eq!(quality_suffix(&request("", "")), "%(height& {}p|)s");
        assert_eq!(quality_suffix(&request("mp3", "320K")), " 320k");
        assert_eq!(quality_suffix(&request("mp3", "128K")), " 128k");
        assert_eq!(quality_suffix(&request("m4a", "")), "");
        assert_eq!(quality_suffix(&request("best", "")), "");
        // Premium and regular 1080p of the same video must not share a file name.
        let mut premium = request("", "");
        premium.premium = true;
        premium.premium_name = true;
        assert_ne!(quality_suffix(&premium), quality_suffix(&request("", "")));
    }

    #[test]
    fn saved_positions_keep_their_meaning() {
        assert_eq!(QUALITIES[3].1, "1080");
        assert!(!QUALITIES[3].4);
        assert_eq!(QUALITIES[11].3, "128K");
        assert!(QUALITIES[12].4);
    }

    #[test]
    fn lists_point_at_the_right_qualities() {
        use super::{is_audio, AUDIO, DEFAULT_AUDIO, DEFAULT_QUALITY, VIDEO_FULL, VIDEO_SHORT};
        let find = |list: &[(usize, &str)], name: &str| QUALITIES[list.iter().find(|q| q.1.starts_with(name)).unwrap().0];
        assert!(find(VIDEO_SHORT, "Premium").4);
        assert_eq!(find(VIDEO_SHORT, "Premium").1, ""); // best resolution, not capped at 1080p
        assert_eq!(find(VIDEO_SHORT, "Best").1, "");
        assert!(!find(VIDEO_SHORT, "Best").4);
        assert_eq!(find(VIDEO_SHORT, "Medium").1, "1080");
        assert_eq!(find(VIDEO_SHORT, "Low").1, "480");
        assert_eq!(find(AUDIO, "MP3 320").3, "320K");
        assert_eq!(find(AUDIO, "M4A").2, "m4a");
        // Video lists hold only video, the audio list only audio, and between
        // them the full video list and the audio list cover everything.
        assert!(VIDEO_SHORT.iter().chain(VIDEO_FULL).all(|q| !is_audio(q.0)));
        assert!(AUDIO.iter().all(|q| is_audio(q.0)));
        let mut all: Vec<usize> = VIDEO_FULL.iter().chain(AUDIO).map(|q| q.0).collect();
        all.sort();
        assert_eq!(all, (0..QUALITIES.len()).collect::<Vec<_>>());
        // Defaults are selectable.
        assert!(VIDEO_SHORT.iter().any(|q| q.0 == DEFAULT_QUALITY));
        assert!(AUDIO.iter().any(|q| q.0 == DEFAULT_AUDIO));
    }

    #[test]
    fn spots_errors_that_need_a_login() {
        assert!(error_needs_sign_in("ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate for some users."));
        assert!(error_needs_sign_in("ERROR: [youtube] abc: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies"));
        assert!(error_needs_sign_in("ERROR: [youtube] abc: Private video. Sign in if you've been granted access to this video"));
        assert!(error_needs_sign_in("ERROR: [youtube] abc: Join this channel to get access to members-only content"));
        assert!(!error_needs_sign_in("ERROR: [youtube] abc: Video unavailable"));
        assert!(!error_needs_sign_in("ERROR: unable to download video data: HTTP Error 403: Forbidden"));
    }
}
