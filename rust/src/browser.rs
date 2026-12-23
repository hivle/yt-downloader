//! "Grab from browser": reads the address of the browser tab behind the app.
//! Windows uses UI Automation, macOS asks the browser through AppleScript.
//! Linux has no dependable way to do this, so the button is hidden there.

pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Why no address could be read.
#[derive(Debug, PartialEq)]
pub enum NoAddress {
    /// No browser window is open, or none shows an address.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    NotFound,
    /// macOS: the user hasn't allowed this app to ask the browser.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    NotAllowed,
}

/// The address shown in the topmost browser window, if one can be read.
pub fn grab_url() -> Result<String, NoAddress> {
    imp::grab().map(with_scheme)
}

fn with_scheme(raw: String) -> String {
    let raw = raw.trim().to_string();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw
    } else {
        format!("https://{raw}")
    }
}

/// Which browser windows can be seen on screen, and the tab each is on;
/// nothing if other programs cover them. Cheap enough to ask often: while the
/// answer stays the same, so does the page.
pub fn front_window() -> Option<String> {
    imp::front_window()
}

/// The address shown in the frontmost of those: used to light the Grab button.
pub fn front_url() -> Option<String> {
    imp::grab_front().map(with_scheme)
}

/// Left, top, right, bottom.
#[cfg(any(windows, test))]
type Bounds = [i32; 4];

/// A browser with more of it covered than this is behind something.
#[cfg(any(windows, test))]
const MOST_COVERED: f32 = 0.15;

/// How much of a window is covered by those above it, from 0 to 1. Measured on
/// a grid of points, which is plenty here and takes overlaps in its stride.
#[cfg(any(windows, test))]
fn covered_share(window: Bounds, above: &[Bounds]) -> f32 {
    const N: i32 = 24;
    let [left, top, right, bottom] = window;
    let mut covered = 0;
    for i in 0..N {
        for j in 0..N {
            let x = left + (right - left) * (2 * i + 1) / (2 * N);
            let y = top + (bottom - top) * (2 * j + 1) / (2 * N);
            if above.iter().any(|b| x >= b[0] && x < b[2] && y >= b[1] && y < b[3]) {
                covered += 1;
            }
        }
    }
    covered as f32 / (N * N) as f32
}

/// Whether an address is that of a video or sound file itself.
pub fn is_media_file(url: &str) -> bool {
    let l = url.to_lowercase();
    let path = l.split_once("://").map(|p| p.1).unwrap_or(&l).split(['?', '#']).next().unwrap_or("");
    path.contains('/')
        && [".mp4", ".webm", ".mkv", ".mov", ".m3u8", ".mp3", ".m4a", ".flac"].iter().any(|e| path.ends_with(e))
}

/// Addresses that are a video for certain, so no further check is needed
/// before a button lights up for them.
pub fn surely_video(url: &str) -> bool {
    if is_media_file(url) {
        return true;
    }
    let l = url.to_lowercase();
    let rest = l.split_once("://").map(|p| p.1).unwrap_or(&l);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    match host {
        "youtu.be" => !path.is_empty(),
        "youtube.com" => {
            path.starts_with("watch?") || path.starts_with("shorts/") || path.starts_with("live/") || path.starts_with("playlist?")
        }
        _ => false,
    }
}

/// Video pages of well-known sites, as (site, what the path must contain; an
/// empty string means any page on that site). Only used to decide whether the
/// Grab button lights up: pressing Grab works on any page, lit or not.
const VIDEO_PAGES: &[(&str, &[&str])] = &[
    ("youtu.be", &[""]),
    ("youtube.com", &["watch", "shorts/", "live/", "playlist", "embed/", "clip/", "@", "channel/"]),
    ("vimeo.com", &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]),
    ("twitch.tv", &[""]),
    ("tiktok.com", &["/video/"]),
    ("vm.tiktok.com", &[""]),
    ("twitter.com", &["/status/"]),
    ("x.com", &["/status/"]),
    ("bilibili.com", &["video/", "bangumi/play/"]),
    ("b23.tv", &[""]),
    ("dailymotion.com", &["video/"]),
    ("dai.ly", &[""]),
    ("facebook.com", &["watch", "/videos/", "reel/", "share/v/", "share/r/"]),
    ("fb.watch", &[""]),
    ("instagram.com", &["reel/", "reels/", "p/", "tv/"]),
    ("reddit.com", &["/comments/", "/s/"]),
    ("v.redd.it", &[""]),
    ("soundcloud.com", &["/"]),
    ("nicovideo.jp", &["watch/"]),
    ("rumble.com", &["v"]),
    ("odysee.com", &["@"]),
    ("bitchute.com", &["video/"]),
    ("ted.com", &["talks/"]),
    ("streamable.com", &[""]),
    ("douyin.com", &["video/"]),
    ("ixigua.com", &[""]),
    ("youku.com", &["v_show/"]),
    ("iqiyi.com", &["v_"]),
    ("v.qq.com", &["x/"]),
    ("weibo.com", &["tv/", "video/"]),
];

