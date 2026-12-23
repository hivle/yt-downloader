//! Turns the lines yt-dlp prints while downloading into one steady progress bar.
//!
//! A normal YouTube download is two downloads, the picture and then the sound,
//! each running from 0 to 100% by itself. Shown as they come, the bar fills up,
//! drops back and fills again; here they are parts of one whole.

use std::sync::LazyLock;

use regex::Regex;

/// "[download]  12.3% of ~ 10.00MiB at  1.00MiB/s ETA 00:05 (frag 3/20)"
static KNOWN_SIZE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[download\]\s+([\d.]+)%\s+of\s+~?\s*(\S+)(?:\s+at\s+(Unknown B/s|\S+))?(?:\s+ETA\s+(\S+))?").unwrap()
});
/// "[download]    5.96MiB at    1.91MiB/s (00:00:03)"
static UNKNOWN_SIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[download\]\s+([\d.]+\w+)\s+at\s+(Unknown B/s|\S+)\s+\([\d:]+\)").unwrap());

pub struct Update {
    /// How full the bar is, 0 to 1; None leaves it where it is.
    pub bar: Option<f32>,
    pub text: String,
}

#[derive(Default)]
pub struct Progress {
    /// Position in a playlist, as (number, how many).
    item: Option<(u32, u32)>,
    /// How many files the current video is downloaded as, and how many are done.
    parts: usize,
    finished: usize,
    /// Furthest point reached for the current video: the bar never goes back.
    reached: f32,
}

impl Progress {
    /// A new video starts.
    pub fn next_video(&mut self, item: Option<(u32, u32)>) {
        self.item = item;
        self.parts = 1;
        self.finished = 0;
        self.reached = 0.0;
    }

    /// The formats it is made of, as yt-dlp names them: "137+140".
    pub fn formats(&mut self, ids: &str) {
        self.parts = ids.matches('+').count() + 1;
    }

    /// How much of the video is done when the current part is at `share`.
    fn whole(&self, share: f32) -> f32 {
        let (done, share) = (self.finished.min(self.parts.max(1)) as f32, share.clamp(0.0, 1.0));
        match self.parts {
            // The picture is by far the larger of the two.
            2 if done == 0.0 => share * 0.9,
            2 if done == 1.0 => 0.9 + share * 0.1,
            n => ((done + share) / n.max(1) as f32).min(1.0),
        }
    }

    /// The bar for the whole job: within a playlist, every video is an equal part.
    fn bar(&self) -> f32 {
        match self.item {
            Some((i, n)) if n > 0 => (i.saturating_sub(1) as f32 + self.reached) / n as f32,
            _ => self.reached,
        }
        .clamp(0.0, 1.0)
    }

    fn position(&self) -> String {
        self.item.map(|(i, n)| format!("[{i}/{n}] ")).unwrap_or_default()
    }

    /// What a line means for the row, or None if it isn't about progress.
    pub fn line(&mut self, line: &str) -> Option<Update> {
        if !line.starts_with("[download]") {
            return None;
        }
        if let Some(c) = KNOWN_SIZE.captures(line) {
            let share = c[1].parse::<f32>().unwrap_or(0.0) / 100.0;
            let speed = c.get(3).map(|m| m.as_str());
            // "100% of 10.00MiB in 00:00:05 at …": this part is complete.
            if share >= 1.0 && speed.is_none() {
                return Some(self.part_done());
            }
            self.reached = self.reached.max(self.whole(share));
            let mut text = format!("{}{:.1}%", self.position(), self.reached * 100.0);
            if let Some(speed) = speed.filter(|s| !s.starts_with("Unknown") && *s != "N/A") {
                text.push_str(&format!(" · {speed}"));
            }
            if let Some(left) = c.get(4).map(|m| m.as_str()).filter(|s| !s.starts_with("Unknown") && *s != "N/A") {
                text.push_str(&format!(" · {left} left"));
            }
            return Some(Update { bar: Some(self.bar()), text });
        }
        if let Some(c) = UNKNOWN_SIZE.captures(line) {
            let mut text = format!("{}{}", self.position(), &c[1]);
            if !c[2].starts_with("Unknown") {
                text.push_str(&format!(" · {}", &c[2]));
            }
            return Some(Update { bar: None, text });
        }
        // A part left over from an earlier try.
        line.ends_with("has already been downloaded").then(|| self.part_done())
    }

