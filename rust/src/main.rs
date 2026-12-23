#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
mod instance;
mod look;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
mod progress;
mod store;
mod tools;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod uninstall;
mod updates;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod winnotify;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use look::Look;
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

slint::include_modules!();

const INFO_PREFIX: &str = "YTDL_INFO::";
const FILE_PREFIX: &str = "YTDL_FILE::";
const THUMB_PREFIX: &str = "YTDL_THUMB::";
const HEIGHT_PREFIX: &str = "YTDL_HEIGHT::";
const FORMATS_PREFIX: &str = "YTDL_FORMATS::";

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

fn write_settings(s: &Settings) {
    if let Ok(json) = serde_json::to_string_pretty(s) {
        if let Err(e) = store::write(&settings_path(), json.as_bytes()) {
            log_line(&format!("Couldn't save the settings: {e}"));
        }
    }
}

fn save_settings(ui: &AppWindow) {
    // The rest (the window's place and size, and so on) is kept as it is.
    write_settings(&Settings {
        save_dir: Some(ui.get_save_dir().to_string()),
        quality: Some(ui.get_video_quality().max(0) as usize),
        audio_quality: Some(ui.get_audio_quality().max(0) as usize),
        audio_mode: Some(ui.get_audio_mode()),
        sign_in_auto: Some(ui.get_browser_index() == 0),
        defaults_version: Some(1),
        more_qualities: Some(ui.get_show_all_qualities()),
        on_top: Some(ui.get_on_top()),
        ..load_settings()
    });
}

const DEFAULT_SIZE: slint::LogicalSize = slint::LogicalSize { width: 440.0, height: 500.0 };
const STRIP_WIDTH: f32 = 360.0;

/// Notes the size of the full window while it has one of its own: not while it
/// is maximized, minimized or shrunk to the mini strip. (Just after leaving
/// mini mode the strip's size is still reported; it is too low to be real.)
fn note_normal_size(ui: &AppWindow, normal: &Cell<slint::LogicalSize>) {
    let window = ui.window();
    if ui.get_mini() || window.is_maximized() || window.is_minimized() {
        return;
    }
    let size = window.size().to_logical(window.scale_factor());
    if size.width >= 300.0 && size.height >= 300.0 {
        normal.set(size);
    }
}

/// Remembers the window for next time, if anything about it has changed.
fn save_window(ui: &AppWindow, normal: &Cell<slint::LogicalSize>) {
    note_normal_size(ui, normal);
    let window = ui.window();
    let mut s = load_settings();
    let before = (s.win_w, s.win_h, s.win_x, s.win_y, s.mini);
    s.win_w = Some(normal.get().width);
    s.win_h = Some(normal.get().height);
    // Where a maximized or minimized window is says nothing about its usual place.
    if !window.is_maximized() && !window.is_minimized() {
        let position = window.position();
        s.win_x = Some(position.x);
        s.win_y = Some(position.y);
    }
    s.mini = Some(ui.get_mini());
    if before != (s.win_w, s.win_h, s.win_x, s.win_y, s.mini) {
        write_settings(&s);
    }
}

