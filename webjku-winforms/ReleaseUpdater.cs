using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;

namespace WebJku
{
    internal sealed class ReleaseUpdater : IDisposable
    {
        internal const string Repository = "UzuCore/wjk";
        private const int MaxArchive = 32 * 1024 * 1024;
        private static readonly string[] PackageFiles = {
            "webjku.exe", "wejksv.exe", "tools/rg.exe", "tools/safe_update.ps1",
            "third_party/ripgrep/LICENSE-MIT", "third_party/ripgrep/UNLICENSE",
            "README.md", "AI_INSTALL_GUIDE.md", "VERSION.txt", "SHA256SUMS.txt"
        };
        private readonly HttpClient _http = new HttpClient(new HttpClientHandler {
            AllowAutoRedirect = false, UseDefaultCredentials = false, UseCookies = false
        });
        internal sealed class Release
        {
            internal Version Version;
            internal Uri Url;
            internal string Hash;
            internal int Size;
        }

        public ReleaseUpdater()
        {
            _http.Timeout = Timeout.InfiniteTimeSpan;
            _http.DefaultRequestHeaders.UserAgent.ParseAdd("WebJK-Updater/1.0");
        }

        internal static string Hash(byte[] bytes)
        {
            using (var sha = SHA256.Create())
                return BitConverter.ToString(sha.ComputeHash(bytes)).Replace("-", "").ToLowerInvariant();
        }

        internal static Release ParseRelease(string json, Version current)
        {
            var info = Json.CreateSerializer().DeserializeObject(json) as Dictionary<string, object>;
            if (info == null || !info.ContainsKey("draft") || !info.ContainsKey("prerelease") ||
                !(info["draft"] is bool) || !(info["prerelease"] is bool)) throw new InvalidDataException("Invalid release metadata");
            if ((bool)info["draft"] || (bool)info["prerelease"]) return null;
            string tag = Json.Text(info, "tag_name");
            Version version;
            if (!Regex.IsMatch(tag, "^v[0-9]+[.][0-9]+[.][0-9]+$") ||
                !Version.TryParse(tag.Substring(1), out version) ||
                tag != "v" + version.ToString(3)) throw new InvalidDataException("Invalid release version");
            if (version <= new Version(current.Major, current.Minor, Math.Max(0, current.Build))) return null;
            string name = "webjku-" + version.ToString(3) + "-windows-x64.zip";
            object assets;
            if (!info.TryGetValue("assets", out assets) || !(assets is IEnumerable))
                throw new InvalidDataException("Invalid release assets");
            var matches = ((IEnumerable)assets).Cast<object>()
                .OfType<Dictionary<string, object>>().Where(a => Json.Text(a, "name") == name).ToArray();
            if (matches.Length != 1) throw new InvalidDataException("Expected exactly one update ZIP");
            var asset = matches[0];
            string digest = Json.Text(asset, "digest"), address = Json.Text(asset, "browser_download_url");
            string expected = "https://github.com/" + Repository + "/releases/download/" + tag + "/" + name;
            long size = Json.Number(asset, "size");
            if (!Regex.IsMatch(digest, "^sha256:[a-fA-F0-9]{64}$") || address != expected ||
                size <= 0 || size > MaxArchive) throw new InvalidDataException("Unverified release asset");
            return new Release { Version = version, Url = new Uri(expected),
                Hash = digest.Substring(7).ToLowerInvariant(), Size = (int)size };
        }

        private static bool AllowedDownload(Uri uri, bool metadata)
        {
            if (uri == null || uri.Scheme != "https" || uri.Port != 443 || uri.UserInfo.Length != 0) return false;
            if (metadata) return uri.Host == "api.github.com";
            return uri.Host == "github.com" || uri.Host == "release-assets.githubusercontent.com" ||
                uri.Host == "objects.githubusercontent.com" || uri.Host == "github-releases.githubusercontent.com";
        }

