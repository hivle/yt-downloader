//! "Grab from browser": reads the address of the browser tab behind the app.
//! Windows uses UI Automation, macOS asks the browser through AppleScript.
//! Linux has no dependable way to do this, so the button is hidden there.

pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// The address shown in the topmost browser window, if one can be read.
pub fn grab_url() -> Option<String> {
    imp::grab().map(|raw| {
        let raw = raw.trim().to_string();
        if raw.starts_with("http://") || raw.starts_with("https://") {
            raw
        } else {
            format!("https://{raw}")
        }
    })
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
    ("facebook.com", &["watch", "/videos/", "reel/"]),
    ("fb.watch", &[""]),
    ("instagram.com", &["reel/", "reels/", "p/", "tv/"]),
    ("reddit.com", &["/comments/"]),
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
    let file = path.split(['?', '#']).next().unwrap_or("");
    if [".mp4", ".webm", ".mkv", ".mov", ".m3u8", ".mp3", ".m4a", ".flac"].iter().any(|e| file.ends_with(e)) {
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
    pub fn grab() -> Option<String> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;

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

    fn ask(app: &str, expr: &str) -> Option<String> {
        let script = format!(
            "if application \"{app}\" is running then\n tell application \"{app}\" to return {expr}\nend if"
        );
        let out = Command::new("osascript").args(["-e", &script]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && text.starts_with("http")).then_some(text)
    }

    pub fn grab() -> Option<String> {
        // Try the default browser first, then any other browser that is running.
        let default = crate::tools::default_browser();
        let mut order: Vec<&(&str, &str, &str)> = BROWSERS.iter().collect();
        order.sort_by_key(|b| Some(b.0) != default);
        order.into_iter().find_map(|(_, app, expr)| ask(app, expr))
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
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
    }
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

    fn value_of(el: &UIElement) -> Option<String> {
        let value = el.get_pattern::<UIValuePattern>().ok()?.get_value().ok()?;
        (!value.trim().is_empty()).then_some(value)
    }

    /// Collects text boxes under `root`. With `skip_page` the web page itself is not
    /// entered, which keeps this fast: a page can hold thousands of elements.
    fn collect_edits(walker: &UITreeWalker, root: &UIElement, skip_page: bool, max_nodes: usize) -> Vec<UIElement> {
        let mut edits = Vec::new();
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
                edits.push(el.clone());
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
        edits
    }

    fn pick_address(edits: &[UIElement]) -> Option<String> {
        // First a text box whose name says it is the address bar, then any text
        // box whose content already looks like a web address.
        for el in edits {
            let name = el.get_name().unwrap_or_default().to_lowercase();
            if ADDRESS_WORDS.iter().any(|w| name.contains(w)) {
                if let Some(v) = value_of(el) {
                    return Some(v);
                }
            }
        }
        edits.iter().filter_map(value_of).find(|v| looks_like_url(v))
    }

    pub fn grab() -> Option<String> {
        let automation = UIAutomation::new().ok()?;
        let walker = automation.get_control_view_walker().ok()?;

        // Walk windows from the front of the screen to the back.
        let mut hwnd = unsafe { GetTopWindow(0) };
        while hwnd != 0 {
            let visible = unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
            if visible && BROWSER_CLASSES.contains(&class_name(hwnd).as_str()) {
                if let Ok(root) = automation.element_from_handle(Handle::from(hwnd)) {
                    let found = pick_address(&collect_edits(&walker, &root, true, 3000))
                        .or_else(|| pick_address(&collect_edits(&walker, &root, false, 8000)));
                    if found.is_some() {
                        return found;
                    }
                }
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        None
    }
}