/// Moves the window so that all of it, at its coming size, is on the screen it
/// is on. Leaves room for a taskbar at the bottom.
fn keep_on_screen(ui: &AppWindow, coming: slint::LogicalSize) {
    let size = coming.to_physical(ui.window().scale_factor());
    ui.window().with_winit_window(|w| {
        let Some(screen) = w.current_monitor().or_else(|| w.primary_monitor()) else { return };
        let Ok(at) = w.outer_position() else { return };
        let (from, room) = (screen.position(), screen.size());
        let fit = |at: i32, size: u32, from: i32, room: u32| at.min(from + room as i32 - size as i32).max(from);
        let x = fit(at.x, size.width, from.x, room.width);
        let y = fit(at.y, size.height, from.y, room.height.saturating_sub((48.0 * w.scale_factor()) as u32));
        if (x, y) != (at.x, at.y) {
            w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
    });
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
/// `missing` tells of the videos of a playlist that couldn't be had.
fn done_text(req: &Request, height: Option<&str>, files: &[PathBuf], note: Option<String>, missing: Option<String>) -> String {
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
    parts.extend(missing);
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
    /// Taken in place of a Premium version that couldn't be had: with it, the
    /// wish for Premium is settled as well.
    #[serde(default)]
    instead_of_premium: bool,
    playlist: bool,
    /// Browser whose saved login this attempt uses, if any.
    #[serde(skip)]
    browser: Option<String>,
    /// If the site demands a login, retry with the browser logins on this computer.
    auto_sign_in: bool,
}

/// What is known of a link. `tries` is how often looking at it failed.
enum Seen {
    /// Being looked at.
    Pending { tries: u32 },
    Known { look: Look, at: Instant, tries: u32 },
}

impl Seen {
    /// How long after a failed look the next one is worth it: soon at first, as
    /// the computer may just have woken up, then less and less often.
    fn wait(tries: u32) -> Duration {
        Duration::from_secs(if tries == 0 { 20 } else { 90 << tries.min(7) })
    }

    /// What was found, unless it is time to look again.
    fn known(&self) -> Option<&Look> {
        match self {
            Seen::Known { look, at, tries } if look.settled || at.elapsed() < Seen::wait(*tries) => Some(look),
            _ => None,
        }
    }
}

/// Who may download now: the jobs waiting get their turn in the order they were
/// started, which is the order of their ids.
struct Turns {
    free: usize,
    waiting: BTreeSet<i32>,
}

/// State shared between the window and the download threads.
struct Shared {
    setup_done: (Mutex<bool>, Condvar),
    turns: (Mutex<Turns>, Condvar),
    max_parallel: usize,
    /// The app is closing: everything still going stops, and nothing new starts.
    quitting: AtomicBool,
    /// Jobs running or waiting, so that they aren't lost when the app closes
    /// and the same download isn't started twice.
    active: Mutex<HashMap<i32, Request>>,
    /// Under which names (see `request_key`) each job was put in `taken`.
    keys: Mutex<HashMap<i32, Vec<String>>>,
    /// Set and signalled to have the upkeep of yt-dlp done now (see `start_setup`).
    upkeep: (Mutex<bool>, Condvar),
    cancelled: Mutex<HashSet<i32>>,
    running: Mutex<HashMap<i32, u32>>, // job id -> process id
    files: Mutex<HashMap<i32, Vec<PathBuf>>>, // job id -> files it saved
    /// Premium downloads that were stopped because no signed-in Premium account
    /// was found. Value: the request, why (see PremiumBlock), and browsers checked.
    premium_blocked: Mutex<HashMap<i32, (Request, PremiumBlock, Vec<String>)>>,
    /// Extra words for the "Done" line, e.g. which quality was actually obtained.
    notes: Mutex<HashMap<i32, String>>,
    /// The same for a playlist of which some videos couldn't be downloaded.
    missing: Mutex<HashMap<i32, String>>,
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
    /// What is known of the links looked at so far, by `page_id`.
    looks: Mutex<HashMap<String, Seen>>,
    /// Of several links on the clipboard: which are to sites with videos.
    sites: Mutex<HashMap<String, bool>>,
    /// yt-dlp is being asked about a link. One question at a time.
    asking: AtomicBool,
    /// Every link on the clipboard when it was last looked at.
    clip_links: Mutex<Vec<String>>,
    /// Those of them that are new, which the Download button is offering.
    clip_urls: Mutex<Vec<String>>,
    /// Kept up to date by the browser check, which pauses while this is set.
    minimized: AtomicBool,
    /// Failed and cancelled downloads, kept so they can be tried again.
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
    /// Lets the buttons offer again what a job was started for.
    fn offer_again(&self, id: i32) {
        let keys = self.keys.lock().unwrap().remove(&id).unwrap_or_default();
        let mut taken = self.taken.lock().unwrap();
        for key in keys {
            taken.remove(&key);
        }
    }

    fn is_cancelled(&self, id: i32) -> bool {
        self.quitting.load(Ordering::SeqCst) || self.cancelled.lock().unwrap().contains(&id)
    }

    /// Whether the very same download is already running or waiting.
    fn is_active(&self, req: &Request) -> bool {
        let key = request_key(&req.url, req);
        self.active.lock().unwrap().values().any(|r| r.playlist == req.playlist && request_key(&r.url, r) == key)
    }

    /// Takes a job out of the queue, whether or not it got its turn.
    fn leave_queue(&self, id: i32) {
        let (lock, cv) = &self.turns;
        if lock.lock().unwrap().waiting.remove(&id) {
            cv.notify_all();
        }
    }

    fn setup_finished(&self) -> bool {
        *self.setup_done.0.lock().unwrap()
    }

    fn ask_for_upkeep(&self) {
        let (lock, cv) = &self.upkeep;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
}

/// A turn to download, given back when it goes out of scope.
struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let (lock, cv) = &self.0.turns;
        lock.lock().unwrap().free += 1;
        cv.notify_all();
    }
}

/// Stops programs together with everything they started. On Windows this waits
/// until they are gone, which takes a moment: not for the window's thread.
fn kill_trees(pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    #[cfg(unix)]
    for &pid in pids {
        // The child leads its own process group, so this also stops ffmpeg.
        unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(win::system_program("taskkill.exe"));
        for pid in pids {
            cmd.args(["/PID", &pid.to_string()]);
        }
        let _ = cmd
            .args(["/T", "/F"])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Starts a program without a window, and such that it can be stopped together
/// with whatever it starts itself.
fn spawn_quietly(cmd: &mut Command) -> std::io::Result<std::process::Child> {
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
    cmd.stdin(Stdio::null()).spawn()
}

/// Opens a file, folder or web page with whatever the system uses for it. On a
/// thread of its own: starting another program can take a while.
fn open_elsewhere(target: impl Into<std::ffi::OsString>) {
    let target = target.into();
    std::thread::spawn(move || {
        if let Err(e) = open::that_detached(&target) {
            log_line(&format!("Couldn't open {}: {e}", target.to_string_lossy()));
        }
    });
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
    let urls = extract_typed_urls(text);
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
    static YOUTUBE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^https://i\d*\.ytimg\.com/vi(?:_webp)?/([\w-]{6,20})/").unwrap());
    match YOUTUBE.captures(url) {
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
        let fetched = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let small = look::fetch_picture(&url)?;
            let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, 82).encode_image(&small)?;
            Ok(())
        })();
        if let Err(e) = fetched {
            log_line(&format!("Couldn't fetch the picture for a download: {e}"));
            let _ = std::fs::remove_file(&path);
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let mut shown = false;
            if let Ok(image) = slint::Image::load_from_path(&path) {
                with_jobs(&ui, |jobs| {
                    // (the row may have been removed in the meantime)
                    if let Some((row, mut job)) = job_row(jobs, id) {
                        job.thumb = image;
                        job.has_thumb = true;
                        jobs.set_row_data(row, job);
                        shown = true;
                    }
                });
            }
            if shown {
                shared.thumbs.lock().unwrap().insert(id, path);
                save_soon(&ui, &shared);
            } else {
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
    #[serde(default)]
    cancelled: bool,
}

const HISTORY_LIMIT: usize = 200;

fn history_path() -> PathBuf {
    tools::app_dir().join("history.json")
}

thread_local! {
    static SAVE_TIMER: slint::Timer = slint::Timer::default();
}

/// Writes the list to disk in a moment, so that a burst of changes (twenty
/// links started at once, say) is written once.
fn save_soon(ui: &AppWindow, shared: &Arc<Shared>) {
    SAVE_TIMER.with(|timer| {
        if timer.running() {
            return;
        }
        let (weak, shared) = (ui.as_weak(), shared.clone());
        timer.start(slint::TimerMode::SingleShot, Duration::from_millis(400), move || {
            if let Some(ui) = weak.upgrade() {
                save_history(&ui, &shared);
            }
        });
    });
}

/// Writes the list to disk, so it is there next time. Downloads still running
/// or waiting are written as stopped: if they are still in this state when the
/// file is read, the app was closed before they were done.
fn save_history(ui: &AppWindow, shared: &Shared) {
    let files = shared.files.lock().unwrap();
    let thumbs = shared.thumbs.lock().unwrap();
    let failed = shared.failed_requests.lock().unwrap();
    let active = shared.active.lock().unwrap();
    let mut entries: Vec<HistoryEntry> = Vec::new();
    with_jobs(ui, |jobs| {
        entries = jobs
            .iter()
            .take(HISTORY_LIMIT)
            .map(|j| HistoryEntry {
                title: j.title.to_string(),
                status: if j.active { "Stopped when the app closed".into() } else { j.status.to_string() },
                failed: j.failed || j.active,
                files: files.get(&j.id).cloned().unwrap_or_default(),
                thumb: thumbs.get(&j.id).cloned(),
                detail: j.detail.to_string(),
                retry: if j.active { active.get(&j.id) } else { failed.get(&j.id) }.cloned(),
                cancelled: j.cancelled,
            })
            .collect();
    });
    if let Ok(json) = serde_json::to_string(&entries) {
        if let Err(e) = store::write(&history_path(), json.as_bytes()) {
            log_line(&format!("Couldn't save the downloads list: {e}"));
        }
    }
}

/// Puts the remembered downloads back in the list. Returns the highest id used.
fn load_history(ui: &AppWindow, shared: &Shared) -> i32 {
    let entries: Vec<HistoryEntry> = match std::fs::read(history_path()) {
        Err(_) => Vec::new(),
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(entries) => entries,
            Err(e) => {
                // Unreadable: put it aside instead of writing over it, and
                // leave the pictures alone.
                log_line(&format!("The downloads list couldn't be read: {e}"));
                let _ = std::fs::rename(history_path(), tools::app_dir().join("history.bad.json"));
                return 0;
            }
        },
    };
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
                progress: if entry.failed || entry.cancelled { 0.0 } else { 1.0 },
                active: false,
                failed: entry.failed,
                cancelled: entry.cancelled,
                has_file: !entry.files.is_empty(),
                has_thumb: image.is_some(),
                thumb: image.unwrap_or_default(),
                can_retry: entry.retry.is_some(),
                detail: entry.detail.into(),
            });
            shared.files.lock().unwrap().insert(id, entry.files);
            if let Some(req) = entry.retry {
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

/// Runs yt-dlp for a question about a link and gives what it prints, or as an
/// error what it complains about. None if it doesn't get to an answer within a
/// quarter of a minute.
fn ask_ytdlp(shared: &Shared, args: &[&str]) -> Option<Result<String, String>> {
    /// Its place among the running programs, where jobs are numbered from 1.
    const QUESTION: i32 = -1;
    let mut cmd = Command::new(tools::ytdlp_path()?);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn_quietly(&mut cmd).ok()?;
    shared.running.lock().unwrap().insert(QUESTION, child.id());
    // (read all along: with nobody reading, a long answer would get stuck)
    fn read(mut from: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = from.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        })
    }
    let answer = child.stdout.take().map(read);
    let complaint = child.stderr.take().map(read);
    let mut ok = None;
    for _ in 0..150 {
        match child.try_wait() {
            Ok(Some(status)) => {
                ok = Some(status.success());
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    if ok.is_none() {
        kill_trees(&[child.id()]);
        let _ = child.wait();
    }
    shared.running.lock().unwrap().remove(&QUESTION);
    let text = |t: Option<std::thread::JoinHandle<String>>| t.and_then(|t| t.join().ok()).unwrap_or_default();
    let (answer, complaint) = (text(answer), text(complaint));
    ok.map(|ok| if ok { Ok(answer) } else { Err(complaint) })
}

/// What yt-dlp finds on a page, without downloading anything.
fn look_with_ytdlp(shared: &Shared, url: &str) -> Look {
    let args = ["--no-warnings", "--encoding", "utf-8", "--simulate", "--flat-playlist", "--playlist-items", "1"];
    match ask_ytdlp(shared, &[&args[..], &["--print", look::DESCRIBE, url]].concat()) {
        Some(Ok(answer)) => look::from_ytdlp(&answer).unwrap_or(Look { settled: true, ..Look::default() }),
        // There is one, but only for those who are signed in: the download will
        // bring that up.
        Some(Err(e)) if error_needs_sign_in(&e) => Look { video: true, settled: true, ..Look::default() },
        Some(Err(e)) => Look { settled: !error_may_pass(&e), ..Look::default() },
        None => Look::default(),
    }
}

/// Whether an error says nothing about the link: the connection was away, or the
/// site had enough of questions.
fn error_may_pass(message: &str) -> bool {
    let plain = friendly_error(message);
    ["No connection", "The connection", "The site"].iter().any(|start| plain.starts_with(start))
}

/// Which of these links are to sites yt-dlp knows as ones with videos. It can
/// tell from the address: the links aren't opened.
fn on_known_sites(shared: &Shared, urls: &[String]) -> Option<HashSet<String>> {
    let mut args = vec!["--ignore-config", "--list-extractors"];
    args.extend(urls.iter().map(String::as_str));
    ask_ytdlp(shared, &args)?.ok().map(|out| links_to_video_sites(&out))
}

/// Reads yt-dlp's list of all sites, in which the links that go with one are
/// written under it, indented.
fn links_to_video_sites(list: &str) -> HashSet<String> {
    /// Known to yt-dlp, but people copy links to them for other reasons. (Of
    /// YouTube, everything there is to download was recognised before; what is
    /// left are lists like "youtube:search_url".)
    const NOT_FOR_VIDEOS: [&str; 5] = ["generic", "Dropbox", "GoogleDrive", "AmazonStore", "youtube"];
    let mut found = HashSet::new();
    let mut counts = false;
    for line in list.lines() {
        if line.starts_with("  ") {
            if counts {
                found.insert(line.trim().to_string());
            }
        } else {
            let site = line.trim();
            counts = !site.ends_with("(CURRENTLY BROKEN)")
                && !NOT_FOR_VIDEOS.iter().any(|n| site == *n || site.starts_with(&format!("{n}:")));
        }
    }
    found
}

/// Looks at a link on a thread of its own and has the buttons follow, unless
/// what is behind it is known, it is being looked at, or it isn't the moment.
/// Whoever asks will ask again then.
fn look_aside(
    weak: &Weak<AppWindow>,
    shared: &Arc<Shared>,
    name: String,
    with_ytdlp: bool,
    look: impl FnOnce(&Shared) -> Look + Send + 'static,
) {
    {
        let mut looks = shared.looks.lock().unwrap();
        let tries = match looks.get(&name) {
            Some(Seen::Pending { .. }) => return,
            Some(seen) if seen.known().is_some() => return,
            Some(Seen::Known { tries, .. }) => tries + 1,
            None => 0,
        };
        if with_ytdlp && (!shared.setup_finished() || shared.asking.swap(true, Ordering::SeqCst)) {
            return;
        }
        if looks.len() > 100 {
            looks.retain(|_, l| matches!(l, Seen::Pending { .. }));
        }
        looks.insert(name.clone(), Seen::Pending { tries });
    }
    let (weak, shared) = (weak.clone(), shared.clone());
    std::thread::spawn(move || {
        let look = look(&shared);
        let again = {
            let mut looks = shared.looks.lock().unwrap();
            let tries = if let Some(Seen::Pending { tries }) = looks.get(&name) { *tries } else { 0 };
            let again = (!look.settled).then(|| Seen::wait(tries) + Duration::from_secs(1));
            looks.insert(name, Seen::Known { look, at: Instant::now(), tries });
            again
        };
        if with_ytdlp {
            shared.asking.store(false, Ordering::SeqCst);
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            refresh_offer(&ui, &shared);
            // The next look has to be asked for: on Windows nobody does while the
            // clipboard stays as it is.
            if let Some(wait) = again {
                let weak = ui.as_weak();
                slint::Timer::single_shot(wait, move || {
                    if let Some(ui) = weak.upgrade() {
                        refresh_offer(&ui, &shared);
                    }
                });
            }
        });
    });
}

/// Whether there is a video behind a link, so that a button may light up for it.
/// None while that is being found out: the address alone doesn't always settle
/// it. Either way what is behind the link is looked up, for `show_preview`; once
/// for each link. A copied link can be anything, a private one for instance, so
/// it is only opened if it is to a site known for videos.
fn has_video(weak: &Weak<AppWindow>, shared: &Arc<Shared>, url: &str, copied: bool) -> Option<bool> {
    if browser::is_media_file(url) || (copied && url_is_youtube_channel(url)) {
        return Some(true);
    }
    let name = page_id(url);
    let known = shared.looks.lock().unwrap().get(&name).and_then(Seen::known).map(|look| look.video);
    let youtube_id = name.strip_prefix("youtube:").map(String::from);
    let link = url.to_string();
    if youtube_id.is_some() || (is_youtube(url) && !url_is_youtube_channel(url) && url_is_playlist_only(url)) {
        if known.is_none() {
            look_aside(weak, shared, name, false, move |_| look::at_youtube(youtube_id.as_deref(), &link));
        }
        return Some(known.unwrap_or(true));
    }
    let likely = browser::is_grab_target(url);
    if !likely && !copied {
        return Some(false);
    }
    if known.is_none() {
        look_aside(weak, shared, name, true, move |shared| {
            if likely {
                return look_with_ytdlp(shared, &link);
            }
            match on_known_sites(shared, std::slice::from_ref(&link)) {
                Some(known) if known.contains(&link) => look_with_ytdlp(shared, &link),
                answer => Look { settled: answer.is_some(), ..Look::default() },
            }
        });
    }
    known
}

/// Those of several copied links that are to sites with videos, and whether that
/// is known of all of them. A whole list isn't opened link by link: what the
/// addresses say has to do.
fn with_videos(weak: &Weak<AppWindow>, shared: &Arc<Shared>, urls: Vec<String>) -> (Vec<String>, bool) {
    /// (a command can only be so long: on Windows 32,000 characters)
    const AT_ONCE: usize = 20_000;
    let mut open: Vec<String> = Vec::new();
    let found: Vec<String> = {
        let sites = shared.sites.lock().unwrap();
        urls.into_iter()
            .filter(|url| {
                if browser::surely_video(url) || browser::is_grab_target(url) || url_is_youtube_channel(url) {
                    return true;
                }
                let known = sites.get(url).copied();
                if known.is_none() {
                    open.push(url.clone());
                }
                known.unwrap_or(false)
            })
            .collect()
    };
    if open.is_empty() {
        return (found, true);
    }
    if shared.setup_finished() && !shared.asking.swap(true, Ordering::SeqCst) {
        let mut length = 0;
        let fit = open.iter().take_while(|url| (length += url.len() + 3, length < AT_ONCE).1).count();
        open.truncate(fit.max(1));
        let (weak, shared) = (weak.clone(), shared.clone());
        std::thread::spawn(move || {
            let known = on_known_sites(&shared, &open).unwrap_or_default();
            // (kept until something else is copied)
            shared.sites.lock().unwrap().extend(open.into_iter().map(|url| (url.clone(), known.contains(&url))));
            shared.asking.store(false, Ordering::SeqCst);
            let _ = weak.upgrade_in_event_loop(move |ui| refresh_offer(&ui, &shared));
        });
    }
    (found, false)
}

/// In mini mode there is only one button. Where Grab from browser works it is
/// that one, and what was copied doesn't matter.
fn only_grab_shows(ui: &AppWindow) -> bool {
    ui.get_mini() && ui.get_grab_supported()
}

/// Shows what the button that is lit would download: the title, whose it is and a
/// picture, for the copied link or else for the page in the browser. While the
/// title isn't known it is the address, so that the space for it opens and
/// closes together with the light and nothing jumps in between.
fn show_preview(ui: &AppWindow, shared: &Shared) {
    thread_local! {
        static SHOWN: RefCell<String> = const { RefCell::new(String::new()) };
    }
    let copied = shared.clip_urls.lock().unwrap().clone();
    let (url, whose) = match copied.as_slice() {
        [url] if !only_grab_shows(ui) => (Some(url.clone()), "Copied link"),
        _ => (shared.browser_url.lock().unwrap().clone().filter(|_| ui.get_grab_ready()), "In your browser"),
    };
    let Some(url) = url else {
        if !SHOWN.take().is_empty() {
            ui.set_preview_shown(false);
        }
        return;
    };
    let look = if browser::is_media_file(&url) {
        Some(look::at_file(&url))
    } else {
        let looks = shared.looks.lock().unwrap();
        looks.get(&page_id(&url)).and_then(Seen::known).filter(|look| !look.title.is_empty()).cloned()
    };
    // Only touched when something else is to be shown: this is asked often.
    let now = format!("{whose} {} {url}", look.is_some());
    if SHOWN.with_borrow(|shown| *shown == now) {
        return;
    }
    SHOWN.set(now);
    let look = look.unwrap_or_else(|| Look { title: look::short_address(&url), ..Look::default() });
    ui.set_preview_title(look.title.into());
    ui.set_preview_detail(if look.detail.is_empty() { whose.into() } else { format!("{} · {whose}", look.detail).into() });
    ui.set_preview_has_picture(look.picture.is_some());
    ui.set_preview_picture(look.picture.map(slint::Image::from_rgb8).unwrap_or_default());
    ui.set_preview_shown(true);
}

/// Works out what the Download button offers from the clipboard, and with it
/// whether Grab lights up. A link already downloaded at the current quality
/// isn't offered again just because it is still on the clipboard.
fn refresh_offer(ui: &AppWindow, shared: &Arc<Shared>) {
    let probe = current_choice(ui);
    let fresh: Vec<String> = {
        let taken = shared.taken.lock().unwrap();
        let links = shared.clip_links.lock().unwrap();
        links.iter().filter(|u| !taken.contains(&request_key(u, &probe))).cloned().collect()
    };
    let (weak, some) = (ui.as_weak(), !fresh.is_empty());
    let (fresh, settled) = match fresh.as_slice() {
        [url] => {
            let video = has_video(&weak, shared, url, true);
            (if video == Some(true) { fresh } else { Vec::new() }, video.is_some())
        }
        _ => with_videos(&weak, shared, fresh),
    };
    // (then the button can say why it is grey)
    ui.set_clipboard_other(some && fresh.is_empty());
    ui.set_clipboard_checking(!settled);
    let label = clipboard_label(&fresh, ui.get_grab_supported());
    *shared.clip_urls.lock().unwrap() = fresh;
    if ui.get_clipboard_label() != label.as_str() {
        ui.set_clipboard_label(label.into());
    }
    refresh_grab_light(ui, shared);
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
            let id = page_id(&p);
            !taken.contains(&request_key(&p, &current_choice(ui)))
                && (only_grab_shows(ui) || !copied.iter().any(|c| page_id(c) == id))
        })
        .unwrap_or(false);
    drop((copied, taken));
    if ui.get_grab_ready() != ready {
        ui.set_grab_ready(ready);
    }
    show_preview(ui, shared);
}