        private async Task<byte[]> Fetch(Uri uri, int limit, bool metadata, bool allowMissing, CancellationToken token)
        {
            for (int i = 0; i < 6; i++)
            {
                if (!AllowedDownload(uri, metadata)) throw new InvalidDataException("Unexpected update host");
                using (var response = await _http.GetAsync(uri, HttpCompletionOption.ResponseHeadersRead, token).ConfigureAwait(false))
                {
                    int status = (int)response.StatusCode;
                    if (status == 301 || status == 302 || status == 303 || status == 307 || status == 308)
                    {
                        var location = response.Headers.Location;
                        if (location == null) throw new InvalidDataException("Missing redirect");
                        uri = location.IsAbsoluteUri ? location : new Uri(uri, location);
                        continue;
                    }
                    if (allowMissing && response.StatusCode == HttpStatusCode.NotFound) return null;
                    response.EnsureSuccessStatusCode();
                    if (response.Content.Headers.ContentLength > limit) throw new InvalidDataException("Download too large");
                    using (var stream = await response.Content.ReadAsStreamAsync().ConfigureAwait(false))
                    using (var result = new MemoryStream())
                    {
                        byte[] buffer = new byte[65536];
                        int count;
                        while ((count = await stream.ReadAsync(buffer, 0, buffer.Length, token).ConfigureAwait(false)) != 0)
                        {
                            if (result.Length + count > limit) throw new InvalidDataException("Download exceeds limit");
                            result.Write(buffer, 0, count);
                        }
                        return result.ToArray();
                    }
                }
            }
            throw new InvalidDataException("Too many update redirects");
        }

        internal async Task<Release> CheckAsync(Version current)
        {
            using (var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(15)))
            {
                var bytes = await Fetch(new Uri("https://api.github.com/repos/" + Repository + "/releases/latest"),
                    1024 * 1024, true, true, timeout.Token).ConfigureAwait(false);
                return bytes == null ? null : ParseRelease(Encoding.UTF8.GetString(bytes), current);
            }
        }