    fn part_done(&mut self) -> Update {
        self.reached = self.reached.max(self.whole(1.0));
        self.finished += 1;
        let text = if self.finished >= self.parts.max(1) {
            format!("{}Processing…", self.position())
        } else {
            format!("{}{:.1}%", self.position(), self.reached * 100.0)
        };
        Update { bar: Some(self.bar()), text }
    }
}

#[cfg(test)]
mod tests {
    use super::Progress;

    fn run(p: &mut Progress, lines: &[&str]) -> Vec<(Option<f32>, String)> {
        lines.iter().filter_map(|l| p.line(l)).map(|u| (u.bar, u.text)).collect()
    }

    #[test]
    fn picture_and_sound_are_one_bar() {
        let mut p = Progress::default();
        p.next_video(None);
        p.formats("137+140");
        let seen = run(
            &mut p,
            &[
                "[download]   0.0% of   19.07MiB at  Unknown B/s ETA Unknown",
                "[download]  50.0% of   19.07MiB at    2.00MiB/s ETA 00:05",
                "[download] 100.0% of   19.07MiB at    2.00MiB/s ETA 00:00",
                "[download] 100% of   19.07MiB in 00:00:10 at 1.90MiB/s",
                "[download]   0.0% of    1.00MiB at    1.00MiB/s ETA 00:01",
                "[download]  50.0% of    1.00MiB at    1.00MiB/s ETA 00:00",
                "[download] 100% of    1.00MiB in 00:00:01 at 1.00MiB/s",
            ],
        );
        let bars: Vec<f32> = seen.iter().map(|s| s.0.unwrap()).collect();
        assert!(bars.windows(2).all(|w| w[1] >= w[0]), "never goes back: {bars:?}");
        assert!((bars[1] - 0.45).abs() < 0.001 && (bars[3] - 0.9).abs() < 0.001 && bars[6] == 1.0, "{bars:?}");
        assert_eq!(seen[0].1, "0.0%", "nothing is said about an unknown speed");
        assert_eq!(seen[1].1, "45.0% · 2.00MiB/s · 00:05 left");
        assert_eq!(seen[3].1, "90.0%");
        assert_eq!(seen[6].1, "Processing…");
    }

    #[test]
    fn a_playlist_fills_one_bar() {
        let mut p = Progress::default();
        p.next_video(Some((3, 4)));
        let seen = run(&mut p, &["[download]  50.0% of ~  19.07MiB at    2.00MiB/s ETA 00:05 (frag 3/20)"]);
        assert!((seen[0].0.unwrap() - 0.625).abs() < 0.001);
        assert_eq!(seen[0].1, "[3/4] 50.0% · 2.00MiB/s · 00:05 left");
    }

    #[test]
    fn unknown_sizes_and_other_lines() {
        let mut p = Progress::default();
        p.next_video(None);
        let seen = run(&mut p, &["[download]    5.96MiB at    1.91MiB/s (00:00:03)", "[download]    1.00KiB at  Unknown B/s (00:00:00)"]);
        assert_eq!(seen, vec![(None, "5.96MiB · 1.91MiB/s".into()), (None, "1.00KiB".into())]);
        assert!(p.line("[Merger] Merging formats into \"a.mp4\"").is_none());
        assert!(p.line("[download] Destination: a.mp4").is_none());
        assert_eq!(p.line("[download] a.mp4 has already been downloaded").unwrap().text, "Processing…");
    }
}