/// Drops everything kept about jobs whose rows are gone, and deletes what the
/// unfinished ones among them had so far.
fn forget_jobs(shared: &Arc<Shared>, ids: Vec<i32>) {
    let mut unfinished: Vec<Request> = Vec::new();
    for &id in &ids {
        shared.files.lock().unwrap().remove(&id);
        unfinished.extend(shared.failed_requests.lock().unwrap().remove(&id));
        shared.keys.lock().unwrap().remove(&id);
        drop_thumbnail(shared, id);
    }
    let shared = shared.clone();
    // Deleting can take a while, on a network drive for instance.
    std::thread::spawn(move || unfinished.iter().for_each(|req| close_workshop(&shared, req)));
}

/// Forgets a row's picture, in memory and on disk.
fn drop_thumbnail(shared: &Shared, id: i32) {
    if let Some(path) = shared.thumbs.lock().unwrap().remove(&id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Folder inside the save folder for downloads that aren't complete.
const UNFINISHED: &str = ".ytd";

/// Where a download is put together: a folder of its own, from which yt-dlp
/// moves each file to its place only when it is complete. So whatever lies in
/// the save folder itself is finished, and whatever lies here may be deleted.
/// The same request always gets the same folder, and goes on where it stopped.
fn workshop(req: &Request) -> PathBuf {
    let name = format!("{}|{}", request_key(&req.url, req), req.playlist);
    // (short, as Windows allows only so many characters for a whole path)
    Path::new(&req.out_dir).join(UNFINISHED).join(format!("{:08x}", short_hash(&name) >> 32))
}

/// Gets a download's folder ready.
fn open_workshop(req: &Request) -> std::io::Result<()> {
    let own = workshop(req);
    std::fs::create_dir_all(&own)?;
    #[cfg(windows)]
    win::hide_file(own.parent().unwrap_or(&own));
    if !req.audio.is_empty() {
        drop_half_converted(&own);
    }
    Ok(())
}

/// Broken off while turning a download into an MP3, say, there are two files of
/// the same name: the download, and after it the half-done MP3, which yt-dlp
/// would take for a finished one. Keeps only the older of them.
fn drop_half_converted(dir: &Path) {
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match entry.metadata() {
            Ok(m) if m.is_dir() => drop_half_converted(&path), // (a playlist's folder)
            Ok(m) if !matches!(path.extension().and_then(|e| e.to_str()), Some("part" | "ytdl")) => {
                files.push((path, m.modified().unwrap_or(std::time::UNIX_EPOCH)))
            }
            _ => {}
        }
    }
    files.sort_by_key(|f| f.1);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (path, _) in files {
        if !seen.insert(path.with_extension("")) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Deletes a download's folder with everything unfinished in it, unless another
/// row still has a use for it.
fn close_workshop(shared: &Shared, req: &Request) {
    let own = workshop(req);
    let wanted = |rows: &Mutex<HashMap<i32, Request>>| rows.lock().unwrap().values().any(|r| workshop(r) == own);
    if wanted(&shared.active) || wanted(&shared.failed_requests) {
        return;
    }
    if own.exists() {
        if let Err(e) = std::fs::remove_dir_all(&own) {
            log_line(&format!("Couldn't delete the unfinished files in {}: {e}", own.display()));
        }
    }
    // (goes only when it is empty)
    let _ = own.parent().map(std::fs::remove_dir);
}

/// Deletes folders of unfinished downloads that no row knows about any more. Not
/// recent ones: the save folder may be shared with another computer.
fn sweep_workshops(shared: &Shared, save_dir: &str) {
    const OLD: Duration = Duration::from_secs(14 * 24 * 3600);
    let wanted: HashSet<PathBuf> = shared.failed_requests.lock().unwrap().values().map(workshop).collect();
    let all = Path::new(save_dir).join(UNFINISHED);
    for entry in std::fs::read_dir(&all).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > OLD);
        if old && !wanted.contains(&entry.path()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let _ = std::fs::remove_dir(&all);
}

/// Opens the folder holding `file` with the file selected where the system can do that.
fn show_in_folder(file: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new(win::system_program("explorer.exe")).raw_arg(format!("/select,\"{}\"", file.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg("-R").arg(file).spawn();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(dir) = file.parent() {
            open_elsewhere(dir);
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
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s<>"']+"#).unwrap());
    let mut seen: HashSet<&str> = HashSet::new();
    LINK.find_iter(text)
        // Punctuation right after a link belongs to the sentence, not the link.
        .map(|m| m.as_str().trim_end_matches([',', '.', ';', ')', ']']))
        .filter(|url| seen.insert(url))
        .map(String::from)
        .collect()
}

/// The same for the link box, where a single address may also be typed the short
/// way: "youtu.be/abc". (Not on the clipboard, which holds all sorts of text.)
fn extract_typed_urls(text: &str) -> Vec<String> {
    static BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:[\w-]+\.)+[a-z]{2,}/\S+$").unwrap());
    let urls = extract_urls(text);
    if urls.is_empty() && BARE.is_match(text.trim()) {
        return extract_urls(&format!("https://{}", text.trim()));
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
    if store::stopped() {
        return;
    }
    if let Some(f) = file.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

thread_local! {
    /// What the status bar says when there is nothing else to say: usually
    /// nothing, but a lasting problem stays there. Window's thread only.
    static STANDING: RefCell<(String, bool)> = const { RefCell::new((String::new(), true)) };
}

/// Back to the standing message, or to an empty status bar.
fn clear_status(ui: &AppWindow) {
    STANDING.with_borrow(|(text, ok)| {
        ui.set_status(text.as_str().into());
        ui.set_status_ok(*ok);
    });
}

/// Sets the message the status bar keeps coming back to (empty for none).
fn set_standing_status(weak: &Weak<AppWindow>, text: impl Into<String>, ok: bool) {
    let text = text.into();
    let _ = weak.upgrade_in_event_loop(move |ui| {
        STANDING.set((text, ok));
        clear_status(&ui);
    });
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
                clear_status(&ui);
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

/// The row a job is in, and what it says.
fn job_row(jobs: &VecModel<Job>, id: i32) -> Option<(usize, Job)> {
    jobs.iter().enumerate().find(|(_, j)| j.id == id)
}

fn remove_row(ui: &AppWindow, id: i32) {
    with_jobs(ui, |jobs| {
        if let Some((row, _)) = job_row(jobs, id) {
            jobs.remove(row);
        }
    });
}

fn update_job(weak: &Weak<AppWindow>, id: i32, f: impl FnOnce(&mut Job) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        with_jobs(&ui, |jobs| {
            if let Some((row, mut job)) = job_row(jobs, id) {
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
    let (mut done, mut failed) = (0, 0);
    with_jobs(ui, |jobs| {
        for job in jobs.iter() {
            match () {
                _ if job.active => active.push(job),
                _ if job.failed => failed += 1,
                _ if !job.cancelled => done += 1,
                _ => {}
            }
        }
    });
    let (text, progress) = match active.len() {
        0 if done + failed == 0 => ("Ready".to_string(), 0.0),
        0 if done == 0 => (format!("{failed} failed"), 1.0),
        0 if failed > 0 => (format!("{done} done · {failed} failed"), 1.0),
        0 => (format!("{done} done"), 1.0),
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
    ui.set_mini_busy(!active.is_empty());
    ui.set_mini_failed(active.is_empty() && failed > 0);
    ui.set_mini_status(text.into());
    ui.set_mini_progress(progress);
}

/// Part of the file name that tells qualities apart, so downloading the same
/// video again at another quality makes a new file instead of being skipped as
/// "already downloaded". Video gets its real resolution (" 1080p"), filled in by
/// yt-dlp (see SHORT_SIDE) and left out when the site doesn't report one; MP3
/// gets its bitrate.
fn quality_suffix(req: &Request) -> String {
    match req.audio.as_str() {
        "" if req.premium_name => "%(short_side,height& {}p|)s premium".to_string(),
        "" => "%(short_side,height& {}p|)s".to_string(),
        "mp3" if !req.audio_quality.is_empty() => format!(" {}", req.audio_quality.to_lowercase()),
        // Usually nothing: the ending tells them apart. See `made_from_video`.
        "best" => "%(from_video& best audio|)s".to_string(),
        _ => "%(from_video& audio|)s".to_string(),
    }
}

const PREMIUM_SORT: &str = "res,fps,source";

/// Sets the field `from_video` when audio isn't there by itself and has to be
/// taken out of a video. On a site that doesn't tell resolutions, that video has
/// the name of one saved earlier, which would be used for it and deleted after:
/// such audio gets a name of its own. (For M4A, only audio that is M4A already
/// needs nothing done to it.)
fn made_from_video(audio: &str) -> String {
    let as_it_is = if audio == "best" { "none/" } else { "none/m4a$" };
    format!("video:%(vcodec)s/%(ext)s:^(?!{as_it_is})(?P<from_video>.+)$")
}

/// Resolutions are named after a picture's shorter side: a vertical 1080x1920 is
/// 1080p too. For those this sets the field `short_side`, before the file is
/// named; for all others the height is what is wanted already.
const SHORT_SIDE: &str = r"video:%(aspect_ratio)s/%(width)s:^0\.\d+/(?P<short_side>\d+)$";

/// Sets the field `plain_link` for links yt-dlp has no knowledge of its own of: a
/// direct link to a file, or a page with a player in it. All it can call such a
/// video by is the end of the link, and "index.mp4" is the end of many: those
/// names get a mark of the link. With several videos on one page, `plain_number`
/// is which one it is.
const PLAIN_LINK: &str = r"video:%(extractor_key)s:^(?P<plain_link>Generic|HTML5MediaEmbed)$";
const PLAIN_NUMBER: &str =
    r"video:%(extractor_key)s/%(playlist_index)s:^(?:Generic|HTML5MediaEmbed)/(?P<plain_number>\d+)$";

/// A short name for a text, the same in every version of the app (FNV-1a).
fn short_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn is_youtube(url: &str) -> bool {
    let l = url.to_lowercase();
    let host = l.split_once("://").map(|p| p.1).unwrap_or(&l).split(['/', '?', ':']).next().unwrap_or("");
    host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com")
}

/// What yt-dlp needs to be told to use a browser's login.
fn login_args(browser: &str) -> Vec<String> {
    let mut args = vec!["--cookies-from-browser".to_string(), browser.to_string()];
    if let Some(deno) = tools::deno_path() {
        args.push("--js-runtimes".into());
        args.push(format!("deno:{}", deno.display()));
    }
    args
}

/// Gets ready for using a login. Signed in, YouTube asks more of yt-dlp than
/// otherwise, for which it needs a helper program: that is fetched here, the
/// first time only. Err holds what to tell the user.
fn prepare_login(weak: &Weak<AppWindow>, shared: &Shared, id: i32, url: &str) -> Result<(), Outcome> {
    if !is_youtube(url) || tools::deno_path().is_some() {
        return Ok(());
    }
    let (done, wait) = std::sync::mpsc::channel();
    // (goes on by itself if this download is cancelled: the next one needs it too)
    std::thread::spawn(move || {
        let _ = done.send(tools::ensure_deno(&|line| log_line(&line)).map_err(|e| e.to_string()));
    });
    loop {
        match wait.recv_timeout(Duration::from_millis(300)) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => {
                log_line(&format!("The sign-in helper couldn't be fetched: {e}"));
                return Err(Outcome::Failed(
                    "The helper for signing in couldn't be downloaded: check your internet connection, then retry".into(),
                ));
            }
            Err(_) if shared.is_cancelled(id) => return Err(Outcome::Cancelled),
            Err(_) => {
                let progress = *tools::DOWNLOAD_PROGRESS.lock().unwrap();
                let text = match progress {
                    Some((_, done, Some(total))) if total > 0 => {
                        format!("Getting ready to sign in (once): {} of {} MB", done / 1_048_576, total / 1_048_576)
                    }
                    _ => "Getting ready to sign in (once)…".to_string(),
                };
                update_job(weak, id, move |j| j.status = text.into());
            }
        }
    }
}

/// Asks yt-dlp which version it would pick for this video with the given browser
/// login, without downloading, and whether that is a Premium-only one.
fn premium_offered(shared: &Shared, id: i32, req: &Request, browser: &str) -> bool {
    let Some(ytdlp) = tools::ytdlp_path() else { return false };
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--encoding", "utf-8", "--no-playlist", "--skip-download", "-f", "bestvideo*+bestaudio/best"])
        .args(["-S", PREMIUM_SORT, "--print", "%(format_note)s"])
        .args(login_args(browser))
        .arg(&req.url)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = spawn_quietly(&mut cmd) else { return false };
    shared.running.lock().unwrap().insert(id, child.id());
    if shared.is_cancelled(id) {
        kill_trees(&[child.id()]);
    }
    let mut out = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    shared.running.lock().unwrap().remove(&id);
    ok && String::from_utf8_lossy(&out).contains("Premium")
}

/// How files are named, inside the save folder. A playlist gets a folder, which
/// must have a name whatever the site tells: without one the template would
/// begin with a slash, and that means the root of the disk.
fn name_template(playlist: bool, [folder, title, id]: [&str; 3], suffix: &str, url: &str) -> String {
    let mark = short_hash(&page_id(url)) >> 48;
    let name = format!("%(title).{title} [%(id).{id}%(plain_link& {mark:04x}|)s%(plain_number&-{{}}|)s]{suffix}.%(ext)s");
    if playlist {
        format!("%(playlist_title,playlist_id|Playlist).{folder}/%(playlist_index)03d - {name}")
    } else {
        name
    }
}

/// How long a playlist's folder and a title may be, for a save folder of this
/// length: Windows allows 259 characters for a whole path unless told otherwise,
/// and yt-dlp fails beyond that. Everywhere else a title may be long anyway.
fn name_lengths(save_folder: usize, playlist: bool) -> (usize, usize) {
    // "\.ytd\0123abcd\", " [the id 1a2b-12]", " 1080p premium", ".f137.mp4.part-Frag123.part"
    const AROUND: usize = 15 + 35 + 14 + 27;
    let room = 259usize.saturating_sub(save_folder + AROUND);
    if !playlist {
        return (0, room.clamp(30, 180));
    }
    let room = room.saturating_sub("\\001 - ".len());
    let folder = (room * 2 / 5).clamp(10, 80);
    (folder, room.saturating_sub(folder).clamp(15, 180))
}

/// A finished file whose name was already taken by another one stays where it was
/// put together. Moves it out under a name of its own, and gives its new place;
/// None if it can't be moved. `reported` is where yt-dlp says it is, and `known`
/// are the files this job saved before.
fn rescue(req: &Request, reported: &Path, known: &[PathBuf]) -> Option<PathBuf> {
    let inside = reported.strip_prefix(&req.out_dir).map(Path::to_path_buf);
    let ours = workshop(req).join(inside.unwrap_or_else(|_| reported.file_name().unwrap_or_default().into()));
    let Ok(size) = ours.metadata().map(|m| m.len()) else { return Some(reported.into()) };
    // The same video taken twice, or again in another try: one is enough.
    if known.iter().any(|k| k == reported) || reported.metadata().is_ok_and(|m| m.len() == size) {
        return Some(reported.into());
    }
    let stem = reported.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = reported.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let free = (2..1000).map(|n| reported.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| !p.exists())?;
    match store::rename_patiently(&ours, &free) {
        Ok(()) => Some(free),
        Err(e) => {
            log_line(&format!("Couldn't move {} into the save folder: {e}", ours.display()));
            None
        }
    }
}

fn build_args(req: &Request, ffmpeg: Option<&PathBuf>) -> Vec<String> {
    let suffix = quality_suffix(req);
    let template = if cfg!(target_os = "linux") {
        // Names have a limit in bytes here, and a Chinese or Japanese character
        // takes three of them.
        name_template(req.playlist, ["150B", "150B", "40B"], &suffix, &req.url)
    } else {
        let (folder, title) = name_lengths(req.out_dir.encode_utf16().count(), req.playlist);
        name_template(req.playlist, [&format!("{folder}s"), &format!("{title}s"), "24s"], &suffix, &req.url)
    };

    let format = if req.audio == "m4a" {
        "bestaudio[ext=m4a]/bestaudio/best".to_string()
    } else if !req.audio.is_empty() {
        "bestaudio/best".to_string()
    } else if ffmpeg.is_none() {
        // Without ffmpeg nothing can be merged, so take a ready-made single file.
        "best".to_string()
    } else {
        "bestvideo*+bestaudio/best".to_string()
    };
    // The wanted resolution goes into the order of preference below, not into
    // the choice of formats: a limit there would compare it with the height,
    // which for a vertical video is the longer side.
    let resolution = if req.height.is_empty() { "res".to_string() } else { format!("res:{}", req.height) };

    let mut args: Vec<String> = [
        "--newline",
        // On Windows, yt-dlp drops every character outside the system code page
        // from piped output unless told to write UTF-8.
        "--encoding",
        "utf-8",
        "--no-restrict-filenames",
        // A finished file is never replaced, whatever else has its name.
        "--no-overwrites",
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
        "before_dl:YTDL_HEIGHT::%(short_side,height|)s",
        // Which files it is made of ("137+140").
        "--print",
        "before_dl:YTDL_FORMATS::%(format_id)s",
        "--parse-metadata",
        SHORT_SIDE,
        "--parse-metadata",
        PLAIN_LINK,
        "--parse-metadata",
        PLAIN_NUMBER,
        // As a folder's name, ".." would mean the folder above the save folder.
        "--replace-in-metadata",
        "playlist_title",
        r"^\.*$",
        "Playlist",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    if !req.audio.is_empty() {
        args.push("--parse-metadata".into());
        args.push(made_from_video(&req.audio));
    }
    args.push("-f".into());
    args.push(format);
    args.push("-o".into());
    args.push(template);
    args.push("-P".into());
    args.push(format!("home:{}", req.out_dir));
    args.push("-P".into());
    args.push(format!("temp:{}", workshop(req).display()));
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
            args.push("-S".into());
            args.push(format!("{resolution},vcodec:h264,acodec:aac"));
            args.extend(["--merge-output-format", "mp4"].map(String::from));
        }
        _ => {
            args.push("-S".into());
            args.push(resolution);
        }
    }
    match &req.browser {
        // With a login, what yt-dlp warns about is worth having in the log.
        Some(b) => args.extend(login_args(b)),
        None => args.push("--no-warnings".into()),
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
    /// A playlist of which some videos were saved and some couldn't be had: how
    /// many, and the last one's error.
    Partly(usize, String),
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
    } else if has(&["more expected", "incompleteread", "remote end closed", "eof occurred"]) {
        "The connection was lost on the way: retry to go on".into()
    } else if has(&["http error 429", "too many requests"]) {
        "The site is limiting downloads right now. Try again later".into()
    } else if has(&["http error 403"]) {
        "The site refused the download. Try again in a minute, the app is checking for a newer yt-dlp".into()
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
        // (some messages repeat a whole link)
        if rest.chars().count() > 120 { rest.chars().take(119).chain(['…']).collect() } else { rest.to_string() }
    }
}

/// The same video has many addresses on YouTube (short links, a time to start
/// at, the playlist it was opened from): this is one name for all of them.
fn page_id(url: &str) -> String {
    static YOUTUBE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^https?://(?:(?:www\.|m\.|music\.)?youtube\.com/(?:watch\?(?:[^#]*&)?v=|shorts/|live/)|youtu\.be/)([\w-]+)",
        )
        .unwrap()
    });
    match YOUTUBE.captures(url) {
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
        instead_of_premium: false,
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
    shared.leave_queue(id);
    if shared.quitting.load(Ordering::SeqCst) {
        return; // the list is being saved with this download as stopped
    }
    shared.running.lock().unwrap().remove(&id);
    shared.cancelled.lock().unwrap().remove(&id);
    let ask_sign_in = shared.needs_sign_in.lock().unwrap().contains_key(&id);
    let ask_premium = shared.premium_blocked.lock().unwrap().contains_key(&id);
    let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
    let height = shared.heights.lock().unwrap().remove(&id);
    let note = shared.notes.lock().unwrap().remove(&id);
    let missing = shared.missing.lock().unwrap().remove(&id);
    let ok = matches!(outcome, Outcome::Done | Outcome::Partly(..));
    let cancelled = matches!(outcome, Outcome::Cancelled);
    let whole = matches!(outcome, Outcome::Done);
    if !ok {
        // Not downloaded after all: let the buttons offer the link again.
        shared.offer_again(id);
    }
    if !whole {
        // (for a playlist, trying again gets the videos that are missing)
        let again = Request { browser: None, premium_name: false, ..req.clone() };
        shared.failed_requests.lock().unwrap().insert(id, again);
    }
    shared.active.lock().unwrap().remove(&id);
    if whole {
        close_workshop(&shared, &req);
    } else if cancelled {
        // (kept after a failure: trying again goes on where it stopped)
        let again = shared.failed_requests.lock().unwrap().remove(&id);
        close_workshop(&shared, &req);
        shared.failed_requests.lock().unwrap().extend(again.map(|r| (id, r)));
    }
    let done = done_text(&req, height.as_deref(), &files, note, missing);
    update_job(&weak, id, move |job| {
        job.active = false;
        job.has_file = !files.is_empty();
        job.can_retry = !whole;
        match outcome {
            Outcome::Done | Outcome::Partly(..) => {
                job.progress = 1.0;
                job.status = done.into();
            }
            Outcome::Cancelled => {
                job.progress = 0.0;
                job.cancelled = true;
                job.status = "Cancelled".into();
            }
            Outcome::Failed(msg) => {
                job.failed = true;
                job.status = friendly_error(&msg).into();
                job.detail = msg.into();
            }
        }
    });
    let _ = weak.upgrade_in_event_loop(move |ui| {
        save_soon(&ui, &shared);
        refresh_offer(&ui, &shared);
        // Out of sight: tell the user through the system instead, with one
        // notice once everything has stopped rather than one per download.
        let hidden = shared.window_hidden.load(Ordering::Relaxed) || ui.window().is_minimized();
        let (mut title, mut active) = (String::new(), 0);
        with_jobs(&ui, |jobs| {
            title = job_row(jobs, id).map(|(_, j)| j.title.to_string()).unwrap_or_default();
            active = jobs.iter().filter(|j| j.active).count();
        });
        {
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
        }
        if ask_sign_in {
            ui.invoke_sign_in_needed(id);
        }
        if ask_premium {
            ui.invoke_premium_unavailable(id);
        }
    });
}

/// Waits until yt-dlp is in place and it is this job's turn. None: cancelled.
fn wait_for_turn<'a>(weak: &Weak<AppWindow>, shared: &'a Shared, id: i32) -> Option<Turn<'a>> {
    {
        let (lock, cv) = &shared.setup_done;
        let mut done = lock.lock().unwrap();
        if !*done {
            update_job(weak, id, |j| j.status = "Waiting for setup to finish…".into());
        }
        while !*done {
            if shared.is_cancelled(id) {
                return None;
            }
            done = cv.wait_timeout(done, Duration::from_millis(300)).unwrap().0;
        }
    }
    let (lock, cv) = &shared.turns;
    let mut turns = lock.lock().unwrap();
    let mut told = false;
    while turns.free == 0 || turns.waiting.first() != Some(&id) {
        if shared.is_cancelled(id) {
            return None;
        }
        if turns.free == 0 && !told {
            told = true;
            let n = shared.max_parallel;
            update_job(weak, id, move |j| j.status = format!("Queued — {n} downloads already running").into());
        }
        turns = cv.wait_timeout(turns, Duration::from_millis(300)).unwrap().0;
    }
    turns.free -= 1;
    turns.waiting.remove(&id);
    // The next in line may have a turn free as well.
    cv.notify_all();
    Some(Turn(shared))
}

fn run_job_inner(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    let Some(_turn) = wait_for_turn(weak, shared, id) else { return Outcome::Cancelled };
    let outcome = if req.premium { premium_download(weak, shared, id, req) } else { regular_download(weak, shared, id, req) };
    if let Outcome::Partly(n, error) = &outcome {
        let plain = friendly_error(error);
        let why = match () {
            _ if error_needs_sign_in(error) => " (sign-in needed)",
            _ if plain.starts_with("No connection") || plain.starts_with("The connection") => " (connection lost)",
            _ if plain.starts_with("The disk is full") => " (the disk is full)",
            _ => "",
        };
        shared.missing.lock().unwrap().insert(id, format!("{n} couldn't be downloaded{why}"));
    }
    outcome
}

/// Premium quality only exists for a signed-in Premium account, so it needs a
/// browser login from the start. For each login, check whether YouTube offers a
/// Premium version; if one does, download with it. Otherwise don't quietly
/// download something else: stop, and let a message explain why and offer the
/// regular best quality instead.
fn premium_download(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    let blocked = |block: PremiumBlock, checked: Vec<String>| {
        shared.premium_blocked.lock().unwrap().insert(id, (req.clone(), block, checked));
        Outcome::Failed(PREMIUM_BLOCKED_MESSAGE.into())
    };
    if !req.auto_sign_in {
        return blocked(PremiumBlock::SignInOff, Vec::new());
    }
    let browsers = tools::installed_browsers();
    if browsers.is_empty() {
        return blocked(PremiumBlock::NoBrowser, Vec::new());
    }
    if let Err(outcome) = prepare_login(weak, shared, id, &req.url) {
        return outcome;
    }
    let mut last_error: Option<String> = None;
    for browser in &browsers {
        if shared.is_cancelled(id) {
            return Outcome::Cancelled;
        }
        let name = browser.to_string();
        update_job(weak, id, move |j| {
            j.status = format!("Checking for Premium quality with your {name} login…").into();
        });
        // A playlist can't be checked video by video up front, so it is simply
        // downloaded signed in, without the Premium file name.
        let confirmed = !req.playlist && premium_offered(shared, id, req, browser);
        if !confirmed && !req.playlist {
            continue;
        }
        let attempt = Request { browser: Some(browser.to_string()), premium_name: confirmed, ..req.clone() };
        match download(weak, shared, id, &attempt) {
            // Nothing at all from a playlist with this login, or the login can't
            // even be read: another may do better. (What is said about reading
            // logins is the least helpful, so anything else goes before it.)
            Outcome::Failed(error) if !confirmed => {
                let about_login = |e: &str| e.contains("cookie") || e.contains("decrypt");
                if last_error.as_deref().is_none_or(about_login) {
                    last_error = Some(error);
                }
            }
            Outcome::Done => {
                let note = if confirmed { "Premium quality".to_string() } else { format!("signed in with {browser}") };
                shared.notes.lock().unwrap().insert(id, note);
                return Outcome::Done;
            }
            // Anything else that goes wrong has nothing to do with Premium.
            other => return other,
        }
    }
    if shared.is_cancelled(id) {
        return Outcome::Cancelled;
    }
    match last_error {
        Some(error) => Outcome::Failed(error),
        None => blocked(PremiumBlock::NotOffered, browsers.iter().map(|b| b.to_string()).collect()),
    }
}

fn regular_download(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    let first = download(weak, shared, id, req);
    // Does the site want a login? With automatic sign-in, retry with each
    // browser login found on this computer until one works. If a playlist only
    // lacks a few videos, going through all of it again is worth it just once.
    let (error, tries) = match &first {
        Outcome::Failed(error) if error_needs_sign_in(error) => (error.clone(), usize::MAX),
        Outcome::Partly(_, error) if error_needs_sign_in(error) => (error.clone(), 1),
        _ => return first,
    };
    let whole = matches!(first, Outcome::Failed(_));
    let mut tried: Vec<String> = Vec::new();
    if req.auto_sign_in {
        let browsers = tools::installed_browsers();
        if !browsers.is_empty() {
            match prepare_login(weak, shared, id, &req.url) {
                Ok(()) => {}
                Err(_) if !whole => return first,
                Err(outcome) => return outcome,
            }
        }
        for browser in browsers.into_iter().take(tries) {
            if shared.is_cancelled(id) {
                return Outcome::Cancelled;
            }
            update_job(weak, id, move |j| {
                j.progress = 0.0;
                j.status = format!("This video needs a login — trying your {browser} login…").into();
            });
            tried.push(browser.to_string());
            let attempt = Request { browser: Some(browser.to_string()), ..req.clone() };
            match download(weak, shared, id, &attempt) {
                Outcome::Failed(_) => {}
                other => return other,
            }
        }
    }
    if whole {
        // Keep the site's own message on the row, and explain in a pop-up.
        shared.needs_sign_in.lock().unwrap().insert(id, (req.clone(), tried));
        return Outcome::Failed(error);
    }
    first
}

fn download(weak: &Weak<AppWindow>, shared: &Arc<Shared>, id: i32, req: &Request) -> Outcome {
    if shared.is_cancelled(id) {
        return Outcome::Cancelled;
    }
    let Some(ytdlp) = tools::ytdlp_path() else {
        shared.ask_for_upkeep();
        return Outcome::Failed("yt-dlp is missing: check your internet connection, then retry".into());
    };
    if let Err(e) = std::fs::create_dir_all(&req.out_dir) {
        return Outcome::Failed(format!("Can't create the save folder: {e}"));
    }
    if let Err(e) = open_workshop(req) {
        return Outcome::Failed(format!("Can't write in the save folder: {e}"));
    }
    let ffmpeg = tools::find_ffmpeg();
    update_job(weak, id, |j| j.status = "Starting…".into());

    let mut cmd = Command::new(&ytdlp);
    cmd.args(build_args(req, ffmpeg.as_ref()))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match spawn_quietly(&mut cmd) {
        Ok(c) => c,
        Err(e) => {
            repair_ytdlp(shared);
            return Outcome::Failed(format!("Couldn't start yt-dlp: {e}"));
        }
    };
    shared.running.lock().unwrap().insert(id, child.id());
    if shared.is_cancelled(id) {
        kill_trees(&[child.id()]);
    }

    // Errors arrive on stderr; keep the last one to show on the row.
    let errors = Arc::new(Mutex::new((0usize, String::new())));
    let stderr_thread = child.stderr.take().map(|stderr| {
        let errors = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).trim_end().to_string();
                if line.starts_with("ERROR") {
                    let mut errors = errors.lock().unwrap();
                    errors.0 += 1;
                    errors.1 = line.clone();
                }
                if !line.is_empty() {
                    log_line(&line);
                }
            }
        })
    });

    let mut progress = progress::Progress::default();
    let mut stranded = false; // whether a finished file couldn't be moved to its place
    let mut saved = false; // whether this very run saved anything
    let mut spoke = false; // whether it got as far as saying anything of its own
    if let Some(stdout) = child.stdout.take() {
        for raw in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&raw).trim_end().to_string();
            spoke = spoke || line.starts_with("YTDL_") || line.starts_with('[');

            if let Some(info) = line.strip_prefix(INFO_PREFIX) {
                let parts: Vec<&str> = info.splitn(4, "::").collect();
                if parts.len() == 4 {
                    progress.next_video(parts[0].parse().ok().zip(parts[1].parse().ok()));
                    let title = if req.playlist && !parts[2].trim().is_empty() {
                        parts[2].trim().to_string()
                    } else {
                        parts[3].trim().to_string()
                    };
                    if !title.is_empty() {
                        update_job(weak, id, move |j| j.title = title.into());
                    }
                }
            } else if let Some(formats) = line.strip_prefix(FORMATS_PREFIX) {
                progress.formats(formats);
            } else if let Some(height) = line.strip_prefix(HEIGHT_PREFIX) {
                shared.heights.lock().unwrap().insert(id, height.trim().to_string());
            } else if let Some(url) = line.strip_prefix(THUMB_PREFIX) {
                fetch_thumbnail(weak, shared, id, url.trim());
            } else if let Some(path) = line.strip_prefix(FILE_PREFIX) {
                // (told again for a file that was already there from an earlier try)
                let known = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let Some(path) = rescue(req, Path::new(path), &known) else {
                    stranded = true;
                    continue;
                };
                saved = true;
                let mut files = shared.files.lock().unwrap();
                let files = files.entry(id).or_default();
                if !path.as_os_str().is_empty() && !files.contains(&path) {
                    files.push(path);
                    // (a playlist can take hours: don't lose what it has saved)
                    let shared = shared.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| save_soon(&ui, &shared));
                }
            } else if let Some(update) = progress.line(&line) {
                update_job(weak, id, move |j| {
                    if let Some(bar) = update.bar {
                        j.progress = bar;
                    }
                    j.status = update.text.into();
                });
            } else if !line.is_empty() {
                log_line(&line);
            }
        }
    }

    let status = child.wait();
    shared.running.lock().unwrap().remove(&id);
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }

    if shared.is_cancelled(id) {
        return Outcome::Cancelled;
    }
    let (count, error) = std::mem::take(&mut *errors.lock().unwrap());
    if error.to_lowercase().contains("http error 403") {
        // Usually the site has changed and a newer yt-dlp knows about it.
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            *last = Some(Instant::now());
            tools::recheck_ytdlp(false);
            shared.ask_for_upkeep();
        }
    }
    match status {
        // (as a failure, what is there is kept, and trying again moves it)
        Ok(_) if stranded => Outcome::Failed("The finished file couldn't be moved into the save folder: retry".into()),
        Ok(s) if s.success() => Outcome::Done,
        // (not only playlists: a page can hold several videos)
        Ok(_) if saved => Outcome::Partly(count.max(1), error),
        Ok(_) if error.is_empty() && !spoke => Outcome::Failed(
            if repair_ytdlp(shared) {
                "yt-dlp didn't start properly. It is being installed again, so retry in a minute"
            } else {
                "yt-dlp doesn't start, also after installing it again. An antivirus program may be blocking it"
            }
            .into(),
        ),
        Ok(_) if error.is_empty() => Outcome::Failed("Download failed: the log has the details".into()),
        Ok(_) => Outcome::Failed(error),
        Err(e) => Outcome::Failed(format!("yt-dlp stopped unexpectedly: {e}")),
    }
}