/// Whether an address looks like a video page the app can download from: a
/// video page on a well-known site, or a direct link to a media file. This is
/// judged from the address alone, so nothing is fetched to find out.
pub fn is_grab_target(url: &str) -> bool {
    let rest = match url.split_once("://") {
        Some(("http" | "https", rest)) => rest,
        _ => return false,
    };
    let rest = rest.to_lowercase();
    let (host, path) = rest.split_once('/').unwrap_or((&rest, ""));
    let path = path.trim_matches('/');
    if path.is_empty() {
        return false;
    }
    if is_media_file(url) {
        return true;
    }
    VIDEO_PAGES.iter().any(|(site, marks)| {
        (host == *site || host.ends_with(&format!(".{site}"))) && marks.iter().any(|m| path.contains(m))
    })
}

#[cfg(test)]
mod tests {
    use super::is_grab_target;

    #[test]
    fn a_covered_browser_is_not_in_front() {
        use super::{covered_share, MOST_COVERED};
        let browser = [0, 0, 1920, 1080];
        let seen = |above: &[[i32; 4]]| covered_share(browser, above) <= MOST_COVERED;
        assert!(seen(&[]));
        assert!(!seen(&[[0, 0, 1920, 1080]]), "covered completely");
        assert!(!seen(&[[960, 0, 1920, 1080]]), "half covered");
        assert!(!seen(&[[500, 200, 1300, 800]]), "an ordinary window on top");
        assert!(!seen(&[[0, 0, 500, 500], [1400, 500, 1920, 1080]]), "two smaller ones together");
        assert!(seen(&[[1500, 800, 1900, 1040]]), "a small player in the corner");
        assert!(seen(&[[1920, 0, 3840, 1080]]), "a window beside it");
    }

    #[test]
    fn knows_which_addresses_need_no_check() {
        use super::surely_video;
        assert!(surely_video("https://www.youtube.com/watch?v=abc"));
        assert!(surely_video("https://youtu.be/abc"));
        assert!(surely_video("https://music.youtube.com/watch?v=abc"));
        assert!(surely_video("https://www.youtube.com/shorts/abc"));
        // A channel page, a post or another site may or may not hold a video.
        assert!(!surely_video("https://www.youtube.com/@someone"));
        assert!(!surely_video("https://x.com/someone/status/1"));
        assert!(!surely_video("https://www.reddit.com/r/a/comments/b/c"));
    }

