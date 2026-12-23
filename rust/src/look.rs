//! What is behind a link, found out before anything is downloaded: whether there
//! is a video, and its title and picture. Used for the light of the Download and
//! Grab buttons and for what is shown under them.

use serde::Deserialize;
use slint::{Rgb8Pixel, SharedPixelBuffer};

use crate::tools;

pub type Picture = SharedPixelBuffer<Rgb8Pixel>;

#[derive(Clone, Default)]
pub struct Look {
    /// False only if it is known that there is nothing to download.
    pub video: bool,
    /// Empty if there is a video but nothing more could be learned about it.
    pub title: String,
    /// Its length, or who made it.
    pub detail: String,
    pub picture: Option<Picture>,
    /// Whether that is the answer for good. If the connection was away, say, it
    /// is worth asking again later.
    pub settled: bool,
}

/// Fetches a picture and shrinks it to what a row shows (72 x 44, doubled for
/// sharp screens): a few kilobytes in memory instead of the full picture.
pub fn fetch_picture(url: &str) -> Result<image::RgbImage, Box<dyn std::error::Error + Send + Sync>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    tools::agent(true).get(url).call()?.into_reader().take(4_000_000).read_to_end(&mut bytes)?;
    Ok(image::load_from_memory(&bytes)?.resize_to_fill(144, 88, image::imageops::FilterType::Triangle).to_rgb8())
}

pub fn picture(url: &str) -> Option<Picture> {
    let small = fetch_picture(url).ok()?;
    Some(SharedPixelBuffer::clone_from_slice(small.as_raw(), small.width(), small.height()))
}

/// YouTube's own small service for this. One short request without any login, so
/// it can be asked about every video that comes along; yt-dlp would take seconds
/// of work for each. `id` is the video's, or None for a playlist's `url`.
pub fn at_youtube(id: Option<&str>, url: &str) -> Look {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default)]
        title: String,
        #[serde(default)]
        author_name: String,
        #[serde(default)]
        thumbnail_url: String,
    }
    // (tests put a stand-in here)
    let service = std::env::var("YTD_OEMBED")
        .ok()
        .filter(|_| cfg!(debug_assertions))
        .unwrap_or_else(|| "https://www.youtube.com/oembed".into());
    let link = id.map_or_else(|| url.to_string(), |id| format!("https://www.youtube.com/watch?v={id}"));
    match tools::agent(true).get(&service).query("url", &link).query("format", "json").call() {
        Ok(answer) => match answer.into_string().ok().and_then(|t| serde_json::from_str::<Answer>(&t).ok()) {
            Some(a) => Look { video: true, picture: picture(&a.thumbnail_url), title: a.title, detail: a.author_name, settled: true },
            None => Look { video: true, ..Look::default() },
        },
        // No such video, or not any more. Of lists it says so even for those that
        // are there: a channel's, or one's own "Watch later".
        Err(ureq::Error::Status(400 | 404, _)) => Look { video: id.is_none(), settled: true, ..Look::default() },
        // Private, or not to be shown on other pages, which says nothing about
        // downloading; or no connection.
        Err(_) => Look { video: true, ..Look::default() },
    }
}

/// The name of the file a direct link leads to.
pub fn at_file(url: &str) -> Look {
    let name = url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
    Look { video: true, title: percent_decoded(name), settled: true, ..Look::default() }
}

fn percent_decoded(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = after.get(..2).filter(|_| first == b'%').and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// How yt-dlp is asked to describe a page, and how its answer is read.
pub const DESCRIBE: &str = "YTDL_LOOK::%(.{title,playlist_title,duration_string,uploader,thumbnail})j";

pub fn from_ytdlp(answer: &str) -> Option<Look> {
    #[derive(Deserialize)]
    #[serde(default)]
    #[derive(Default)]
    struct Answer {
        title: Option<String>,
        playlist_title: Option<String>,
        duration_string: Option<String>,
        uploader: Option<String>,
        thumbnail: Option<String>,
    }
    let a: Answer = serde_json::from_str(answer.lines().find_map(|l| l.strip_prefix("YTDL_LOOK::"))?).unwrap_or_default();
    // Of a playlist or channel only the first video was looked at, but it is all
    // of it that would be downloaded.
    let list = a.playlist_title.filter(|t| !t.is_empty());
    let detail = if list.is_some() { Some("Playlist".into()) } else { a.duration_string.or(a.uploader) };
    Some(Look {
        video: true,
        title: list.or(a.title).unwrap_or_default(),
        detail: detail.unwrap_or_default(),
        picture: a.thumbnail.filter(|t| t.starts_with("http")).and_then(|t| picture(&t)),
        settled: true,
    })
}

/// A link as it is shown while its title isn't known.
pub fn short_address(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |p| p.1);
    rest.strip_prefix("www.").unwrap_or(rest).trim_end_matches('/').into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_called_by_its_name() {
        assert_eq!(at_file("https://a.example/x/My%20film%20%E6%97%A5.mp4?token=1").title, "My film 日.mp4");
        assert_eq!(percent_decoded("100%"), "100%");
        assert_eq!(percent_decoded("%zz%4"), "%zz%4");
    }

    #[test]
    fn reads_what_ytdlp_says_of_a_page() {
        let look = from_ytdlp("WARNING: x\nYTDL_LOOK::{\"title\": \"A :: title\", \"duration_string\": \"1:02\", \"uploader\": \"B\"}\n").unwrap();
        assert_eq!((look.title.as_str(), look.detail.as_str(), look.video), ("A :: title", "1:02", true));
        let list = from_ytdlp("YTDL_LOOK::{\"title\": \"First song\", \"playlist_title\": \"My set\", \"uploader\": null}").unwrap();
        assert_eq!((list.title.as_str(), list.detail.as_str()), ("My set", "Playlist"));
        assert_eq!(short_address("https://www.a.example/b/"), "a.example/b");
        assert!(from_ytdlp("").is_none());
    }
}