/// Has a damaged yt-dlp replaced, unless that was only just tried. True if it is
/// going to be.
fn repair_ytdlp(shared: &Shared) -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    let ago = last.map(|t| t.elapsed());
    if ago.is_some_and(|t| t < Duration::from_secs(600)) {
        // (the first minute or so, it is still being done)
        return ago.is_some_and(|t| t < Duration::from_secs(90));
    }
    *last = Some(Instant::now());
    log_line("yt-dlp seems to be damaged: installing it again.");
    tools::recheck_ytdlp(true);
    shared.ask_for_upkeep();
    true
}

/// Does `work` while telling in the status bar which file is being fetched and
/// how far along it is.
fn with_setup_progress(weak: &Weak<AppWindow>, work: impl FnOnce()) {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let teller = std::thread::spawn({
        let weak = weak.clone();
        move || {
            use std::sync::mpsc::RecvTimeoutError::Timeout;
            let mut downloading = false;
            while stopped.recv_timeout(Duration::from_millis(400)) == Err(Timeout) {
                let progress = *tools::DOWNLOAD_PROGRESS.lock().unwrap();
                let mb = |b: u64| b / 1_048_576;
                let text = match progress {
                    Some((what, done, Some(total))) if total > 0 => {
                        format!("Setting up: downloading {what}, {} of {} MB", mb(done), mb(total))
                    }
                    Some((what, done, _)) => format!("Setting up: downloading {what}, {} MB so far", mb(done)),
                    // The file has arrived and is being put in place.
                    None if downloading => "Setting up: unpacking…".into(),
                    None => continue,
                };
                downloading = progress.is_some();
                set_standing_status(&weak, text, true);
            }
        }
    });
    work();
    drop(stop);
    let _ = teller.join();
}

