# YT Downloader

A small desktop app for downloading videos and audio from YouTube and the other
sites [yt-dlp](https://github.com/yt-dlp/yt-dlp) supports. It runs on Windows,
macOS and Linux.

| Windows | macOS |
|---|---|
| ![YT Downloader on Windows](docs/rust/windows.png) | ![YT Downloader on macOS](docs/rust/macos.png) |

## Install

There is no installer. Download the file for your system, then run it. On first
launch the app downloads yt-dlp and ffmpeg by itself, so it needs an internet
connection.

### Windows (10 or 11, 64-bit)

1. Download **[YtDownloader.exe](https://github.com/hivle/yt-downloader/releases/latest/download/YtDownloader.exe)**.
2. Put it wherever you like (for example your Desktop) and double-click it.
3. Windows may show a blue **"Windows protected your PC"** box, because the app
   is not code-signed. Click **More info**, then **Run anyway**.

To keep it handy, right-click the exe and choose **Pin to taskbar**.

### macOS (Apple-chip Macs: M1 and newer)

1. Download **[YtDownloader-macOS.zip](https://github.com/hivle/yt-downloader/releases/latest/download/YtDownloader-macOS.zip)**.
2. Double-click the zip to unpack it, then drag **YT Downloader** into your
   **Applications** folder.
3. Open it. macOS will refuse the first time, because the app is not signed with
   an Apple developer account.
4. Open **System Settings → Privacy & Security**, scroll down to the message
   about YT Downloader, and click **Open Anyway**. You only do this once.

The first time you press **Grab from browser**, macOS asks whether the app may
control your browser. Allow it, or that button can't read the page address.

Intel Macs don't have a ready-made download yet. See *Build it yourself* below.

### Linux (64-bit, x86)

1. Download **[YtDownloader-Linux.tar.gz](https://github.com/hivle/yt-downloader/releases/latest/download/YtDownloader-Linux.tar.gz)**.
2. Unpack and run it:

   ```sh
   tar -xzf YtDownloader-Linux.tar.gz
   ./yt-downloader
   ```

If your system already has `ffmpeg` installed, the app uses that copy and
skips its own download.

The first time it runs, the app adds itself to your applications menu with its
icon, so your dock and taskbar show the logo. The program file itself will still
show a generic icon in the file manager, because Linux program files can't carry
one. If you move the program, run it once from the new place and the menu entry
follows.

## Using it

1. **Give it a link.** Any of these works:
   - Copy a video link. The **Download** button lights up and reads
     **Download from clipboard**; press it.
   - Paste or type a link into the link bar and press **Download** or Enter.
   - On Windows and macOS, open the video in your browser and press
     **Grab from browser**.
2. **Find the file.** On a finished download, click its picture to play it, or
   the folder icon to show it in its folder.

The Download button is grey when there is nothing to download, and its words
say what it is about to do: *Download*, *Download playlist*, *Download
channel*, *Download 3 links*.

It lights up for a copied link only when there is a video behind it, and shows
the title and picture of that video underneath. *Grab from browser* does the same
for the page in your browser.

- **YouTube:** the app asks YouTube for the title and picture of the video. That
  is one small request, without your login. A deleted video leaves the button grey.
- **Other sites:** yt-dlp can tell from the address whether it is a site with
  videos. If so, the app looks whether that very page has one, which takes a few
  seconds. If the site wants a login first, the button lights up too, and the
  app asks about signing in when you press it.
- **Any other link** is never opened, and the button stays grey. To try such a
  link anyway, paste it into the box.

To know whether a link has been copied, the app looks at the clipboard about once
a second while the link bar is empty. Nothing from the clipboard is saved. Once a
copied link has been downloaded, the button stops offering it, until you copy
something else or pick another quality.

Each download gets its own row with the video's picture and a progress bar. Two
to four run at once and the rest wait their turn. The list is still there the
next time you open the app, until you clear it.

**Several links at once:** paste them all into the link bar (or copy them all
and press the button). Repeated links are downloaded once, and anything that
isn't a link is ignored. Channel links are left out of a bulk download;
download a channel on its own so the app can ask first.

**Playlists:** a playlist link asks "Download this whole playlist?" first. A
link to one video inside a playlist asks whether you want the whole playlist
or just that video. Videos in it that are private or gone are skipped; the
finished row says how many. A playlist is saved into its own folder, named after the
playlist, inside your save folder.

### What the icons do

Rest the pointer on any icon and a small label says what it does.

| Where | Icon | What it does |
|---|---|---|
| Top right | Pin | Keeps the window above other windows |
| Top right | Arrows pointing inward | Mini mode: a small strip that stays on top |
| Beside the link bar | The current quality, e.g. `1080p` | Opens the quality list |
| Beside the link bar | Music note | Audio only, on or off |
| Beside the link bar | Sliders | Opens settings |
| On a finished download | Its picture | Plays the file |
| On a finished download | Folder | Shows the file in its folder |
| On a failed or cancelled download | Round arrow | Tries it again, with the save folder and Sign in as they are now. Clicking a red message shows the full error |
| On a finished download | Cross | Removes it from the list. It asks first, with a tick box to also delete the file. That delete is permanent: the file does not go to the recycle bin |
| On a running download | Square | Cancels it and deletes its unfinished files |
| Top of the list | Lines with a cross | Clears the list after asking (keeps the files) |

A finished download shows what was saved and how big it is, for example
`1080p · 34 MB`. In a pop-up, Enter presses the main button and Esc cancels.

### Settings

- **Quality** is chosen from the label beside the link bar, not in settings. It
  offers a short list: *Premium* (marked "sign-in required"), *Best*, *Medium*
  (1080p) and *Low* (480p). **All resolutions…** at the bottom of the list
  switches to every resolution from 360p to 4K. A video that doesn't have the
  chosen resolution gets the best it offers below that. For a vertical video,
  such as a Short, 1080p means 1080x1920.
- **Premium** takes the highest resolution and, where YouTube has one, the
  sharper version it keeps for Premium members. It requires being signed in to
  a YouTube Premium account in your browser. If the app finds no such login it
  stops and explains why, and offers the best regular quality instead.
- **Audio only.** The music-note icon beside the link bar switches to
  audio. The list then offers the best available audio in its original format,
  M4A without conversion, or MP3 at 320, 192 or 128 kbps.
- **Save to.** The folder downloads go to. The folder icon changes it.
- **Sign in.** A tick box, off to begin with. While it is off the app never
  touches your browser logins; if a video turns out to need one
  (age-restricted, private, members-only), a pop-up explains why and offers to
  turn Sign in on and retry. While it is on, the app retries such videos by
  itself using the site logins saved in the browsers on your computer, your
  default browser first.
  For YouTube this needs a helper program, [Deno](https://deno.com), which the
  app downloads once (about 40 MB) the first time a login is used.

### Good to know

- **Channels.** A channel link asks before downloading every video on it.
- **The quality is part of the file name**, for example `Title [id] 1080p.mp4`
  or `Title [id] 320k.mp3`. Downloading the same video again at a different
  quality makes a second file. Downloading it again at the same quality is
  skipped, because that file already exists.
- **Grab from browser glows** on Windows when you can see a browser on screen
  and it is on a page with a video. With another program covering more than a
  small part of the browser, another tab open, or a video you have already
  downloaded at the chosen quality since starting the app, it stays dark.
  Pressing it still works. YouTube video pages light it at once. On other
  known video sites (Vimeo, Twitch, TikTok, X, Reddit and so on) the app first
  asks yt-dlp, without downloading, whether that page really has a video; this
  happens once per page and only for those sites, never for ordinary browsing.
  To do all this the app looks at your browser's address bar every couple of
  seconds while its window is open and not minimized. The address is not saved.
  The button stays dark on sites it doesn't know, even where a download would
  work; pressing it still tries.
- **A notice when downloads end**, if the window is hidden or minimized at the
  time: one notice once everything has finished, not one per download.
- **The window comes back as you left it:** same size, same place, and in mini
  mode if that was on.
- **Closing with downloads running** stops them. They are still in the list the
  next time, and the round arrow goes on where each one stopped.
- **Unfinished downloads** are kept in a hidden folder, `.ytd`, inside
  your save folder. A file appears in the save folder itself only when it is
  complete, and the hidden folder goes away when nothing is unfinished.
- **Only one copy runs at a time.** Starting the app again brings the one that is
  already running to the front.
- **Hiding instead of closing.** On Windows, the minimize button hides the app
  to the system tray; click the tray icon to bring it back, and close still
  quits. On macOS, the red close button hides the app to an icon in the menu
  bar; click that icon for Show and Quit. The very first time, a system notice
  says where the window went. Downloads keep running.
- **Dragging a link onto the window does not work.** Copy the link and press
  Download, or use Grab from browser.
- **Grab from browser is not available on Linux.**

## Updates

- **The app** tells you when a newer version exists and never installs one by
  itself. On Windows and Linux, pressing **Update now** installs it and offers a
  restart. On macOS the button opens the download page.
- **yt-dlp** updates itself automatically (checked once a day), because
  downloads stop working when it falls behind.

## Where things are stored

| | Windows | macOS | Linux |
|---|---|---|---|
| Downloads (default) | `Videos\YouTube` | `~/Movies/YouTube` | `~/Videos/YouTube` |
| yt-dlp, ffmpeg, Deno, settings, downloads list and its pictures, log | `%LOCALAPPDATA%\YtDownloader` | `~/Library/Application Support/YtDownloader` | `~/.local/share/YtDownloader` |

## Uninstalling

Open settings (the sliders icon) and press **Uninstall** at the end of the
Version row. After you confirm, the app removes itself and everything it put
on the computer: yt-dlp, ffmpeg, your settings, the downloads list and, on
Linux, its launcher and icon. Your downloaded videos are kept.

To do it by hand instead, delete the app file and the second folder in the
table above. On Linux, also delete
`~/.local/share/applications/yt-downloader.desktop` and
`~/.local/share/icons/hicolor/256x256/apps/yt-downloader.png`.

## Build it yourself

Every change to the app is built and tested for all three systems on GitHub and
published automatically under
[Releases](https://github.com/hivle/yt-downloader/releases), so you normally
don't need to. To build locally, install [Rust](https://rustup.rs) and run:

```sh
cd rust
cargo build --release
```

The program is then at `rust/target/release/yt-downloader`. On Linux, install
the font development package first (`libfontconfig1-dev` on Debian and Ubuntu).

The app is written in Rust with the [Slint](https://slint.dev) toolkit. The
original Windows-only C# version is no longer in the tree; it remains in the
git history, last present at commit `1e6dee5`.

Please only download videos you have the right to download.
