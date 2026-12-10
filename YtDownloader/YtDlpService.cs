using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;

namespace YtDownloader;

public record DownloadRequest(
    string Url,
    string OutputDir,
    string Quality,
    string? AudioFormat,   // null = video; "mp3" or "m4a" = audio only
    bool Playlist,
    string? Browser);

public record MediaInfo(
    int? Index,
    int? Count,
    string? PlaylistTitle,
    string Title);

public record ProgressInfo(
    double Percent,
    string Speed,
    string? Eta,
    int? Item = null,
    int? Total = null);

public static class YtDlpService
{
    private static readonly string AppDir = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "YtDownloader");

    private static string YtDlpDir => Path.Combine(AppDir, "yt-dlp");
    private static string YtDlpVersionFile => Path.Combine(YtDlpDir, "VERSION.txt");
    private static string UpdateStampFile => Path.Combine(AppDir, "last-update-check.txt");
    private static string LegacyYtDlpExe => Path.Combine(AppDir, "yt-dlp.exe");

    // Unpacked ("onedir") build of yt-dlp. The single-file yt-dlp.exe re-extracts
    // its whole Python runtime to %TEMP% on every run, which is slow on weak PCs.
    public static string YtDlpPath => Path.Combine(YtDlpDir, "yt-dlp.exe");
    public static string LocalFfmpegPath => Path.Combine(AppDir, "ffmpeg.exe");

    private const string LatestZipUrl =
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_win.zip";

    public static string? InstalledYtDlpVersion()
    {
        try { return File.Exists(YtDlpVersionFile) ? File.ReadAllText(YtDlpVersionFile).Trim() : null; }
        catch { return null; }
    }

    public static async Task EnsureYtDlpAsync(Action<string> log, CancellationToken ct)
    {
        Directory.CreateDirectory(AppDir);
        var current = File.Exists(YtDlpPath) ? InstalledYtDlpVersion() ?? "unknown" : null;

        // Once a day is plenty, and keeps every other launch fast and offline-friendly.
        if (current is not null && CheckedRecently())
        {
            log($"yt-dlp {current} (already checked for updates today).");
            return;
        }

        string? latest = null;
        try { latest = await GetLatestTagAsync(ct); }
        catch (OperationCanceledException) { throw; }
        catch (Exception ex) { log("Update check failed: " + ex.Message); }

        if (current is null)
        {
            log("Downloading yt-dlp…");
            await InstallYtDlpAsync(latest, log, ct);
        }
        else if (latest is not null && !string.Equals(current, latest, StringComparison.OrdinalIgnoreCase))
        {
            log($"Updating yt-dlp {current} → {latest}…");
            try { await InstallYtDlpAsync(latest, log, ct); }
            catch (OperationCanceledException) { throw; }
            catch (Exception ex) { log($"yt-dlp update failed ({ex.Message}); keeping {current}."); }
        }
        else
        {
            log($"yt-dlp {current} is up to date.");
        }

        if (latest is not null) MarkChecked();
        // Remove the single-file build that earlier versions of this app used.
        try { if (File.Exists(LegacyYtDlpExe)) File.Delete(LegacyYtDlpExe); } catch { }
    }

    private static bool CheckedRecently()
    {
        try
        {
            return File.Exists(UpdateStampFile)
                && DateTime.UtcNow - File.GetLastWriteTimeUtc(UpdateStampFile) < TimeSpan.FromHours(24);
        }
        catch { return false; }
    }

    private static void MarkChecked()
    {
        try { File.WriteAllText(UpdateStampFile, DateTime.UtcNow.ToString("o")); } catch { }
    }

    private static HttpClient NewHttp(TimeSpan timeout, bool followRedirects = true)
    {
        var http = new HttpClient(new HttpClientHandler { AllowAutoRedirect = followRedirects })
        {
            Timeout = timeout,
        };
        http.DefaultRequestHeaders.UserAgent.Add(new ProductInfoHeaderValue("YtDownloader", "1.0"));
        return http;
    }

    // Read the version from GitHub's "latest release" redirect: one tiny request,
    // and not subject to the API's 60-requests-per-hour anonymous limit.
    private static async Task<string> GetLatestTagAsync(CancellationToken ct)
    {
        using var http = NewHttp(TimeSpan.FromSeconds(15), followRedirects: false);
        using var req = new HttpRequestMessage(HttpMethod.Head, LatestZipUrl);
        using var resp = await http.SendAsync(req, ct);
        var location = resp.Headers.Location?.ToString() ?? "";
        var m = Regex.Match(location, @"/releases/download/([^/]+)/");
        if (!m.Success)
            throw new InvalidOperationException($"unexpected response from GitHub (HTTP {(int)resp.StatusCode})");
        return m.Groups[1].Value;
    }

    private static async Task InstallYtDlpAsync(string? tag, Action<string> log, CancellationToken ct)
    {
        var url = tag is null
            ? LatestZipUrl
            : $"https://github.com/yt-dlp/yt-dlp/releases/download/{tag}/yt-dlp_win.zip";
        var zipPath = Path.Combine(AppDir, "yt-dlp-download.zip");
        var stagingDir = YtDlpDir + ".new";
        var oldDir = YtDlpDir + ".old";
        try
        {
            using (var http = NewHttp(TimeSpan.FromMinutes(5)))
            using (var resp = await http.GetAsync(url, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                await using var src = await resp.Content.ReadAsStreamAsync(ct);
                await using var dst = File.Create(zipPath);
                await src.CopyToAsync(dst, ct);
            }

            if (Directory.Exists(stagingDir)) Directory.Delete(stagingDir, recursive: true);
            ZipFile.ExtractToDirectory(zipPath, stagingDir);
            if (!File.Exists(Path.Combine(stagingDir, "yt-dlp.exe")))
                throw new InvalidOperationException("yt-dlp.exe missing from the release zip");
            File.WriteAllText(Path.Combine(stagingDir, "VERSION.txt"), tag ?? "unknown");

            // Swap folders by renaming. Renaming fails cleanly (instead of half-deleting)
            // if another window is running the old copy, so the caller keeps it.
            if (Directory.Exists(oldDir)) Directory.Delete(oldDir, recursive: true);
            if (Directory.Exists(YtDlpDir)) Directory.Move(YtDlpDir, oldDir);
            try { Directory.Move(stagingDir, YtDlpDir); }
            catch
            {
                // Put the previous working copy back rather than losing it.
                if (Directory.Exists(oldDir) && !Directory.Exists(YtDlpDir))
                    Directory.Move(oldDir, YtDlpDir);
                throw;
            }
            log($"yt-dlp {tag ?? "(latest)"} installed.");
        }
        finally
        {
            try { if (File.Exists(zipPath)) File.Delete(zipPath); } catch { }
            try { if (Directory.Exists(stagingDir)) Directory.Delete(stagingDir, recursive: true); } catch { }
            try { if (Directory.Exists(oldDir)) Directory.Delete(oldDir, recursive: true); } catch { }
        }
    }

    public static async Task EnsureFfmpegAsync(Action<string> log, CancellationToken ct)
    {
        Directory.CreateDirectory(AppDir);

        var beside = Path.Combine(AppContext.BaseDirectory, "ffmpeg.exe");
        if (File.Exists(beside))
        {
            log("Using ffmpeg.exe bundled next to the app.");
            return;
        }

        if (File.Exists(LocalFfmpegPath))
        {
            var age = DateTime.UtcNow - File.GetLastWriteTimeUtc(LocalFfmpegPath);
            if (age.TotalDays < 30)
            {
                log($"ffmpeg is current ({(int)age.TotalDays}d old).");
                return;
            }
            log($"ffmpeg is {(int)age.TotalDays}d old — refreshing…");
        }
        else
        {
            log("ffmpeg not found — downloading (large, one-time)…");
        }

        const string zipUrl =
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";
        var tmpZip = Path.Combine(AppDir, "ffmpeg-download.zip");

        try
        {
            using var http = new HttpClient();
            http.DefaultRequestHeaders.UserAgent.Add(new ProductInfoHeaderValue("YtDownloader", "1.0"));
            http.Timeout = TimeSpan.FromMinutes(10);

            using (var resp = await http.GetAsync(zipUrl, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                await using var src = await resp.Content.ReadAsStreamAsync(ct);
                await using var dst = File.Create(tmpZip);
                await src.CopyToAsync(dst, ct);
            }

            log("Extracting ffmpeg.exe…");
            using (var zip = ZipFile.OpenRead(tmpZip))
            {
                var entry = zip.Entries.FirstOrDefault(e =>
                    e.FullName.EndsWith("/bin/ffmpeg.exe", StringComparison.OrdinalIgnoreCase));
                if (entry is null)
                {
                    log("Couldn't find ffmpeg.exe inside the zip — aborting update.");
                    return;
                }
                var tmpExe = LocalFfmpegPath + ".tmp";
                entry.ExtractToFile(tmpExe, overwrite: true);
                if (File.Exists(LocalFfmpegPath)) File.Delete(LocalFfmpegPath);
                File.Move(tmpExe, LocalFfmpegPath);
                // ExtractToFile stamps the zip entry's date; reset it so the
                // 30-day refresh counts from when we downloaded it.
                File.SetLastWriteTimeUtc(LocalFfmpegPath, DateTime.UtcNow);
            }
            log("ffmpeg ready.");
        }
        catch (Exception ex)
        {
            log("ffmpeg download failed: " + ex.Message);
            if (!File.Exists(LocalFfmpegPath))
                log("1080p+ merging and MP3 conversion won't work until ffmpeg is installed.");
        }
        finally
        {
            try { if (File.Exists(tmpZip)) File.Delete(tmpZip); } catch { }
        }
    }

    public static bool TryFindFfmpeg(out string path)
    {
        var beside = Path.Combine(AppContext.BaseDirectory, "ffmpeg.exe");
        if (File.Exists(beside)) { path = beside; return true; }
        if (File.Exists(LocalFfmpegPath)) { path = LocalFfmpegPath; return true; }
        var pathEnv = Environment.GetEnvironmentVariable("PATH") ?? "";
        foreach (var dir in pathEnv.Split(Path.PathSeparator))
        {
            try
            {
                var candidate = Path.Combine(dir.Trim('"'), "ffmpeg.exe");
                if (File.Exists(candidate)) { path = candidate; return true; }
            }
            catch { }
        }
        path = "";
        return false;
    }

    private static string FormatSelector(string quality, string? audioFormat)
    {
        if (audioFormat == "m4a") return "bestaudio[ext=m4a]/bestaudio/best";
        if (audioFormat is not null) return "bestaudio/best";
        if (quality == "Best") return "bestvideo*+bestaudio/best";
        var h = quality.TrimEnd('p');
        return $"bestvideo[height<={h}]+bestaudio/best[height<={h}]/best";
    }

    private static readonly Regex ProgressRegex = new(
        @"\[download\]\s+([\d.]+)%\s+of\s+~?\s*([\d.]+\w+)\s+at\s+(\S+)(?:\s+ETA\s+(\S+))?",
        RegexOptions.Compiled);

    // Final line of each file: "[download] 100% of 12.3MiB in 00:00:04 at 3MiB/s".
    private static readonly Regex FinishedRegex = new(
        @"^\[download\]\s+100(?:\.0)?%\s+of\b",
        RegexOptions.Compiled);

    private const string InfoPrefix = "YTDL_INFO::";

    public static async Task<int> DownloadAsync(
        DownloadRequest req,
        Action<MediaInfo> onInfo,
        Action<ProgressInfo> onProgress,
        Action<string> onLog,
        CancellationToken ct)
    {
        var outputTemplate = req.Playlist
            ? Path.Combine(req.OutputDir, "%(playlist_title|)s", "%(playlist_index)03d - %(title)s [%(id)s].%(ext)s")
            : Path.Combine(req.OutputDir, "%(title)s [%(id)s].%(ext)s");

        var args = new List<string>
        {
            "--newline",
            "--no-warnings",
            // On Windows, yt-dlp drops every character outside the system code page
            // from piped output (titles became "Uber 50%"). The PYTHON* variables do
            // nothing for the packaged yt-dlp; this option is what forces UTF-8.
            "--encoding", "utf-8",
            "--no-restrict-filenames",
            "--windows-filenames",
            // Emit the real (unsanitized) title and playlist position before each
            // file. --print implies --quiet, so --progress keeps the progress lines.
            "--print", "before_dl:" + InfoPrefix + "%(playlist_index|)s::%(n_entries|)s::%(playlist_title|)s::%(title)s",
            "--progress",
            // At most two progress updates per second: less UI work on slow PCs.
            "--progress-delta", "0.5",
            "-f", FormatSelector(req.Quality, req.AudioFormat),
            "-o", outputTemplate,
        };

        if (!req.Playlist) args.Add("--no-playlist");
        else args.Add("--yes-playlist");

        if (req.AudioFormat == "m4a")
        {
            // Usually already AAC/M4A, so this is a copy, not a CPU-heavy re-encode.
            args.AddRange(new[] { "-x", "--audio-format", "m4a" });
        }
        else if (req.AudioFormat is not null)
        {
            args.AddRange(new[] { "-x", "--audio-format", "mp3", "--audio-quality", "192K" });
        }
        else
        {
            // Highest allowed resolution first; at equal resolution prefer H.264/AAC,
            // which old or low-power PCs can play back smoothly (VP9/AV1 often can't).
            args.AddRange(new[] { "-S", "res,vcodec:h264,acodec:aac", "--merge-output-format", "mp4" });
        }

        if (!string.IsNullOrEmpty(req.Browser))
        {
            args.AddRange(new[] { "--cookies-from-browser", req.Browser });
        }

        if (TryFindFfmpeg(out var ffmpeg))
        {
            args.AddRange(new[] { "--ffmpeg-location", ffmpeg });
        }

        args.Add(req.Url);

        var psi = new ProcessStartInfo
        {
            FileName = YtDlpPath,
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true,
            StandardOutputEncoding = System.Text.Encoding.UTF8,
            StandardErrorEncoding = System.Text.Encoding.UTF8,
        };
        // Force the bundled Python inside yt-dlp.exe to emit UTF-8.
        // Without this, on a Chinese/Japanese/Korean Windows the default
        // codepage (GBK / Shift-JIS / EUC-KR) corrupts non-ASCII titles
        // into '?' characters before they reach our pipe.
        psi.Environment["PYTHONIOENCODING"] = "utf-8";
        psi.Environment["PYTHONUTF8"] = "1";
        foreach (var a in args) psi.ArgumentList.Add(a);

        using var proc = new Process { StartInfo = psi, EnableRaisingEvents = true };

        int? curItem = null, totalItems = null;

        proc.OutputDataReceived += (_, e) =>
        {
            if (e.Data is null) return;
            var line = e.Data;

            if (line.StartsWith(InfoPrefix, StringComparison.Ordinal))
            {
                var parts = line[InfoPrefix.Length..].Split("::", 4);
                if (parts.Length == 4)
                {
                    curItem = int.TryParse(parts[0], out var i) ? i : null;
                    totalItems = int.TryParse(parts[1], out var n) ? n : null;
                    onInfo(new MediaInfo(
                        curItem, totalItems,
                        string.IsNullOrWhiteSpace(parts[2]) ? null : parts[2].Trim(),
                        parts[3].Trim()));
                }
                return;
            }

            var m = ProgressRegex.Match(line);
            if (m.Success && double.TryParse(m.Groups[1].Value,
                System.Globalization.NumberStyles.Float,
                System.Globalization.CultureInfo.InvariantCulture,
                out var pct))
            {
                onProgress(new ProgressInfo(
                    pct,
                    m.Groups[3].Value,
                    m.Groups[4].Success ? m.Groups[4].Value : null,
                    curItem,
                    totalItems));
                return; // Per-download progress lives in the per-job UI, not the global log.
            }

            if (FinishedRegex.IsMatch(line))
                onProgress(new ProgressInfo(100, "", null, curItem, totalItems));

            onLog(line);
        };
        proc.ErrorDataReceived += (_, e) => { if (e.Data is not null) onLog(e.Data); };

        proc.Start();
        proc.BeginOutputReadLine();
        proc.BeginErrorReadLine();

        using var reg = ct.Register(() =>
        {
            try { if (!proc.HasExited) proc.Kill(entireProcessTree: true); } catch { }
        });

        await proc.WaitForExitAsync(ct);
        return proc.ExitCode;
    }
}