/// Keeps count of how often something failed, to try it again soon at first and
/// then less and less often.
#[derive(Default)]
struct Retries {
    times: u32,
    due: Option<Instant>,
}

impl Retries {
    /// How soon depends on what trying costs. When the other side just can't be
    /// reached it costs nothing; but what arrives and then can't be put in place
    /// would be downloaded over and over.
    fn failed(&mut self, error: &(dyn std::error::Error + 'static)) -> Duration {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        let wait = match error.downcast_ref::<tools::NoLuck>() {
            Some(tools::NoLuck::Unreachable(_)) => Duration::from_secs(if self.times == 0 { 20 } else { 45 }),
            other => {
                self.times += 1;
                match (self.times, other.is_some()) {
                    (1, _) => Duration::from_secs(20),
                    (2, _) => minutes(1),
                    (3, _) | (_, true) => minutes(5), // (true: it broke off on the way)
                    (4, _) => minutes(30),
                    _ => minutes(180),
                }
            }
        };
        self.due = Some(Instant::now() + wait);
        wait
    }

    fn is_due(&self) -> bool {
        self.due.is_none_or(|t| Instant::now() >= t)
    }
}

/// Puts yt-dlp and ffmpeg in place, then looks after them, and after news of a
/// newer version of the app, for as long as the app runs.
fn start_setup(weak: Weak<AppWindow>, shared: Arc<Shared>) {
    const USUAL: Duration = Duration::from_secs(3 * 3600);
    std::thread::spawn(move || {
        let log = |line: String| log_line(&line);
        let tell_version = || {
            let version = format!(
                "yt-dlp {}{}",
                tools::ytdlp_version().unwrap_or_else(|| "not installed".into()),
                updates::current_build().map(|b| format!(" · app version {b}")).unwrap_or_default()
            );
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_version_text(version.into()));
        };
        let let_downloads_go = || {
            let (lock, cv) = &shared.setup_done;
            *lock.lock().unwrap() = true;
            cv.notify_all();
            // (a link copied before this couldn't be looked into yet)
            let shared = shared.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| refresh_offer(&ui, &shared));
        };
        // Only a reminder: nothing is downloaded or installed here.
        let app_checked: Cell<Option<Instant>> = Cell::new(None);
        let look_for_app_update = || {
            if app_checked.get().is_some_and(|t| t.elapsed() < USUAL) {
                return;
            }
            app_checked.set(Some(Instant::now()));
            match updates::newer_build() {
                Ok(Some(build)) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        // Not again for a version already offered (and perhaps put
                        // off with "Later"), nor while one is installing.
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
        };
        let mut ffmpeg_tries = Retries::default();
        let get_ffmpeg = |tries: &mut Retries| {
            if let Err(e) = tools::ensure_ffmpeg(&log) {
                log(format!("ffmpeg setup error: {e}"));
                tries.failed(e.as_ref());
            }
        };
        let tell_ffmpeg = || {
            if tools::find_ffmpeg().is_none() {
                set_standing_status(&weak, "ffmpeg is still missing: quality is limited and there's no audio conversion", false);
            } else {
                set_standing_status(&weak, "", true);
            }
        };

        tell_version();
        updates::cleanup_after_update();
        if tools::ytdlp_path().is_none() || tools::find_ffmpeg().is_none() {
            set_standing_status(&weak, "Setting up yt-dlp and ffmpeg…", true);
            // Without yt-dlp nothing works, so keep trying until it is there.
            let mut tries = Retries::default();
            while tools::ytdlp_path().is_none() {
                let mut result = Ok(());
                with_setup_progress(&weak, || {
                    result = tools::fetch_ytdlp(&log).and_then(|_| tools::place_ytdlp(&log));
                });
                let Err(e) = result else { break };
                log(format!("yt-dlp setup error: {e}"));
                if !tools::ytdlp_available() {
                    set_standing_status(&weak, "There is no ready-made yt-dlp for this kind of computer", false);
                    break;
                }
                let problem = if e.is::<tools::NoLuck>() {
                    "yt-dlp couldn't be downloaded. Check your internet; trying again soon"
                } else {
                    "yt-dlp couldn't be put in place. Check the disk space and your antivirus; trying again later"
                };
                set_standing_status(&weak, problem, false);
                let wait = tries.failed(e.as_ref());
                look_for_app_update();
                wait_for_upkeep(&shared, wait);
            }
            if tools::ytdlp_path().is_some() {
                if tools::find_ffmpeg().is_none() {
                    with_setup_progress(&weak, || get_ffmpeg(&mut ffmpeg_tries));
                }
                tell_ffmpeg();
            }
            tell_version();
        } else {
            set_standing_status(&weak, "", true);
        }
        let_downloads_go();

        // From here on: a look at everything every few hours, or sooner when
        // something is missing or a download asks for it. Downloads go on
        // meanwhile.
        let mut ytdlp_tries = Retries::default();
        let mut asked = false;
        loop {
            look_for_app_update();
            let mut next = USUAL;

            if tools::ytdlp_check_due() && !tools::ytdlp_staged() && (asked || ytdlp_tries.is_due()) {
                match tools::fetch_ytdlp(&log) {
                    Ok(()) => ytdlp_tries = Retries::default(),
                    Err(e) => {
                        log(format!("yt-dlp wasn't updated: {e}"));
                        // (at least half an hour: there is one to work with)
                        let wait = ytdlp_tries.failed(e.as_ref()).max(Duration::from_secs(1800));
                        ytdlp_tries.due = Some(Instant::now() + wait);
                    }
                }
            }
            if tools::ytdlp_staged() && (asked || ytdlp_tries.is_due()) {
                // Its files can't be replaced while it runs: hold new downloads
                // back for that moment, or wait until those going now are done.
                *shared.setup_done.0.lock().unwrap() = false;
                if shared.active.lock().unwrap().is_empty() && shared.running.lock().unwrap().is_empty() {
                    if let Err(e) = tools::place_ytdlp(&log) {
                        log(format!("The new yt-dlp couldn't be put in place yet: {e}"));
                        ytdlp_tries.due = Some(Instant::now() + Duration::from_secs(1800));
                    }
                    tell_version();
                } else {
                    next = Duration::from_secs(30);
                }
                let_downloads_go();
            }

            if tools::find_ffmpeg().is_none() {
                if ffmpeg_tries.is_due() {
                    get_ffmpeg(&mut ffmpeg_tries);
                    tell_ffmpeg();
                }
            } else if tools::ffmpeg_refresh_due() {
                log("ffmpeg is over 30 days old — refreshing…".into());
                if let Err(e) = tools::install_ffmpeg(&log) {
                    log(format!("ffmpeg wasn't refreshed ({e}); keeping the old one."));
                }
            }

            // Until something is to be tried again, or it is time for a look.
            for due in [&ytdlp_tries, &ffmpeg_tries].iter().filter_map(|t| t.due) {
                let left = due.saturating_duration_since(Instant::now());
                if !left.is_zero() {
                    next = next.min(left + Duration::from_secs(1));
                }
            }
            asked = wait_for_upkeep(&shared, next);
        }
    });
}