    #[test]
    fn lights_up_only_for_video_pages() {
        assert!(is_grab_target("https://www.youtube.com/watch?v=abc"));
        assert!(is_grab_target("https://www.youtube.com/playlist?list=PL1"));
        assert!(is_grab_target("https://music.youtube.com/watch?v=abc"));
        assert!(is_grab_target("https://youtu.be/abc"));
        assert!(is_grab_target("https://vimeo.com/12345"));
        assert!(is_grab_target("https://x.com/someone/status/123"));
        assert!(is_grab_target("https://www.bilibili.com/video/BV1xx"));
        assert!(is_grab_target("https://example.com/files/clip.mp4?x=1"));
        // Front pages, searches and ordinary sites stay dark.
        assert!(!is_grab_target("https://www.youtube.com/"));
        assert!(!is_grab_target("https://www.youtube.com"));
        assert!(!is_grab_target("https://www.youtube.com/results?search_query=cats"));
        assert!(!is_grab_target("https://vimeo.com/features"));
        assert!(!is_grab_target("https://x.com/home"));
        assert!(!is_grab_target("https://www.google.com/search?q=youtube.com/watch"));
        assert!(!is_grab_target("https://en.wikipedia.org/wiki/Video"));
        assert!(!is_grab_target("https://notyoutube.com/watch?v=abc"));
        assert!(!is_grab_target("chrome://newtab/"));
        assert!(!is_grab_target(""));
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub fn grab() -> Result<String, super::NoAddress> {
        Err(super::NoAddress::NotFound)
    }
    pub fn grab_front() -> Option<String> {
        None
    }
    pub fn front_window() -> Option<String> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use super::NoAddress;

    /// (application name, AppleScript expression for the front tab's address)
    const BROWSERS: &[(&str, &str, &str)] = &[
        ("chrome", "Google Chrome", "URL of active tab of front window"),
        ("edge", "Microsoft Edge", "URL of active tab of front window"),
        ("brave", "Brave Browser", "URL of active tab of front window"),
        ("vivaldi", "Vivaldi", "URL of active tab of front window"),
        ("opera", "Opera", "URL of active tab of front window"),
        ("chromium", "Chromium", "URL of active tab of front window"),
        ("safari", "Safari", "URL of front document"),
    ];

    fn ask((_, app, expr): &(&str, &str, &str)) -> Result<String, NoAddress> {
        let script = format!(
            "if application \"{app}\" is running then\n tell application \"{app}\" to return {expr}\nend if"
        );
        let out = Command::new("/usr/bin/osascript").args(["-e", &script]).output().map_err(|_| NoAddress::NotFound)?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && text.starts_with("http") {
            return Ok(text);
        }
        let error = String::from_utf8_lossy(&out.stderr);
        Err(if error.contains("-1743") || error.contains("Not authorized") { NoAddress::NotAllowed } else { NoAddress::NotFound })
    }

    /// The browser that answered last, as a position in BROWSERS.
    static LAST: Mutex<Option<usize>> = Mutex::new(None);

    /// Every question starts a program, so the browser that answered last is
    /// asked first, then the default browser, then any other that is running.
    pub fn grab() -> Result<String, NoAddress> {
        static DEFAULT: OnceLock<Option<&'static str>> = OnceLock::new();
        let default = *DEFAULT.get_or_init(crate::tools::default_browser);
        let mut order: Vec<usize> = (0..BROWSERS.len()).collect();
        order.sort_by_key(|&i| Some(BROWSERS[i].0) != default);
        let mut problem = NoAddress::NotFound;
        for i in order {
            match ask(&BROWSERS[i]) {
                Ok(url) => {
                    *LAST.lock().unwrap() = Some(i);
                    return Ok(url);
                }
                Err(NoAddress::NotAllowed) => problem = NoAddress::NotAllowed,
                Err(_) => {}
            }
        }
        *LAST.lock().unwrap() = None;
        Err(problem)
    }

    /// macOS gives no cheap way to tell which window sits right behind this
    /// one, so this always says "maybe".
    pub fn front_window() -> Option<String> {
        Some(String::new())
    }

    /// For the light, asked every few seconds: only the browser that answered
    /// last, with a look at all of them now and then.
    pub fn grab_front() -> Option<String> {
        static FULL_SEARCH: Mutex<Option<Instant>> = Mutex::new(None);
        let last = *LAST.lock().unwrap();
        let recent = FULL_SEARCH.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(if last.is_some() { 60 } else { 20 }));
        if recent {
            return last.and_then(|i| ask(&BROWSERS[i]).ok());
        }
        *FULL_SEARCH.lock().unwrap() = Some(Instant::now());
        grab().ok()
    }
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::mem::ManuallyDrop;

    use super::{covered_share, Bounds, NoAddress, MOST_COVERED};
    use uiautomation::patterns::UIValuePattern;
    use uiautomation::types::{ControlType, Handle};
    use uiautomation::{UIAutomation, UIElement, UITreeWalker};

