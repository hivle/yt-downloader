# YT Downloader

A small Windows app for downloading videos from YouTube and the other sites
[yt-dlp](https://github.com/yt-dlp/yt-dlp) supports.

![YT Downloader main window](docs/screenshot.png)

## Download

**[Download YtDownloader.exe](https://github.com/hivle/yt-downloader/releases/latest/download/YtDownloader.exe)**
(Windows 10/11, 64-bit)

There is nothing to install. Double-click the exe. On first launch it downloads
yt-dlp and ffmpeg by itself, and it keeps yt-dlp up to date afterwards.

Windows may show a "Windows protected your PC" box because the exe is not
code-signed. Choose **More info → Run anyway**.

## Features

- **Paste, drop or grab a link.** Paste a URL, drag a link onto the window, or
  click **Grab from browser** to take the address of the browser tab behind the app.
- **Several downloads at once**, each with its own progress bar and Cancel button.
  Extra downloads wait in a queue.
- **Playlists and channels.** The app asks before downloading more than one video.
- **Quality choice** from 360p up to the best available, plus audio-only M4A or MP3.
- **Sign-in for restricted videos.** Pick the browser you are signed in to and the
  app uses that login for age-restricted or private videos.
- **Mini mode.** A small always-on-top strip with just the grab button and progress.

## Where things are stored

| What | Where |
|---|---|
| Downloaded videos | `Videos\YouTube` in your user folder (changeable in the app) |
| yt-dlp and ffmpeg | `%LOCALAPPDATA%\YtDownloader` |

## Building it yourself

Every push builds the exe on GitHub and publishes it under
[Releases](https://github.com/hivle/yt-downloader/releases), so you don't need to
build locally. If you want to, install the .NET 8 SDK and run `publish.bat`; the
exe ends up in `dist\`.

Please only download videos you have the right to download.