        internal async Task<Dictionary<string, byte[]>> DownloadAsync(Release release)
        {
            using (var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90)))
            {
                var bytes = await Fetch(release.Url, release.Size, false, false, timeout.Token).ConfigureAwait(false);
                return await Task.Run(() => VerifyPackage(bytes, release)).ConfigureAwait(false);
            }
        }

        internal static Dictionary<string, byte[]> VerifyPackage(byte[] bytes, Release release)
        {
            if (bytes.Length != release.Size || bytes.Length > MaxArchive || Hash(bytes) != release.Hash)
                throw new InvalidDataException("Release ZIP SHA-256 mismatch");
            var files = new Dictionary<string, byte[]>(StringComparer.OrdinalIgnoreCase);
            long expanded = 0;
            using (var archive = new ZipArchive(new MemoryStream(bytes, false), ZipArchiveMode.Read))
            {
                if (archive.Entries.Count > 32) throw new InvalidDataException("Too many archive entries");
                foreach (var entry in archive.Entries)
                {
                    var name = entry.FullName.Replace('\\', '/');
                    if (name.EndsWith("/", StringComparison.Ordinal))
                    {
                        if (!PackageFiles.Any(p => p.StartsWith(name, StringComparison.Ordinal)) ||
                            entry.Length != 0) throw new InvalidDataException("Unexpected archive directory");
                        continue;
                    }
                    if (!PackageFiles.Contains(name, StringComparer.Ordinal) || files.ContainsKey(name) ||
                        entry.Length < 0 || entry.Length > MaxArchive ||
                        (expanded += entry.Length) > 2L * MaxArchive)
                        throw new InvalidDataException("Unexpected or oversized archive entry");
                    using (var input = entry.Open())
                    using (var output = new MemoryStream())
                    {
                        byte[] buffer = new byte[65536];
                        int count;
                        while ((count = input.Read(buffer, 0, buffer.Length)) != 0)
                        {
                            if (output.Length + count > entry.Length) throw new InvalidDataException("Archive size mismatch");
                            output.Write(buffer, 0, count);
                        }
                        if (output.Length != entry.Length) throw new InvalidDataException("Archive truncated");
                        files.Add(name, output.ToArray());
                    }
                }
            }
            if (files.Count != PackageFiles.Length ||
                Encoding.UTF8.GetString(files["VERSION.txt"]).Trim() != release.Version.ToString(3))
                throw new InvalidDataException("Package version or files mismatch");
            var hashes = new Dictionary<string, string>(StringComparer.Ordinal);
            foreach (var line in Encoding.UTF8.GetString(files["SHA256SUMS.txt"]).Split(new[] {'\r', '\n'}, StringSplitOptions.RemoveEmptyEntries))
            {
                var match = Regex.Match(line, "^([a-fA-F0-9]{64})\\s+(webjku[.]exe|wejksv[.]exe)$");
                if (!match.Success || hashes.ContainsKey(match.Groups[2].Value)) throw new InvalidDataException("Invalid package manifest");
                hashes.Add(match.Groups[2].Value, match.Groups[1].Value.ToLowerInvariant());
            }
            foreach (var name in new[] {"webjku.exe", "wejksv.exe"})
                if (!hashes.ContainsKey(name) || hashes[name] != Hash(files[name]))
                    throw new InvalidDataException("Executable SHA-256 mismatch");
            return files;
        }

        private static bool Same(string a, string b) =>
            string.Equals(Path.GetFullPath(a), Path.GetFullPath(b), StringComparison.OrdinalIgnoreCase);

        internal static Version DiskVersion(string file)
        {
            var info = FileVersionInfo.GetVersionInfo(file);
            return new Version(info.FileMajorPart, info.FileMinorPart, info.FileBuildPart);
        }

        internal static bool NeedsRestart(Version installed, Version loadedUi, string runningServer)
        {
            var ui = new Version(loadedUi.Major, loadedUi.Minor, Math.Max(0, loadedUi.Build));
            Version server;
            return installed > ui ||
                (Version.TryParse(runningServer, out server) && installed > server);
        }

        private static void CheckPath(string path)
        {
            var full = Path.GetFullPath(path);
            while (!string.IsNullOrEmpty(full))
            {
                if ((File.Exists(full) || Directory.Exists(full)) &&
                    (File.GetAttributes(full) & FileAttributes.ReparsePoint) != 0)
                    throw new IOException("Update destination uses a reparse point");
                full = Path.GetDirectoryName(full);
            }
        }

        internal sealed class Item
        {
            internal string Destination, Staged, Backup, BeforeHash, AfterHash;
            internal bool Moved, Installed;
        }

        internal static string Install(string uiPath, string serverPath, Release release, Dictionary<string, byte[]> files)
        {
            return InstallForRestart(uiPath, serverPath, release, files).Stage;
        }

        internal sealed class Installation
        {
            internal string Stage;
            internal Version Version;
            internal IList<Item> Items;

            internal void Rollback()
            {
                // Preflight every item before touching any; never overwrite external edits.
                foreach (var item in Items)
                {
                    CheckPath(item.Destination);
                    CheckPath(item.Backup);
                    CheckPath(item.Staged);
                    if (!File.Exists(item.Destination) || Hash(File.ReadAllBytes(item.Destination)) != item.AfterHash ||
                        File.Exists(item.Staged) || Directory.Exists(item.Staged) ||
                        (item.BeforeHash != null && (!File.Exists(item.Backup) || Hash(File.ReadAllBytes(item.Backup)) != item.BeforeHash)))
                        throw new IOException("업데이트 복구 파일이 변경되었습니다: " + Stage);
                }
                var restored = new List<Item>();
                try
                {
                    foreach (var item in Items.Reverse())
                    {
                        File.Move(item.Destination, item.Staged);
                        try
                        {
                            if (item.BeforeHash != null) File.Move(item.Backup, item.Destination);
                        }
                        catch { File.Move(item.Staged, item.Destination); throw; }
                        restored.Add(item);
                    }
                }
                catch
                {
                    foreach (var item in restored.AsEnumerable().Reverse())
                    {
                        if (item.BeforeHash != null)
                        {
                            if (Hash(File.ReadAllBytes(item.Destination)) != item.BeforeHash)
                                throw new IOException("복구 중 외부 변경이 발견되었습니다: " + Stage);
                            File.Move(item.Destination, item.Backup);
                        }
                        File.Move(item.Staged, item.Destination);
                    }
                    throw;
                }
                AtomicFile.WriteNew(Path.Combine(Stage, "rolled-back.txt"), Encoding.UTF8.GetBytes(Version.ToString(3)));
            }
        }

        // Stop before replacing files so a busy/unresponsive old server is never
        // forcibly killed. Relaunch UI only after the new server verifies healthy.
        internal static async Task ActivateAndRestartAsync(Func<Task<bool>> stop,
            Func<Task<Installation>> install, Func<Version, Task> start,
            Func<Task<bool>> confirmStopped, Version previous)
        {
            bool wasRunning = await stop().ConfigureAwait(false);
            Installation installed = null;
            try
            {
                installed = await install().ConfigureAwait(false);
                await start(installed.Version).ConfigureAwait(false);
            }
            catch (Exception error)
            {
                try
                {
                    if (!await confirmStopped().ConfigureAwait(false))
                        throw new IOException("실행 중인 서버가 있어 자동 복구를 중단했습니다. 이전 파일은 업데이트 복구 폴더에 보존됩니다.");
                    if (installed != null) await Task.Run(() => installed.Rollback()).ConfigureAwait(false);
                    if (wasRunning) await start(previous).ConfigureAwait(false);
                }
                catch (Exception recovery)
                {
                    throw new IOException("업데이트 재시작 실패: " + error.Message + "\n자동 복구 실패: " + recovery.Message +
                        (installed == null ? "" : "\n복구 폴더: " + installed.Stage), recovery);
                }
                throw new IOException("업데이트를 완료하지 못해 이전 실행 파일을 유지 또는 복구했습니다.\n" + error.Message, error);
            }
        }

        internal static Installation InstallForRestart(string uiPath, string serverPath, Release release, Dictionary<string, byte[]> files)
        {
            uiPath = Path.GetFullPath(uiPath);
            serverPath = Path.GetFullPath(serverPath);
            string root = Path.GetDirectoryName(uiPath);
            if (!string.Equals(Path.GetFileName(uiPath), "webjku.exe", StringComparison.OrdinalIgnoreCase) ||
                !string.Equals(Path.GetFileName(serverPath), "wejksv.exe", StringComparison.OrdinalIgnoreCase))
                throw new IOException("Unsupported install layout");
            if (string.Equals(Path.GetFileName(root), "webjku", StringComparison.OrdinalIgnoreCase) &&
                string.Equals(Path.GetFileName(Path.GetDirectoryName(root)), "dist", StringComparison.OrdinalIgnoreCase))
                root = Path.GetDirectoryName(Path.GetDirectoryName(root));
            bool flat = Same(serverPath, Path.Combine(root, "wejksv.exe"));
            bool dev = Same(serverPath, Path.Combine(root, "dist", "wejksv", "wejksv.exe"));
            string rootUi = Path.Combine(root, "webjku.exe"), distUi = Path.Combine(root, "dist", "webjku", "webjku.exe");
            if ((!flat && !dev) || (!Same(uiPath, rootUi) && !(dev && Same(uiPath, distUi))) ||
                !File.Exists(uiPath) || !File.Exists(serverPath))
                throw new IOException("Unsupported install layout");
            var destinations = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) {
                {uiPath, "webjku.exe"}, {serverPath, "wejksv.exe"}
            };
            if (dev)
            {
                if (File.Exists(rootUi)) destinations[rootUi] = "webjku.exe";
                if (File.Exists(distUi)) destinations[distUi] = "webjku.exe";
                string serverDir = Path.GetDirectoryName(serverPath);
                foreach (string name in PackageFiles.Where(n => n.StartsWith("tools/") || n.StartsWith("third_party/")))
                    destinations[Path.Combine(serverDir, name.Replace('/', Path.DirectorySeparatorChar))] = name;
            }
            else foreach (var name in PackageFiles.Where(n => n != "webjku.exe" && n != "wejksv.exe"))
                destinations[Path.Combine(root, name.Replace('/', Path.DirectorySeparatorChar))] = name;
            foreach (var path in destinations.Keys)
            {
                CheckPath(path);
                if (Directory.Exists(path)) throw new IOException("Update destination is a directory");
                if (File.Exists(path) && (destinations[path] == "webjku.exe" || destinations[path] == "wejksv.exe") &&
                    DiskVersion(path) > release.Version) throw new IOException("Refusing executable downgrade");
            }
            string stage = Path.Combine(root, ".webjk-update", release.Version.ToString(3) + "-" + Guid.NewGuid().ToString("N"));
            CheckPath(stage);
            Directory.CreateDirectory(stage);
            var items = new List<Item>();
            // Install the UI image last; the current process keeps its loaded image.
            foreach (var pair in destinations.OrderBy(p => p.Value == "webjku.exe" ? 1 : 0))
            {
                int i = items.Count;
                string staged = Path.Combine(stage, "new-" + i + "-" + Path.GetFileName(pair.Key));
                string backup = Path.Combine(stage, "old-" + i + "-" + Path.GetFileName(pair.Key));
                AtomicFile.WriteNew(staged, files[pair.Value]);
                if ((pair.Value == "webjku.exe" || pair.Value == "wejksv.exe") && DiskVersion(staged) != release.Version)
                    throw new InvalidDataException("Executable file version mismatch");
                items.Add(new Item { Destination = pair.Key, Staged = staged, Backup = backup,
                    BeforeHash = File.Exists(pair.Key) ? Hash(File.ReadAllBytes(pair.Key)) : null,
                    AfterHash = Hash(files[pair.Value]) });
            }
            AtomicFile.WriteNew(Path.Combine(stage, "update-plan.json"), Encoding.UTF8.GetBytes(Json.CreateSerializer().Serialize(
                items.Select(i => new { path = i.Destination, previous = i.Backup, before = i.BeforeHash, after = i.AfterHash }).ToArray())));
            Swap(items, () => AtomicFile.WriteNew(Path.Combine(stage, "applied.txt"), Encoding.UTF8.GetBytes(release.Version.ToString(3))));
            return new Installation { Stage = stage, Version = release.Version, Items = items };
        }

        internal static void Swap(IList<Item> items, Action commit = null)
        {
            try
            {
                foreach (var item in items)
                {
                    CheckPath(item.Destination);
                    var present = File.Exists(item.Destination);
                    if (present != (item.BeforeHash != null) ||
                        (present && Hash(File.ReadAllBytes(item.Destination)) != item.BeforeHash) ||
                        Hash(File.ReadAllBytes(item.Staged)) != item.AfterHash)
                        throw new IOException("Update file changed during preparation");
                    Directory.CreateDirectory(Path.GetDirectoryName(item.Destination));
                    if (present)
                    {
                        // Renaming mapped images does not stop live processes.
                        File.Move(item.Destination, item.Backup);
                        item.Moved = true;
                    }
                    File.Move(item.Staged, item.Destination);
                    item.Installed = true;
                    if (Hash(File.ReadAllBytes(item.Destination)) != item.AfterHash)
                        throw new IOException("Updated file verification failed");
                }
                if (commit != null) commit();
            }
            catch
            {
                for (int i = items.Count - 1; i >= 0; i--)
                {
                    var item = items[i];
                    if (item.Installed)
                    {
                        if (Hash(File.ReadAllBytes(item.Destination)) != item.AfterHash)
                            throw new IOException("Update conflict; previous images retained in .webjk-update");
                        File.Move(item.Destination, item.Staged);
                    }
                    if (item.Moved) File.Move(item.Backup, item.Destination);
                }
                throw;
            }
        }
        public void Dispose() { _http.Dispose(); }
    }
}