    #[link(name = "user32")]
    extern "system" {
        fn GetTopWindow(hwnd: isize) -> isize;
        fn GetWindow(hwnd: isize, cmd: u32) -> isize;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn GetClassNameW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn GetWindowTextLengthW(hwnd: isize) -> i32;
        fn GetWindowTextW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
        fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
    }
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmGetWindowAttribute(hwnd: isize, attr: u32, value: *mut core::ffi::c_void, size: u32) -> i32;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: i32 = 0x80;
    const WS_EX_TOPMOST: i32 = 0x8;
    const WS_EX_TRANSPARENT: i32 = 0x20;
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    const DWMWA_CLOAKED: u32 = 14;
    const GW_HWNDNEXT: u32 = 2;

    /// Window classes used by Chromium-family browsers and by Firefox.
    const BROWSER_CLASSES: &[&str] = &["Chrome_WidgetWin_1", "MozillaWindowClass"];

    /// Words found in the address bar's accessible name in common display languages.
    const ADDRESS_WORDS: &[&str] = &[
        "address", "url", "search", "location", "地址", "网址", "網址", "搜索", "搜尋", "アドレス", "検索",
        "주소", "검색", "adresse", "recherche", "suche", "dirección", "búsqueda", "indirizzo", "ricerca",
        "endereço", "pesquisa", "адрес", "поиск", "adres", "arama",
    ];

    fn class_name(hwnd: isize) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn looks_like_url(s: &str) -> bool {
        let s = s.trim().to_lowercase();
        if s.contains(' ') || s.len() < 4 {
            return false;
        }
        s.starts_with("http://") || s.starts_with("https://") || s.split('/').next().map(|h| h.contains('.')).unwrap_or(false)
    }

    /// What a text box holds; an error means it is gone or isn't one.
    fn value_of(el: &UIElement) -> uiautomation::Result<String> {
        el.get_pattern::<UIValuePattern>()?.get_value()
    }

    /// The address bar under `root`, and the address in it. With `skip_page` the
    /// web page itself is not entered, which keeps this fast: a page can hold
    /// thousands of elements.
    ///
    /// Best is a text box whose name says it is the address bar, and the search
    /// ends there; otherwise any text box that holds something like an address.
    fn find_address(walker: &UITreeWalker, root: &UIElement, skip_page: bool, max_nodes: usize) -> Option<Found> {
        let mut second_best: Option<Found> = None;
        let mut queue: VecDeque<(UIElement, u32)> = VecDeque::new();
        queue.push_back((root.clone(), 0));
        let mut visited = 0;
        while let Some((el, depth)) = queue.pop_front() {
            visited += 1;
            if visited > max_nodes {
                break;
            }
            let Ok(kind) = el.get_control_type() else { continue };
            if skip_page && depth > 0 && kind == ControlType::Document {
                continue;
            }
            if kind == ControlType::Edit {
                if let Some(address) = value_of(&el).ok().filter(|v| looks_like_url(v)) {
                    let name = el.get_name().unwrap_or_default().to_lowercase();
                    let named = ADDRESS_WORDS.iter().any(|w| name.contains(w));
                    let found = Found { bar: el.clone(), named, address };
                    if named {
                        return Some(found);
                    }
                    second_best.get_or_insert(found);
                }
            }
            if depth >= 25 {
                continue;
            }
            let mut child = walker.get_first_child(&el).ok();
            while let Some(c) = child {
                child = walker.get_next_sibling(&c).ok();
                queue.push_back((c, depth + 1));
            }
        }
        second_best
    }

    struct Found {
        bar: UIElement,
        named: bool,
        address: String,
    }

    struct Reader {
        automation: UIAutomation,
        walker: UITreeWalker,
        /// The address bar read last, and the window it is in: asking it again
        /// costs next to nothing, finding it takes a walk through the toolbar.
        known: Option<(isize, UIElement)>,
    }

    thread_local! {
        /// The one the light goes by, kept for as long as the app runs. Never
        /// let go of: done while its thread is ending, that can hang.
        static READER: RefCell<Option<ManuallyDrop<Reader>>> = const { RefCell::new(None) };
    }

    impl Reader {
        /// A connection to Windows' UI Automation.
        fn new() -> Option<Reader> {
            let automation = UIAutomation::new().ok()?;
            let walker = automation.get_control_view_walker().ok()?;
            Some(Reader { automation, walker, known: None })
        }

        fn find(&self, hwnd: isize, skip_page: bool, max_nodes: usize) -> Option<Found> {
            let root = self.automation.element_from_handle(Handle::from(hwnd)).ok()?;
            find_address(&self.walker, &root, skip_page, max_nodes)
        }

