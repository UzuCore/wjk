using Microsoft.Win32;
using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Net.NetworkInformation;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace WebJku
{
    internal sealed class PathAccessRule
    {
        public string Path { get; set; }
        public bool Read { get; set; }
        public bool Write { get; set; }
    }

    internal sealed class JsonStore
    {
        private readonly object _gate = new object();
        private readonly JavaScriptSerializer _json = Json.CreateSerializer();
        private Dictionary<string, object> _data;

        public JsonStore(string dataDirectory)
        {
            DataDirectory = dataDirectory;
            ConfigPath = Path.Combine(dataDirectory, "webjk.config.json");
            Directory.CreateDirectory(dataDirectory);
            _data = LoadOrCreate();
        }

        public string DataDirectory { get; private set; }
        public string ConfigPath { get; private set; }

        public int Port
        {
            get { lock (_gate) return Convert.ToInt32(GetMap(_data, "server")["port"], CultureInfo.InvariantCulture); }
        }

        public string OwnerToken
        {
            get { lock (_gate) return Convert.ToString(GetMap(_data, "oauth")["owner_token"], CultureInfo.InvariantCulture); }
        }

        public bool Autostart
        {
            get
            {
                lock (_gate)
                    return _data.ContainsKey("autostart") && Convert.ToBoolean(_data["autostart"], CultureInfo.InvariantCulture);
            }
        }

        public string WorkProfile
        {
            get
            {
                lock (_gate)
                    return Convert.ToString(_data["work_profile"], CultureInfo.InvariantCulture);
            }
        }

        public PathAccessRule[] GetPathRules()
        {
            lock (_gate)
            {
                object raw;
                if (!_data.TryGetValue("path_rules", out raw)) return new PathAccessRule[0];
                var rows = raw as IEnumerable;
                if (rows == null) return new PathAccessRule[0];
                return rows.Cast<object>()
                    .Select(item => item as Dictionary<string, object>)
                    .Where(item => item != null)
                    .Select(item => new PathAccessRule
                    {
                        Path = Convert.ToString(item.ContainsKey("path") ? item["path"] : "", CultureInfo.InvariantCulture),
                        Read = item.ContainsKey("read") && Convert.ToBoolean(item["read"], CultureInfo.InvariantCulture),
                        Write = item.ContainsKey("write") && Convert.ToBoolean(item["write"], CultureInfo.InvariantCulture)
                    })
                    .Where(item => !string.IsNullOrWhiteSpace(item.Path))
                    .ToArray();
            }
        }

        public void SetPathRules(IEnumerable<PathAccessRule> rules)
        {
            if (rules == null) throw new ArgumentNullException("rules");
            var normalized = rules.Select(rule => new PathAccessRule
                {
                    Path = Path.GetFullPath((rule.Path ?? "").Trim()),
                    Read = rule.Read,
                    Write = rule.Write
                })
                .ToArray();
            if (normalized.Length > 128) throw new InvalidDataException("경로 규칙은 최대 128개까지 설정할 수 있습니다.");
            if (normalized.Any(rule => !Directory.Exists(rule.Path)))
                throw new DirectoryNotFoundException("존재하는 디렉터리만 경로 규칙에 추가할 수 있습니다.");
            if (normalized.Select(rule => rule.Path).Distinct(StringComparer.OrdinalIgnoreCase).Count() != normalized.Length)
                throw new InvalidDataException("같은 디렉터리를 중복해서 추가할 수 없습니다.");
            lock (_gate)
            {
                _data["path_rules"] = normalized.Select(rule => (object)new Dictionary<string, object>
                {
                    ["path"] = rule.Path,
                    ["read"] = rule.Read,
                    ["write"] = rule.Write
                }).ToArray();
                SaveLocked();
            }
        }

        public void SetPort(int port)
        {
            if (port < 1024 || port > 65535) throw new ArgumentOutOfRangeException("port");
            lock (_gate)
            {
                var server = GetMap(_data, "server");
                server["host"] = "127.0.0.1";
                server["port"] = port;
                SaveLocked();
            }
        }

        public void SetAutostart(bool enabled)
        {
            lock (_gate)
            {
                _data["autostart"] = enabled;
                SaveLocked();
            }
        }

        public void SetWorkProfile(string profile)
        {
            var normalized = (profile ?? "").Trim().ToLowerInvariant();
            if (normalized != "fast" && normalized != "balanced" && normalized != "safe")
                throw new ArgumentOutOfRangeException("profile");
            lock (_gate)
            {
                _data["work_profile"] = normalized;
                SaveLocked();
            }
        }

        public string RotateOwnerToken()
        {
            var bytes = new byte[32];
            using (var random = RandomNumberGenerator.Create()) random.GetBytes(bytes);
            var token = Convert.ToBase64String(bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_');
            lock (_gate)
            {
                GetMap(_data, "oauth")["owner_token"] = token;
                SaveLocked();
            }
            return token;
        }

        private Dictionary<string, object> LoadOrCreate()
        {
            if (File.Exists(ConfigPath))
            {
                var parsed = _json.DeserializeObject(File.ReadAllText(ConfigPath, Encoding.UTF8)) as Dictionary<string, object>;
                if (parsed == null) throw new InvalidDataException("설정 파일 형식이 올바르지 않습니다.");
                Normalize(parsed);
                return parsed;
            }

            var created = new Dictionary<string, object>
            {
                ["version"] = 1,
                ["server"] = new Dictionary<string, object> { ["host"] = "127.0.0.1", ["port"] = 32147 },
                ["autostart"] = false,
                ["work_profile"] = "balanced",
                ["oauth"] = new Dictionary<string, object>
                {
                    ["enabled"] = false,
                    ["public_endpoint"] = "",
                    ["issuer_url"] = "",
                    ["owner_token"] = NewOwnerToken()
                }
            };
            _data = created;
            SaveLocked();
            return created;
        }

        private static void Normalize(Dictionary<string, object> data)
        {
            data["version"] = 1;
            var server = GetMap(data, "server");
            server["host"] = "127.0.0.1";
            if (!server.ContainsKey("port")) server["port"] = 32147;
            if (!data.ContainsKey("autostart")) data["autostart"] = false;
            if (!data.ContainsKey("path_rules")) data["path_rules"] = new object[0];
            var profile = data.ContainsKey("work_profile")
                ? Convert.ToString(data["work_profile"], CultureInfo.InvariantCulture).ToLowerInvariant()
                : "balanced";
            if (profile != "fast" && profile != "balanced" && profile != "safe") profile = "balanced";
            data["work_profile"] = profile;
            var oauth = GetMap(data, "oauth");
            if (!oauth.ContainsKey("enabled")) oauth["enabled"] = false;
            if (!oauth.ContainsKey("public_endpoint")) oauth["public_endpoint"] = "";
            if (!oauth.ContainsKey("issuer_url")) oauth["issuer_url"] = "";
            if (!oauth.ContainsKey("owner_token") || Convert.ToString(oauth["owner_token"]).Length < 20)
                oauth["owner_token"] = NewOwnerToken();
        }

        private static string NewOwnerToken()
        {
            var bytes = new byte[32];
            using (var random = RandomNumberGenerator.Create()) random.GetBytes(bytes);
            return Convert.ToBase64String(bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_');
        }

        private static Dictionary<string, object> GetMap(Dictionary<string, object> owner, string key)
        {
            object value;
            var map = owner.TryGetValue(key, out value) ? value as Dictionary<string, object> : null;
            if (map == null)
            {
                map = new Dictionary<string, object>();
                owner[key] = map;
            }
            return map;
        }

        private void SaveLocked()
        {
            var text = _json.Serialize(_data);
            var temp = ConfigPath + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                using (var stream = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                    4096, FileOptions.WriteThrough))
                using (var writer = new StreamWriter(stream, new UTF8Encoding(false)))
                {
                    writer.Write(text);
                    writer.Write('\n');
                    writer.Flush();
                    stream.Flush(true);
                }
                if (File.Exists(ConfigPath)) File.Replace(temp, ConfigPath, null);
                else File.Move(temp, ConfigPath);
            }
            finally
            {
                if (File.Exists(temp)) File.Delete(temp);
            }
        }
    }

    internal static class Json
    {
        public static JavaScriptSerializer CreateSerializer()
        {
            return new JavaScriptSerializer { MaxJsonLength = 16 * 1024 * 1024, RecursionLimit = 128 };
        }

        public static Dictionary<string, object> Map(object value)
        {
            return value as Dictionary<string, object> ?? new Dictionary<string, object>();
        }

        public static object[] Array(Dictionary<string, object> map, string key)
        {
            object value;
            if (!map.TryGetValue(key, out value) || value == null) return new object[0];
            var array = value as object[];
            if (array != null) return array;
            var list = value as ArrayList;
            return list == null ? new object[0] : list.ToArray();
        }

        public static string Text(Dictionary<string, object> map, string key, string fallback = "")
        {
            object value;
            return map.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : fallback;
        }

        public static long Number(Dictionary<string, object> map, string key)
        {
            object value;
            if (!map.TryGetValue(key, out value) || value == null) return 0;
            try { return Convert.ToInt64(value, CultureInfo.InvariantCulture); }
            catch { return 0; }
        }

        public static bool Flag(Dictionary<string, object> map, string key)
        {
            object value;
            return map.TryGetValue(key, out value) && value != null && Convert.ToBoolean(value, CultureInfo.InvariantCulture);
        }
    }

    internal static class DiagnosticCsv
    {
        private static readonly string[] Headers = { "시각", "수준", "출처", "작업", "내용" };

        public static string Render(IEnumerable<string[]> rows)
        {
            var output = new StringBuilder();
            AppendRow(output, Headers);
            foreach (var row in rows ?? Enumerable.Empty<string[]>())
                AppendRow(output, row ?? new string[0]);
            return output.ToString();
        }

        public static void Save(string path, IEnumerable<string[]> rows)
        {
            var target = Path.GetFullPath(path);
            var directory = Path.GetDirectoryName(target);
            if (string.IsNullOrEmpty(directory) || !Directory.Exists(directory))
                throw new DirectoryNotFoundException(directory ?? target);
            var temporary = target + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                File.WriteAllText(temporary, Render(rows), new UTF8Encoding(true));
                if (File.Exists(target)) File.Replace(temporary, target, null);
                else File.Move(temporary, target);
            }
            finally
            {
                if (File.Exists(temporary)) File.Delete(temporary);
            }
        }

        private static void AppendRow(StringBuilder output, IEnumerable<string> values)
        {
            output.Append(string.Join(",", values.Select(Escape)));
            output.Append("\r\n");
        }

        private static string Escape(string value)
        {
            var text = value ?? "";
            if (text.IndexOfAny(new[] { ',', '"', '\r', '\n' }) < 0) return text;
            return "\"" + text.Replace("\"", "\"\"") + "\"";
        }
    }

    internal sealed class ServerController : IDisposable
    {
        private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
        private const string RunValue = "wejksv";
        private readonly JsonStore _config;
        private readonly HttpClient _http;
        private readonly JavaScriptSerializer _json = Json.CreateSerializer();
        private Process _updateLaunch;

        public ServerController(JsonStore config)
        {
            _config = config;
            var handler = new HttpClientHandler { UseProxy = false };
            _http = new HttpClient(handler) { Timeout = Timeout.InfiniteTimeSpan };
        }

        public string Endpoint { get { return "http://127.0.0.1:" + _config.Port + "/wjk"; } }
        public string ErrorLogPath { get { return Path.Combine(_config.DataDirectory, "wejksv-error.log"); } }

        public async Task<Dictionary<string, object>> GetStateAsync()
        {
            return await GetMapAsync("http://127.0.0.1:" + _config.Port + "/admin/state", 1.2).ConfigureAwait(true);
        }

        public async Task<Dictionary<string, object>> GetDiagnosticsAsync()
        {
            return await GetMapAsync("http://127.0.0.1:" + _config.Port + "/admin/diagnostics", 7).ConfigureAwait(true);
        }

        public async Task ClearDiagnosticsAsync()
        {
            using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(3)))
            using (var response = await _http.PostAsync(
                "http://127.0.0.1:" + _config.Port + "/admin/diagnostics/clear",
                new ByteArrayContent(new byte[0]),
                cancellation.Token).ConfigureAwait(true))
            {
                response.EnsureSuccessStatusCode();
            }
        }

        private async Task<Dictionary<string, object>> GetMapAsync(string url, double timeoutSeconds)
        {
            using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(timeoutSeconds)))
            using (var response = await _http.GetAsync(url, cancellation.Token).ConfigureAwait(false))
            {
                response.EnsureSuccessStatusCode();
                var text = await response.Content.ReadAsStringAsync().ConfigureAwait(false);
                return await Task.Run(() => Json.CreateSerializer().DeserializeObject(text) as Dictionary<string, object>, cancellation.Token).ConfigureAwait(false);
            }
        }

        public void Start()
        {
            using (var process = StartProcess()) { }
        }

        private Process StartProcess(string serverPath = null)
        {
            var server = serverPath ?? FindServerExecutable();
            Directory.CreateDirectory(_config.DataDirectory);
            File.AppendAllText(ErrorLogPath,
                "[" + DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss") + "] wejksv start: " + server + Environment.NewLine,
                new UTF8Encoding(false));
            var info = new ProcessStartInfo
            {
                FileName = server,
                Arguments = "--headless --data-dir " + Quote(_config.DataDirectory),
                WorkingDirectory = Path.GetDirectoryName(server),
                UseShellExecute = false,
                CreateNoWindow = true,
                WindowStyle = ProcessWindowStyle.Hidden
            };
            SanitizeEnvironment(info);
            return Process.Start(info) ?? throw new InvalidOperationException("서버 프로세스를 시작하지 못했습니다.");
        }

        private Task<Dictionary<string, object>> GetHealthAsync()
        {
            return GetMapAsync("http://127.0.0.1:" + _config.Port + "/healthz", 1.2);
        }

        private Task<bool> PortIsListeningAsync()
        {
            // Inspect the local listener table rather than relying on Windows'
            // TCP refusal/retransmission timing. Any listener on the configured
            // port is conservatively treated as occupied.
            return Task.Run(() => IPGlobalProperties.GetIPGlobalProperties()
                .GetActiveTcpListeners().Any(endpoint => endpoint.Port == _config.Port));
        }

        private Process FindUpdateTarget(string serverPath)
        {
            int pid = ReadPid();
            if (pid <= 0) return null;
            Process target;
            try { target = Process.GetProcessById(pid); }
            catch (ArgumentException) { return null; }
            try
            {
                if (target.HasExited) { target.Dispose(); return null; }
                // Keep the process handle open across shutdown; never kill a reused PID.
                var handle = target.Handle;
                if (!string.Equals(target.ProcessName, "wejksv", StringComparison.OrdinalIgnoreCase) ||
                    !string.Equals(Path.GetFullPath(target.MainModule.FileName), Path.GetFullPath(serverPath), StringComparison.OrdinalIgnoreCase))
                    throw new IOException("현재 설치의 서버 프로세스를 확인하지 못했습니다.");
                return target;
            }
            catch { target.Dispose(); throw; }
        }

        internal static bool UpdateServerIsIdle(Dictionary<string, object> health)
        {
            if (health == null || !Json.Flag(health, "ok") || Json.Text(health, "name") != "wejksv" ||
                !health.ContainsKey("running_processes") || !health.ContainsKey("session_pressure"))
                throw new IOException("서버 작업 상태를 확인하지 못했습니다.");
            var pressure = Json.Map(health["session_pressure"]);
            if (!pressure.ContainsKey("active_calls")) throw new IOException("서버 호출 상태를 확인하지 못했습니다.");
            long calls = Convert.ToInt64(pressure["active_calls"], CultureInfo.InvariantCulture);
            long processes = Convert.ToInt64(health["running_processes"], CultureInfo.InvariantCulture);
            return calls == 0 && processes == 0;
        }

        internal async Task<bool> StopForUpdateAsync(string serverPath)
        {
            using (var target = FindUpdateTarget(serverPath))
            {
                if (target == null)
                {
                    if (await PortIsListeningAsync().ConfigureAwait(false))
                        throw new IOException("서버 포트에 확인되지 않은 프로세스가 실행 중입니다.");
                    return false;
                }
                var deadline = DateTime.UtcNow.AddSeconds(15);
                while (!target.HasExited)
                {
                    if (ReadPid() != target.Id) throw new IOException("서버 프로세스가 변경되었습니다.");
                    if (UpdateServerIsIdle(await GetHealthAsync().ConfigureAwait(false))) break;
                    if (DateTime.UtcNow >= deadline)
                        throw new IOException("진행 중인 서버 작업이 있습니다. 완료 후 업데이트를 다시 시도하세요.");
                    await Task.Delay(250).ConfigureAwait(false);
                }
                if (!target.HasExited)
                {
                    using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(3)))
                    using (var response = await _http.PostAsync(
                        "http://127.0.0.1:" + _config.Port + "/admin/shutdown",
                        new ByteArrayContent(new byte[0]), cancellation.Token).ConfigureAwait(false))
                        response.EnsureSuccessStatusCode();
                    if (!await Task.Run(() => target.WaitForExit(30000)).ConfigureAwait(false))
                        throw new IOException("서버 정상 종료 시간이 초과되었습니다. 파일을 교체하지 않았습니다.");
                }
                if (await PortIsListeningAsync().ConfigureAwait(false))
                    throw new IOException("서버 종료 후 포트가 아직 사용 중입니다.");
                return true;
            }
        }

        internal async Task<bool> ConfirmStoppedAsync(string serverPath)
        {
            if (_updateLaunch != null)
            {
                if (!_updateLaunch.HasExited) return false;
                _updateLaunch.Dispose();
                _updateLaunch = null;
            }
            using (var target = FindUpdateTarget(serverPath))
                if (target != null) return false;
            return !await PortIsListeningAsync().ConfigureAwait(false);
        }

        internal async Task StartForUpdateAsync(string serverPath, Version expected)
        {
            if (!await ConfirmStoppedAsync(serverPath).ConfigureAwait(false))
                throw new IOException("기존 서버가 아직 실행 중입니다.");
            if (ReleaseUpdater.DiskVersion(serverPath) != expected)
                throw new IOException("재시작할 서버 실행 파일 버전이 일치하지 않습니다.");
            _updateLaunch = await Task.Run(() => StartProcess(serverPath)).ConfigureAwait(false);
            var deadline = DateTime.UtcNow.AddSeconds(15);
            while (DateTime.UtcNow < deadline && !_updateLaunch.HasExited)
            {
                Dictionary<string, object> health = null;
                try { health = await GetHealthAsync().ConfigureAwait(false); }
                catch (HttpRequestException) { }
                catch (TaskCanceledException) { }
                if (health != null && Json.Flag(health, "ok") && Json.Text(health, "name") == "wejksv" &&
                    ReadPid() == _updateLaunch.Id)
                {
                    if (Json.Text(health, "version") != expected.ToString(3))
                        throw new IOException("재시작한 서버 버전이 일치하지 않습니다.");
                    _updateLaunch.Dispose();
                    _updateLaunch = null;
                    return;
                }
                await Task.Delay(150).ConfigureAwait(false);
            }
            // An unhealthy child that is still alive is not force-killed. The
            // activation coordinator will refuse rollback while it owns the port.
            throw new IOException("업데이트 서버가 정상 시작되지 않았습니다. 로그: " + ErrorLogPath);
        }

        public void Stop()
        {
            var pid = ReadPid();
            if (pid <= 0) return;
            Process target;
            try { target = Process.GetProcessById(pid); }
            catch (ArgumentException) { return; }
            using (target)
            {
                if (!string.Equals(target.ProcessName, "wejksv", StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("PID 파일이 웹쫀쿠 서버가 아닌 프로세스를 가리킵니다.");
                try
                {
                    using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(2)))
                    using (var response = _http.PostAsync(
                        "http://127.0.0.1:" + _config.Port + "/admin/shutdown",
                        new ByteArrayContent(new byte[0]),
                        cancellation.Token).GetAwaiter().GetResult())
                    {
                        if (response.IsSuccessStatusCode && target.WaitForExit(5000)) return;
                    }
                }
                catch { }
            }
            var info = new ProcessStartInfo
            {
                FileName = "taskkill.exe",
                Arguments = "/PID " + pid + " /T /F",
                UseShellExecute = false,
                CreateNoWindow = true,
                WindowStyle = ProcessWindowStyle.Hidden
            };
            using (var killer = Process.Start(info))
            {
                if (killer != null) killer.WaitForExit(10000);
            }
        }

        public bool IsAutostartEnabled()
        {
            using (var key = Registry.CurrentUser.OpenSubKey(RunKey, false))
                return key != null && !string.IsNullOrWhiteSpace(Convert.ToString(key.GetValue(RunValue, "")));
        }

        public void SetAutostart(bool enabled)
        {
            using (var key = Registry.CurrentUser.CreateSubKey(RunKey))
            {
                if (enabled)
                {
                    var command = Quote(FindServerExecutable()) + " --headless --data-dir " + Quote(_config.DataDirectory);
                    key.SetValue(RunValue, command, RegistryValueKind.String);
                    try { key.DeleteValue("webjk", false); } catch { }
                }
                else
                {
                    key.DeleteValue(RunValue, false);
                    key.DeleteValue("webjk", false);
                }
            }
            _config.SetAutostart(enabled);
        }

        public string FindServerExecutable()
        {
            var app = AppDomain.CurrentDomain.BaseDirectory.TrimEnd(Path.DirectorySeparatorChar);
            var candidates = new[]
            {
                Path.Combine(app, "wejksv.exe"),
                Path.Combine(app, "dist", "wejksv", "wejksv.exe"),
                Path.GetFullPath(Path.Combine(app, "..", "wejksv", "wejksv.exe")),
                Path.GetFullPath(Path.Combine(app, "..", "..", "dist", "wejksv", "wejksv.exe")),
                Path.GetFullPath(Path.Combine(app, "..", "..", "..", "dist", "wejksv", "wejksv.exe"))
            };
            var found = candidates.FirstOrDefault(File.Exists);
            if (found == null) throw new FileNotFoundException("서버 실행 파일을 찾을 수 없습니다: wejksv.exe");
            return found;
        }

        private int ReadPid()
        {
            var path = Path.Combine(_config.DataDirectory, "wejksv.pid");
            if (!File.Exists(path)) return 0;
            try
            {
                var map = _json.DeserializeObject(File.ReadAllText(path, Encoding.UTF8)) as Dictionary<string, object>;
                return map == null ? 0 : (int)Json.Number(map, "pid");
            }
            catch { return 0; }
        }

        private static void SanitizeEnvironment(ProcessStartInfo info)
        {
            var injection = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
            {
                "NODE_OPTIONS", "PYTHONPATH", "PYTHONHOME", "RUBYOPT", "PERL5OPT", "BASH_ENV", "ENV",
                "PROMPT_COMMAND", "LD_PRELOAD", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH"
            };
            var secret = new Regex(@"(?:^|_)(?:TOKEN|SECRET|PASSWORD|PASSWD|API_?KEY|AUTH|COOKIE|CREDENTIAL|PRIVATE_?KEY|ACCESS_?KEY|CLIENT_?SECRET)(?:_|$)", RegexOptions.IgnoreCase);
            var prefixes = new[]
            {
                "MCP_", "OPENAI_", "ANTHROPIC_", "GEMINI_", "GOOGLE_", "GITHUB_", "GH_",
                "AWS_", "AZURE_", "CLOUDFLARE_", "TELEGRAM_", "TAILSCALE_"
            };
            var keys = info.EnvironmentVariables.Keys.Cast<string>().ToArray();
            foreach (var key in keys)
                if (injection.Contains(key) || secret.IsMatch(key) || prefixes.Any(prefix => key.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)))
                    info.EnvironmentVariables.Remove(key);
        }

        private static string Quote(string value)
        {
            return "\"" + value.Replace("\"", "\\\"") + "\"";
        }

        public void Dispose()
        {
            if (_updateLaunch != null) _updateLaunch.Dispose();
            _http.Dispose();
        }
    }

    internal static class AuthorityResources
    {
        public static string Load(string mode)
        {
            var suffix = "authority-" + (mode == "full" ? "full" : "compact") + ".txt";
            var assembly = Assembly.GetExecutingAssembly();
            var name = assembly.GetManifestResourceNames().FirstOrDefault(
                item => item.EndsWith(suffix, StringComparison.OrdinalIgnoreCase));
            if (name == null) return "권위 문서 리소스를 찾을 수 없습니다.";
            using (var stream = assembly.GetManifestResourceStream(name))
            using (var reader = new StreamReader(stream, Encoding.UTF8))
                return reader.ReadToEnd().Trim();
        }
    }
}