/// Sleeps until upkeep is asked for (true) or for `at_most`.
fn wait_for_upkeep(shared: &Shared, at_most: Duration) -> bool {
    let (lock, cv) = &shared.upkeep;
    let asked = lock.lock().unwrap();
    let (mut asked, _) = cv.wait_timeout_while(asked, at_most, |asked| !*asked).unwrap();
    std::mem::take(&mut *asked)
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

    // Diagnostic: print the address "Grab from browser" would use, then exit.
    if std::env::args().nth(1).as_deref() == Some("--print-browser-url") {
        println!("{}", browser::grab_url().unwrap_or_else(|_| "(none found)".into()));
        return Ok(());
    }

    // Diagnostic: print what YouTube says about a video, then exit.
    if std::env::args().nth(1).as_deref() == Some("--print-look") {
        let look = look::at_youtube(None, &std::env::args().nth(2).unwrap_or_default());
        println!("video {} | {} | {} | picture {}", look.video, look.title, look.detail, look.picture.is_some());
        return Ok(());
    }

    // Diagnostic: print what the Grab button's light goes by, then exit.
    if std::env::args().nth(1).as_deref() == Some("--print-front-url") {
        println!("window: {}", browser::front_window().unwrap_or_else(|| "(no browser in sight)".into()));
        println!("address: {}", browser::front_url().unwrap_or_else(|| "(none)".into()));
        return Ok(());
    }

    // Uninstalls without asking, for those who would rather do it by command.
    if std::env::args().nth(1).as_deref() == Some("--uninstall") {
        uninstall::run();
        return Ok(());
    }

    // One copy at a time: a second one passes its link on and ends here.
    let first_argument = std::env::args().nth(1).unwrap_or_default();
    let given_link = extract_url(&first_argument).unwrap_or_default();
    let relaunched = first_argument == updates::RELAUNCHED;
    let Some(_only) = instance::claim(&given_link, relaunched) else { return Ok(()) };

    // Off the start-up path: the window shouldn't wait for it.
    #[cfg(windows)]
    std::thread::spawn(winnotify::register);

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
        turns: (Mutex::new(Turns { free: max_parallel, waiting: BTreeSet::new() }), Condvar::new()),
        max_parallel,
        quitting: AtomicBool::new(false),
        active: Mutex::new(HashMap::new()),
        keys: Mutex::new(HashMap::new()),
        upkeep: (Mutex::new(false), Condvar::new()),
        cancelled: Mutex::new(HashSet::new()),
        running: Mutex::new(HashMap::new()),
        files: Mutex::new(HashMap::new()),
        premium_blocked: Mutex::new(HashMap::new()),
        notes: Mutex::new(HashMap::new()),
        missing: Mutex::new(HashMap::new()),
        needs_sign_in: Mutex::new(HashMap::new()),
        unseen: Mutex::new((0, 0, String::new())),
        browser_url: Mutex::new(None),
        looks: Mutex::new(HashMap::new()),
        sites: Mutex::new(HashMap::new()),
        asking: AtomicBool::new(false),
        clip_links: Mutex::new(Vec::new()),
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
    std::thread::spawn({
        let (shared, save_dir) = (shared.clone(), ui.get_save_dir().to_string());
        move || sweep_workshops(&shared, &save_dir)
    });
    refresh_summary(&ui);
    ui.set_grab_supported(browser::supported());

    // Mini mode: a small always-on-top strip. `normal_size` is what the full
    // window goes back to.
    let normal_size = Rc::new(Cell::new(match (settings.win_w, settings.win_h) {
        (Some(w), Some(h)) => slint::LogicalSize::new(w.clamp(360.0, 3000.0), h.clamp(340.0, 2000.0)),
        _ => DEFAULT_SIZE,
    }));
    let strip_size = slint::LogicalSize::new(STRIP_WIDTH, if ui.get_grab_supported() { 132.0 } else { 126.0 });
    let set_mini = {
        let weak = ui.as_weak();
        let normal_size = normal_size.clone();
        let shared = shared.clone();
        Rc::new(move |mini: bool| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_mini() == mini {
                return;
            }
            let window = ui.window();
            if mini {
                note_normal_size(&ui, &normal_size);
                window.set_maximized(false);
                ui.set_mini(true);
                window.set_size(strip_size);
            } else {
                ui.set_mini(false);
                window.set_size(normal_size.get());
                // The strip is often parked in a corner, where the full window
                // would hang off the screen.
                keep_on_screen(&ui, normal_size.get());
            }
            refresh_offer(&ui, &shared); // (the two show different buttons)
        })
    };
    // Open the way it was left: same size, same place, mini mode if it was on.
    if settings.mini.unwrap_or(false) {
        ui.set_mini(true);
        ui.window().set_size(strip_size);
    } else {
        ui.window().set_size(normal_size.get());
    }
    // (Windows calls the place of a minimized window -32000)
    if let Some((x, y)) = settings.win_x.zip(settings.win_y).filter(|p| p.0 > -30_000 && p.1 > -30_000) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
        // That spot may be on no screen any more: then bring the window back.
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.window().with_winit_window(|w| {
                let mut screens = w.available_monitors().peekable();
                if screens.peek().is_none() {
                    return;
                }
                let visible = screens.any(|m| {
                    let (p, s) = (m.position(), m.size());
                    x + 60 >= p.x && x + 60 < p.x + s.width as i32 && y >= p.y - 10 && y + 30 < p.y + s.height as i32
                });
                if let Some(screen) = w.primary_monitor().or_else(|| w.available_monitors().next()).filter(|_| !visible) {
                    let (p, s, own) = (screen.position(), screen.size(), w.outer_size());
                    w.set_outer_position(winit::dpi::PhysicalPosition::new(
                        p.x + (s.width.saturating_sub(own.width) / 2) as i32,
                        p.y + (s.height.saturating_sub(own.height) / 2) as i32,
                    ));
                }
            });
        });
    }
    // Also saved now and then: when the computer is shut down, the app is ended
    // without being asked.
    let window_saver = slint::Timer::default();
    window_saver.start(slint::TimerMode::Repeated, Duration::from_secs(20), {
        let (weak, shared, normal_size) = (ui.as_weak(), shared.clone(), normal_size.clone());
        move || {
            if let Some(ui) = weak.upgrade().filter(|_| !shared.window_hidden.load(Ordering::Relaxed)) {
                save_window(&ui, &normal_size);
            }
        }
    });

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
                open_elsewhere(updates::DOWNLOAD_PAGE);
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
                        } else if ["(os error 5)", "(os error 13)", "(os error 32)", "ermission"].iter().any(|s| e.contains(s)) {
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
    let uninstalling = Rc::new(Cell::new(false));

    // Starts a download, unless the very same one is going already.
    let start_job = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        let next_id = next_id.clone();
        Rc::new(move |req: Request| -> Option<i32> {
            let ui = weak.upgrade()?;
            if shared.is_active(&req) {
                flash_status(&ui, "That one is already downloading.", true);
                return None;
            }
            let id = {
                let mut n = next_id.borrow_mut();
                *n += 1;
                *n
            };
            let mut keys = vec![request_key(&req.url, &req)];
            if req.instead_of_premium {
                keys.push(request_key(&req.url, &Request { premium: true, ..req.clone() }));
            }
            shared.taken.lock().unwrap().extend(keys.iter().cloned());
            shared.keys.lock().unwrap().insert(id, keys);
            shared.active.lock().unwrap().insert(id, req.clone());
            shared.turns.0.lock().unwrap().waiting.insert(id);
            with_jobs(&ui, |jobs| {
                // (its title, if it was looked up already)
                let title = shared.looks.lock().unwrap().get(&page_id(&req.url)).and_then(Seen::known).map(|l| l.title.clone());
                let title = title.filter(|t| !t.is_empty()).unwrap_or_else(|| req.url.clone());
                jobs.insert(0, Job { id, title: title.into(), status: "Starting…".into(), active: true, ..Default::default() });
            });
            ui.set_jobs_started(ui.get_jobs_started() + 1); // (brings the new row into view)
            refresh_summary(&ui);
            refresh_offer(&ui, &shared);
            save_soon(&ui, &shared);
            let (weak, shared) = (weak.clone(), shared.clone());
            std::thread::spawn(move || run_job(weak, shared, id, req));
            Some(id)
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
        Rc::new(move |urls: Vec<String>| -> bool {
            let Some(ui) = weak.upgrade() else { return false };
            if urls.is_empty() {
                flash_status(&ui, "No link found. Copy a video link, then press Download.", false);
                return false;
            }
            if ui.get_dialog_visible() {
                return false; // a question is open: that one first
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
                instead_of_premium: false,
                playlist: false,
                browser: None,
                auto_sign_in: ui.get_browser_index() == 0,
            };

            if urls.len() > 1 {
                let (channels, videos): (Vec<&String>, Vec<&String>) =
                    urls.iter().partition(|u| url_is_youtube_channel(u));
                let mut started = 0;
                for url in &videos {
                    let mut req = request(url);
                    // A playlist link among them is downloaded whole, into its own folder.
                    req.playlist = url_is_playlist_only(url);
                    started += start_job(req).is_some() as usize;
                }
                let mut status = format!("Started {started} downloads.");
                if !channels.is_empty() {
                    status.push_str(&format!(" Left out {} channel(s): download those one at a time.", channels.len()));
                }
                flash_status(&ui, &status, channels.is_empty());
                return true;
            }

            let url = urls[0].clone();
            let mut req = request(&url);
            clear_status(&ui);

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

    // A double-click, or Enter pressed twice, is meant once: the second one
    // would find the box empty and take whatever link is on the clipboard.
    let pressed_again = {
        let last: Cell<Option<Instant>> = Cell::new(None);
        Rc::new(move || {
            last.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < Duration::from_millis(700))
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
                let links = extract_urls(&text);
                let before = std::mem::replace(&mut *shared.clip_links.lock().unwrap(), links.clone());
                if before != links {
                    shared.sites.lock().unwrap().clear();
                }
                refresh_offer(&ui, &shared);
            }
        }
    });
    // Whether anything was copied since the last time it was asked. Says yes a
    // few times over: another program may be using the clipboard at that moment,
    // and then nothing can be read from it.
    #[cfg(windows)]
    ui.on_clipboard_moved({
        let (last, more) = (Cell::new(None), Cell::new(0));
        move || {
            let now = Some(win::clipboard_number());
            if last.replace(now) != now {
                more.set(3);
            }
            more.replace(more.get().max(1) - 1) > 0
        }
    });
    #[cfg(not(windows))]
    ui.on_clipboard_moved(|| true);

    // The Download button with something in the link box.
    ui.on_download({
        let weak = ui.as_weak();
        let queue_links = queue_links.clone();
        let pressed_again = pressed_again.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if pressed_again() {
                return;
            }
            if queue_links(extract_typed_urls(&ui.get_url())) {
                ui.set_url("".into());
            }
        }
    });
    // The Download button with an empty box: the clipboard's links, as offered.
    ui.on_download_copied({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let queue_links = queue_links.clone();
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            if pressed_again() {
                return;
            }
            *shared.clip_links.lock().unwrap() = extract_urls(&text);
            refresh_offer(&ui, &shared);
            let new = shared.clip_urls.lock().unwrap().clone();
            queue_links(new);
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
            // It comes up by itself: Enter may still be meant for the link box.
            ui.set_dialog_by_itself(true);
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
                         can switch it off again in settings. For YouTube, a helper (about 40 MB) is \
                         downloaded the first time."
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
            // It comes up by itself: Enter may still be meant for the link box.
            ui.set_dialog_by_itself(true);
            ui.set_dialog_title(title.into());
            ui.set_dialog_text(text.into());
            ui.set_dialog_primary(primary.into());
            ui.set_dialog_secondary("".into());
            ui.set_dialog_check_label("".into());
            ui.set_dialog_visible(true);
        }
    });

    // Answering a question that the app raised about a download: the old row goes
    // and a new download takes its place, with the save folder as it is now.
    let start_again = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        let start_job = start_job.clone();
        Rc::new(move |id: i32, mut req: Request| {
            let Some(ui) = weak.upgrade() else { return };
            req.out_dir = ui.get_save_dir().to_string();
            req.auto_sign_in = ui.get_browser_index() == 0;
            req.browser = None;
            if shared.is_active(&req) {
                flash_status(&ui, "That one is already downloading.", true);
                return;
            }
            let before = shared.failed_requests.lock().unwrap().remove(&id);
            let mut saved = shared.files.lock().unwrap().remove(&id);
            // Nothing to go on with in another folder or at another quality.
            if let Some(before) = before.filter(|b| workshop(b) != workshop(&req)) {
                saved = None;
                let shared = shared.clone();
                std::thread::spawn(move || close_workshop(&shared, &before));
            }
            remove_row(&ui, id);
            drop_thumbnail(&shared, id);
            // What a playlist has saved already belongs to the new row too.
            if let (Some(new), Some(saved)) = (start_job(req), saved) {
                let mut files = shared.files.lock().unwrap();
                let files = files.entry(new).or_default();
                files.extend(saved.into_iter().filter(|f| f.exists()));
            }
        })
    };

    ui.on_dialog_result({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let pending = pending.clone();
        let start_job = start_job.clone();
        let start_again = start_again.clone();
        let uninstalling = uninstalling.clone();
        move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_dialog_visible(false);
            ui.set_dialog_by_itself(false);
            let sign_in_on = |ui: &AppWindow| {
                ui.set_browser_index(0);
                save_settings(ui);
            };
            let question = pending.borrow_mut().take();
            match question {
                Some(Pending::Download(mut req)) => {
                    match choice {
                        1 => req.playlist = true,
                        2 => req.playlist = false,
                        _ => return,
                    }
                    start_job(req);
                }
                Some(Pending::PremiumUnavailable { id, mut req, block }) if choice != 0 => {
                    if choice == 1 && block == PremiumBlock::SignInOff {
                        // Turn Sign in on and try for Premium again.
                        sign_in_on(&ui);
                    } else {
                        // Best regular quality instead.
                        req.premium = false;
                        req.instead_of_premium = true;
                    }
                    start_again(id, req);
                }
                Some(Pending::SignIn { id, req }) if choice == 1 => {
                    sign_in_on(&ui);
                    start_again(id, req);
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
                    for &id in &gone {
                        let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
                        if !files.iter().any(|f| f.exists()) {
                            shared.offer_again(id); // (deleted by hand, so it may be wanted again)
                        }
                    }
                    forget_jobs(&shared, gone);
                    save_soon(&ui, &shared);
                    refresh_summary(&ui);
                    refresh_offer(&ui, &shared);
                }
                Some(Pending::Uninstall) if choice == 1 => {
                    // Done once the window is gone and everything has stopped.
                    uninstalling.set(true);
                    let _ = slint::quit_event_loop();
                }
                Some(Pending::Remove(id)) if choice == 1 => {
                    let files = shared.files.lock().unwrap().remove(&id).unwrap_or_default();
                    let also_delete = ui.get_dialog_checked();
                    let (mut deleted, mut failed) = (0, 0);
                    for file in files.iter().filter(|f| also_delete && f.exists()) {
                        // Permanent: the file does not go to the recycle bin.
                        match std::fs::remove_file(file) {
                            Ok(()) => {
                                deleted += 1;
                                log_line(&format!("Deleted: {}", file.display()));
                            }
                            Err(e) => {
                                failed += 1;
                                log_line(&format!("Couldn't delete {}: {e}", file.display()));
                            }
                        }
                    }
                    if failed > 0 {
                        flash_status(&ui, &format!("{failed} file(s) couldn't be deleted: the log says why."), false);
                    }
                    if deleted > 0 {
                        // Gone, so it may be wanted again.
                        shared.offer_again(id);
                    }
                    remove_row(&ui, id);
                    forget_jobs(&shared, vec![id]);
                    save_soon(&ui, &shared);
                    refresh_summary(&ui);
                    refresh_offer(&ui, &shared);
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
                let Some((row, mut job)) = job_row(jobs, id) else { return };
                if job.active {
                    shared.cancelled.lock().unwrap().insert(id);
                    job.status = "Cancelling…".into();
                    jobs.set_row_data(row, job);
                    let pid = shared.running.lock().unwrap().get(&id).copied();
                    if let Some(pid) = pid {
                        std::thread::spawn(move || kill_trees(&[pid]));
                    }
                    return;
                }
                let files = shared.files.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let existing = files.iter().filter(|f| f.exists()).count();
                if existing == 0 {
                    // Nothing on disk to decide about: just drop the entry.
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
                shared.offer_again(id);
                forget_jobs(&shared, vec![id]);
                save_soon(&ui, &shared);
                refresh_offer(&ui, &shared);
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
            with_jobs(&ui, |jobs| found = job_row(jobs, id).map(|(_, j)| j));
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
        let shared = shared.clone();
        move |id| {
            let req = shared.failed_requests.lock().unwrap().get(&id).cloned();
            if let Some(req) = req {
                start_again(id, req);
            }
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
                open_elsewhere(file);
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
                let page = address.clone().filter(|url| has_video(&weak, &shared, url, false) == Some(true));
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

    let grabbing = Rc::new(Cell::new(false));
    ui.on_grab({
        let weak = ui.as_weak();
        let grabbing = grabbing.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if grabbing.replace(true) {
                return; // pressed twice: the first one is still looking
            }
            ui.set_status("Looking for a browser tab…".into());
            ui.set_status_ok(true);
            let weak = weak.clone();
            // Off the window's thread: reading another program's window can take a moment.
            std::thread::spawn(move || {
                let (url, problem) = match browser::grab_url() {
                    Ok(url) => (url, ""),
                    Err(browser::NoAddress::NotFound) => {
                        (String::new(), "No open browser tab found. Open the video in your browser, then try again.")
                    }
                    Err(browser::NoAddress::NotAllowed) => (
                        String::new(),
                        "Not allowed yet: System Settings, Privacy & Security, Automation, then allow YT Downloader.",
                    ),
                };
                let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_grabbed(url.into(), problem.into()));
            });
        }
    });
    ui.on_grabbed({
        let weak = ui.as_weak();
        let shared = shared.clone();
        let queue_links = queue_links.clone();
        move |url, problem| {
            let Some(ui) = weak.upgrade() else { return };
            // (a second press of a double-click may come just after the answer)
            let grabbing = grabbing.clone();
            slint::Timer::single_shot(Duration::from_millis(500), move || grabbing.set(false));
            if problem.is_empty() {
                shared.watch_browser.store(true, Ordering::Relaxed);
                clear_status(&ui);
                queue_links(extract_urls(&url));
            } else {
                flash_status(&ui, &problem, false);
            }
        }
    });

    // The folder window runs beside the app, which goes on working meanwhile.
    let choosing = Rc::new(Cell::new(false));
    ui.on_browse({
        let weak = ui.as_weak();
        let choosing = choosing.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if choosing.replace(true) {
                return;
            }
            let title = "Choose where to save downloads";
            let current = Some(PathBuf::from(ui.get_save_dir().as_str())).filter(|p| p.is_dir());
            // macOS shows it from the window's thread only, without blocking it.
            #[cfg(target_os = "macos")]
            {
                let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
                if let Some(dir) = current {
                    dialog = dialog.set_directory(dir);
                }
                let weak = weak.clone();
                let _ = slint::spawn_local(async move {
                    let picked = dialog.pick_folder().await;
                    if let Some(ui) = weak.upgrade() {
                        let dir = picked.map(|d| d.path().to_string_lossy().into_owned()).unwrap_or_default();
                        ui.invoke_folder_chosen(dir.into());
                    }
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                let mut dialog = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = current {
                    dialog = dialog.set_directory(dir);
                }
                // Tied to this window, so that it can't end up behind it.
                #[cfg(windows)]
                {
                    let tied = ui.window().with_winit_window(|w| dialog.clone().set_parent(w));
                    dialog = tied.unwrap_or(dialog);
                }
                let weak = weak.clone();
                std::thread::spawn(move || {
                    let picked = dialog.pick_folder().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                    let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_folder_chosen(picked.into()));
                });
            }
        }
    });
    ui.on_folder_chosen({
        let weak = ui.as_weak();
        move |dir| {
            choosing.set(false);
            if let Some(ui) = weak.upgrade().filter(|_| !dir.is_empty()) {
                set_save_dir(&ui, &dir);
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
            open_elsewhere(dir);
        }
    });

    ui.on_settings_changed({
        let weak = ui.as_weak();
        let shared = shared.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                remember_selection(&ui);
                save_settings(&ui);
                refresh_offer(&ui, &shared); // (it depends on the quality)
            }
        }
    });
    // "More options" ticked or unticked, or the music note pressed: swap the
    // list, restoring the choice remembered for that mode.
    ui.on_qualities_mode_changed({
        let weak = ui.as_weak();
        let shared = shared.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                refresh_quality_list(&ui);
                save_settings(&ui);
                refresh_offer(&ui, &shared);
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
    let has_tray = Rc::new(Cell::new(false));
    let hide_to_tray = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        let normal_size = normal_size.clone();
        // The notice that says where the window went is shown once, ever.
        let told = Cell::new(load_settings().tray_told.unwrap_or(false));
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            save_window(&ui, &normal_size);
            shared.window_hidden.store(true, Ordering::Relaxed);
            ui.set_window_hidden(true);
            #[cfg(target_os = "macos")]
            mac::hide();
            #[cfg(not(target_os = "macos"))]
            let _ = ui.window().hide();
            if !told.replace(true) {
                write_settings(&Settings { tray_told: Some(true), ..load_settings() });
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
    // Brings the window back from the tray, the taskbar or behind others.
    let show_window = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            shared.window_hidden.store(false, Ordering::Relaxed);
            ui.set_window_hidden(false);
            #[cfg(target_os = "macos")]
            mac::show();
            #[cfg(not(target_os = "macos"))]
            let _ = ui.window().show();
            ui.window().with_winit_window(|w| {
                w.set_minimized(false);
                w.focus_window();
            });
        })
    };

    // The app was started again while running: it is this copy that opens.
    ui.on_opened_again({
        let queue_links = queue_links.clone();
        let show_window = show_window.clone();
        move |link| {
            show_window();
            if !link.is_empty() {
                queue_links(extract_urls(&link));
            }
        }
    });
    instance::listen({
        let weak = ui.as_weak();
        move |link| {
            // Heard only once the window's thread has taken it: while the app is
            // closing, that doesn't happen any more.
            let (done, wait) = std::sync::mpsc::channel();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.invoke_opened_again(link.into());
                let _ = done.send(());
            });
            wait.recv_timeout(Duration::from_secs(2)).is_ok()
        }
    });

    #[cfg(any(windows, target_os = "macos"))]
    let tray: Rc<RefCell<Option<tray::Tray>>> = Rc::new(RefCell::new(None));

    ui.on_minimize({
        let weak = ui.as_weak();
        let has_tray = has_tray.clone();
        let hide_to_tray = hide_to_tray.clone();
        #[cfg(any(windows, target_os = "macos"))]
        let tray = tray.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            // Never hide without an icon to come back by.
            #[cfg(any(windows, target_os = "macos"))]
            if !tray.borrow().as_ref().is_some_and(|t| t.is_there()) {
                *tray.borrow_mut() = None;
                *tray.borrow_mut() = tray::Tray::new().filter(|t| t.is_there());
                has_tray.set(tray.borrow().is_some());
            }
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
        let slot = tray;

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
            let show_window = show_window.clone();
            #[cfg(target_os = "macos")]
            let shared = shared.clone();
            move || {
                // macOS shows the app again by itself when its Dock icon is clicked.
                #[cfg(target_os = "macos")]
                if shared.window_hidden.load(Ordering::Relaxed) && !mac::is_hidden() {
                    show_window();
                }
                let action = slot.borrow().as_ref().and_then(|t| t.poll());
                match action {
                    Some(tray::Action::Show) => show_window(),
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
    // (once the window is there: a question about it may have to move the window)
    if !given_link.is_empty() {
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            queue_links(vec![given_link]);
        });
    }

    // macOS ends the app without coming back here when Cmd+Q is pressed.
    #[cfg(target_os = "macos")]
    {
        static AT_EXIT: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();
        extern "C" fn stop_downloads() {
            if let Some(running) = AT_EXIT.get().and_then(|s| s.running.try_lock().ok()) {
                kill_trees(&running.values().copied().collect::<Vec<_>>());
            }
        }
        let _ = AT_EXIT.set(shared.clone());
        unsafe { libc::atexit(stop_downloads) };
    }

    // (not `ui.run()`: that would end when the window is hidden in the tray)
    ui.show()?;
    let result = slint::run_event_loop_until_quit();

    if uninstalling.get() {
        store::stop_writing();
    }
    if !shared.window_hidden.load(Ordering::Relaxed) {
        save_window(&ui, &normal_size);
    }
    save_history(&ui, &shared);
    let _ = ui.hide();
    // Don't leave downloads running after the window closes, nor start those
    // that were waiting for a turn.
    shared.quitting.store(true, Ordering::SeqCst);
    let running: Vec<u32> = shared.running.lock().unwrap().values().copied().collect();
    kill_trees(&running);
    if uninstalling.get() {
        // Nothing can be deleted while it is in use.
        for _ in 0..30 {
            if shared.running.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut unfinished: Vec<Request> = shared.active.lock().unwrap().drain().map(|(_, r)| r).collect();
        unfinished.extend(shared.failed_requests.lock().unwrap().drain().map(|(_, r)| r));
        unfinished.iter().for_each(|req| close_workshop(&shared, req));
        uninstall::run();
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
    fn failed_looks_are_made_again_less_and_less_often() {
        let ago = |secs: u64| std::time::Instant::now().checked_sub(std::time::Duration::from_secs(secs));
        let seen = |settled, secs, tries| {
            ago(secs).map(|at| super::Seen::Known { look: super::Look { settled, ..Default::default() }, at, tries })
        };
        // (None: this computer hasn't been on for that long)
        for (settled, secs, tries, known) in [(false, 10, 0, true), (false, 25, 0, false), (false, 170, 1, true), (false, 185, 1, false), (true, 400, 0, true)] {
            assert!(seen(settled, secs, tries).is_none_or(|s| s.known().is_some() == known), "{settled} {secs} {tries}");
        }
        assert!(super::error_may_pass("ERROR: [x] 1: Unable to download webpage: Failed to resolve 'x.com'"));
        assert!(!super::error_may_pass("ERROR: [twitter] 1: No video could be found in this tweet"));
    }

    #[test]
    fn tells_sites_with_videos_from_others() {
        use super::links_to_video_sites;
        let list = |site: &str| format!("ARD\nArteTV\n{site}\n  https://a.example/1\nZype\ngeneric\n  https://a.example/1\n  https://b.example/2\n");
        assert_eq!(links_to_video_sites(&list("vimeo")).into_iter().collect::<Vec<_>>(), ["https://a.example/1"]);
        for not in ["Dropbox", "GoogleDrive:Folder", "AmazonStore", "youtube:search_url", "Foo (CURRENTLY BROKEN)"] {
            assert!(links_to_video_sites(&list(not)).is_empty(), "{not}");
        }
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
        assert!(friendly_error("ERROR: 400000 bytes read, 2600000 more expected").starts_with("The connection was lost"));
        assert!(friendly_error("ERROR: Unsupported URL: https://example.com/").starts_with("No downloadable video"));
        assert!(friendly_error("ERROR: [youtube] abc: Sign in to confirm your age").contains("signed in"));
        // Anything unrecognised keeps its own words, without the lead-in.
        assert_eq!(friendly_error("ERROR: [youtube] abc: Something new happened"), "Something new happened");
        assert_eq!(friendly_error("yt-dlp stopped unexpectedly: boom"), "yt-dlp stopped unexpectedly: boom");
    }

    #[test]
    fn a_link_may_be_typed_the_short_way() {
        use super::extract_typed_urls;
        assert_eq!(extract_typed_urls(" youtu.be/abc "), vec!["https://youtu.be/abc"]);
        assert_eq!(extract_typed_urls("www.youtube.com/watch?v=abc"), vec!["https://www.youtube.com/watch?v=abc"]);
        assert_eq!(extract_typed_urls("https://vimeo.com/1"), vec!["https://vimeo.com/1"]);
        for not_a_link in ["hello", "notes.txt", "youtu.be/abc and more", "src/main.rs", ""] {
            assert!(extract_typed_urls(not_a_link).is_empty(), "{not_a_link}");
        }
        assert!(extract_urls("youtu.be/abc").is_empty(), "not on the clipboard");
    }

    #[test]
    fn resolution_is_a_preference_not_a_limit_on_height() {
        use super::build_args;
        let ffmpeg = std::path::PathBuf::from("/usr/bin/ffmpeg");
        let args = build_args(&request("", ""), Some(&ffmpeg));
        let after = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!(after("-f"), "bestvideo*+bestaudio/best");
        assert_eq!(after("-S"), "res:1080,vcodec:h264,acodec:aac");
        assert!(args.iter().any(|a| a == "--no-warnings"));
        let alone = build_args(&request("", ""), None);
        assert_eq!(alone[alone.iter().position(|a| a == "-S").unwrap() + 1], "res:1080");
        let mut signed_in = request("", "");
        signed_in.browser = Some("firefox".into());
        let args = build_args(&signed_in, Some(&ffmpeg));
        assert!(args.windows(2).any(|w| w == ["--cookies-from-browser", "firefox"]));
        assert!(!args.iter().any(|a| a == "--no-warnings"), "yt-dlp's warnings explain a failed login");
    }

    #[test]
    fn names_fit_where_they_go() {
        use super::{name_lengths, name_template};
        for save_folder in [3, 33, 60, 100, 130] {
            for playlist in [false, true] {
                let (folder, title) = name_lengths(save_folder, playlist);
                assert!((15..=180).contains(&title));
                // The longest name there is for a moment: a piece of an unfinished part.
                let around = if playlist { folder + "\\001 - ".len() } else { 0 };
                let name = around + title + " [dQw4w9WgXcQdQw4w9WgXcQdQ 1a2b-12] 1080p premium.f137.mp4.part-Frag123.part".len();
                let whole = save_folder + "\\.ytd\\0123abcd\\".len() + name;
                assert!(whole <= 259, "{save_folder} {playlist}: {whole}");
            }
        }
        let of = |url: &str| name_template(false, ["", "50s", "24s"], "", url);
        assert_ne!(of("https://a.example/1/index.mp4"), of("https://a.example/2/index.mp4"));
        assert!(name_lengths(33, false).1 >= 100, "YouTube's longest title fits an ordinary folder");
        assert!(name_template(true, ["20s", "50s", "24s"], "", "https://a.example/1").starts_with("%(playlist_title,playlist_id|Playlist).20s/"));
    }

    #[test]
    fn a_file_whose_name_is_taken_gets_another() {
        let dir = std::env::temp_dir().join(format!("ytd-rescue-{}", std::process::id()));
        let mut req = request("", "");
        req.url = "https://a.example/index.mp4".into();
        req.out_dir = dir.to_string_lossy().into_owned();
        let own = super::workshop(&req);
        std::fs::create_dir_all(own.join("list")).unwrap();
        std::fs::create_dir_all(dir.join("list")).unwrap();
        let taken = dir.join("list/index.mp4");
        std::fs::write(&taken, "another video").unwrap();
        assert_eq!(super::rescue(&req, &taken, &[]).as_ref(), Some(&taken), "nothing left behind: it was moved");
        std::fs::write(own.join("list/index.mp4"), "mine").unwrap();
        assert_eq!(super::rescue(&req, &taken, &[taken.clone()]).as_ref(), Some(&taken), "its own, from an earlier try");
        let moved = super::rescue(&req, &taken, &[]).unwrap();
        assert_eq!(moved, dir.join("list/index (2).mp4"));
        assert_eq!(std::fs::read(&moved).unwrap(), b"mine");
        assert_eq!(std::fs::read(&taken).unwrap(), b"another video");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unfinished_downloads_have_a_place_of_their_own() {
        use super::{build_args, workshop, UNFINISHED};
        let mut req = request("", "");
        req.url = "https://youtu.be/abc".into();
        req.out_dir = "/videos".into();
        let own = workshop(&req);
        assert!(own.starts_with(std::path::Path::new("/videos").join(UNFINISHED)));
        // Known to every version of the app: what 40 leaves unfinished, 41 goes on with.
        assert_eq!(own.file_name().unwrap().to_str().unwrap().len(), 8);
        let same = Request { url: "https://www.youtube.com/watch?v=abc&t=5s".into(), browser: Some("edge".into()), ..req.clone() };
        assert_eq!(workshop(&same), own, "another address, or a login, of the same download");
        for other in [
            Request { height: "720".into(), ..req.clone() },
            Request { playlist: true, ..req.clone() },
            Request { out_dir: "/other".into(), ..req.clone() },
            Request { audio: "m4a".into(), ..req.clone() },
        ] {
            assert_ne!(workshop(&other), own);
        }
        let args = build_args(&req, None);
        assert!(args.contains(&"home:/videos".to_string()) && args.contains(&format!("temp:{}", own.display())));
        let template = &args[args.iter().position(|a| a == "-o").unwrap() + 1];
        assert!(std::path::Path::new(template).is_relative(), "or yt-dlp ignores the two above");
    }

    #[test]
    fn only_the_download_is_kept_of_a_broken_off_conversion() {
        let dir = std::env::temp_dir().join(format!("ytd-half-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("list")).unwrap();
        let put = |name: &str| {
            std::fs::write(dir.join(name), name).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        };
        for name in ["a.webm", "a.mp3", "b.m4a", "c.webm.part", "c.webm.ytdl", "list/d.webm", "list/d.opus"] {
            put(name);
        }
        super::drop_half_converted(&dir);
        let left = |name: &str| dir.join(name).exists();
        assert!(left("a.webm") && left("b.m4a") && left("c.webm.part") && left("c.webm.ytdl") && left("list/d.webm"));
        assert!(!left("a.mp3") && !left("list/d.opus"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn knows_youtube() {
        use super::is_youtube;
        assert!(is_youtube("https://www.youtube.com/watch?v=a") && is_youtube("https://youtu.be/a") && is_youtube("https://music.youtube.com/x"));
        assert!(!is_youtube("https://notyoutube.com/a") && !is_youtube("https://vimeo.com/youtube.com"));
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
            instead_of_premium: false,
            playlist: false,
            browser: None,
            auto_sign_in: false,
        }
    }

    #[test]
    fn file_names_differ_by_quality() {
        assert_eq!(quality_suffix(&request("", "")), "%(short_side,height& {}p|)s");
        assert_eq!(quality_suffix(&request("mp3", "320K")), " 320k");
        assert_eq!(quality_suffix(&request("mp3", "128K")), " 128k");
        // Said only for audio that has to be taken out of a video: anything else
        // keeps the name it had in every version, or it would be downloaded again.
        assert_eq!(quality_suffix(&request("m4a", "")), "%(from_video& audio|)s");
        assert_eq!(quality_suffix(&request("best", "")), "%(from_video& best audio|)s");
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