        /// The address in the address bar of the frontmost browser that can be
        /// seen. Never looks inside the page: a link in some text box there is
        /// not the page's own address.
        fn front(&mut self) -> Option<String> {
            for hwnd in seen_browsers() {
                if let Some((_, bar)) = self.known.as_ref().filter(|k| k.0 == hwnd) {
                    // Whatever it holds now is the answer: a new, empty tab has
                    // no address, and that is no reason to search again.
                    match value_of(bar) {
                        Ok(value) if looks_like_url(&value) => return Some(value),
                        Ok(_) => continue,
                        Err(_) => self.known = None,
                    }
                }
                if let Some(found) = self.find(hwnd, true, 3000) {
                    if found.named {
                        self.known = Some((hwnd, found.bar));
                    }
                    return Some(found.address);
                }
            }
            None
        }
    }

    /// A program's window that is on screen: with a title, not this app's own,
    /// not a helper window, and not an overlay that clicks fall through.
    fn on_screen(hwnd: isize) -> bool {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || GetWindowTextLengthW(hwnd) == 0 {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() || extended_style(hwnd) & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT) != 0 {
                return false;
            }
            // Store apps and other virtual desktops keep "cloaked" windows around.
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            cloaked == 0
        }
    }

    fn extended_style(hwnd: isize) -> i32 {
        unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) }
    }

    /// Where a window is on screen, without its invisible borders.
    fn bounds(hwnd: isize) -> Option<Bounds> {
        let mut r = [0i32; 4];
        let failed = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, r.as_mut_ptr() as *mut _, 16) };
        (failed == 0).then_some(r)
    }

    fn title(hwnd: isize) -> String {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    /// Browser windows that can be seen, frontmost first: no other program
    /// covers more than a sliver of them. Which window was clicked last does
    /// not matter, and this app's own window doesn't count as covering.
    /// (Many other programs are built like a browser and end up here too; they
    /// have no address bar, so nothing is read from them.)
    fn seen_browsers() -> Vec<isize> {
        let mut found = Vec::new();
        let mut above: Vec<Bounds> = Vec::new();
        let mut hwnd = unsafe { GetTopWindow(0) };
        while hwnd != 0 {
            if on_screen(hwnd) {
                if let Some(place) = bounds(hwnd) {
                    // (always on top: a video popped out of its page, not the browser)
                    let popped_out = extended_style(hwnd) & WS_EX_TOPMOST != 0;
                    if !popped_out
                        && BROWSER_CLASSES.contains(&class_name(hwnd).as_str())
                        && covered_share(place, &above) <= MOST_COVERED
                    {
                        found.push(hwnd);
                    }
                    above.push(place);
                }
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        found
    }

    /// Changes when a browser is covered or uncovered, or turns to another tab.
    pub fn front_window() -> Option<String> {
        let seen: Vec<String> = seen_browsers().into_iter().map(|h| format!("{h} {}", title(h))).collect();
        (!seen.is_empty()).then(|| seen.join("\n"))
    }

    /// The page the Grab button's light goes by.
    pub fn grab_front() -> Option<String> {
        READER.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(ManuallyDrop::new(Reader::new()?));
            }
            slot.as_mut()?.front()
        })
    }

    /// The page the light goes by, if a browser can be seen; otherwise the
    /// frontmost browser window there is, however well hidden.
    pub fn grab() -> Result<String, NoAddress> {
        let mut reader = Reader::new().ok_or(NoAddress::NotFound)?;
        if let Some(address) = reader.front() {
            return Ok(address);
        }
        let mut windows = Vec::new();
        let mut hwnd = unsafe { GetTopWindow(0) };
        while hwnd != 0 {
            if on_screen(hwnd) && BROWSER_CLASSES.contains(&class_name(hwnd).as_str()) {
                windows.push(hwnd);
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        // Address bars first, in all of them: many other programs are built like
        // a browser, and hold text that looks like an address inside.
        let bars = windows.iter().find_map(|&w| reader.find(w, true, 3000));
        bars.or_else(|| windows.iter().find_map(|&w| reader.find(w, false, 8000)))
            .map(|found| found.address)
            .ok_or(NoAddress::NotFound)
    }
}
