using Microsoft.Win32;
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Net.NetworkInformation;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace WebJku
{
    internal sealed class ServerController : IDisposable
    {
        private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
        private const string RunValue = "wejksv";
        private readonly JsonStore _config;
        private readonly HttpClient _http;
        private readonly JavaScriptSerializer _json = Json.CreateSerializer();
        private Process _updateLaunch;
        private readonly SemaphoreSlim _stateGate = new SemaphoreSlim(1, 1);
        private readonly DiagnosticRevisionCache _diagnosticCache = new DiagnosticRevisionCache();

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
            await _stateGate.WaitAsync().ConfigureAwait(false);
            try
            {
                int port = _config.Port;
                string url = "http://127.0.0.1:" + port + "/admin/state";
                string revision = _diagnosticCache.RequestRevision(port);
                var state = await GetMapAsync(url, 1.2, revision).ConfigureAwait(false);
                if (!_diagnosticCache.Merge(port, revision, state))
                {
                    _diagnosticCache.Clear();
                    state = await GetMapAsync(url, 1.2).ConfigureAwait(false);
                    if (!_diagnosticCache.Merge(port, null, state))
                        throw new InvalidDataException("서버 진단 응답이 올바르지 않습니다.");
                }
                if (port != _config.Port) throw new IOException("서버 포트가 변경되었습니다.");
                return state;
            }
            catch { _diagnosticCache.Clear(); throw; }
            finally { _stateGate.Release(); }
        }

        public async Task<Dictionary<string, object>> GetDiagnosticsAsync()
        {
            return await GetMapAsync("http://127.0.0.1:" + _config.Port + "/admin/diagnostics", 7).ConfigureAwait(true);
        }

        public async Task ClearDiagnosticsAsync()
        {
            await _stateGate.WaitAsync().ConfigureAwait(false);
            try
            {
                using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(3)))
                using (var response = await _http.PostAsync(
                    "http://127.0.0.1:" + _config.Port + "/admin/diagnostics/clear",
                    new ByteArrayContent(new byte[0]), cancellation.Token).ConfigureAwait(false))
                    response.EnsureSuccessStatusCode();
            }
            finally { _diagnosticCache.Clear(); _stateGate.Release(); }
        }

        private async Task<Dictionary<string, object>> GetMapAsync(string url, double timeoutSeconds, string revision = null)
        {
            using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(timeoutSeconds)))
            using (var request = new HttpRequestMessage(HttpMethod.Get, url))
            {
                if (!string.IsNullOrEmpty(revision))
                    request.Headers.Add("X-WebJK-Diagnostics-Revision", revision);
                using (var response = await _http.SendAsync(request, cancellation.Token).ConfigureAwait(false))
                {
                    response.EnsureSuccessStatusCode();
                    var text = await response.Content.ReadAsStringAsync().ConfigureAwait(false);
                    return await Task.Run(() => Json.CreateSerializer().DeserializeObject(text) as Dictionary<string, object>, cancellation.Token).ConfigureAwait(false);
                }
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
                    var health = await GetHealthAsync().ConfigureAwait(false);
                    if (UpdateServerIsIdle(health))
                    {
                        // New servers atomically check idle + close admission.
                        // Older servers ignore the query and retain their preflight.
                        using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(3)))
                        using (var response = await _http.PostAsync(
                            "http://127.0.0.1:" + _config.Port + "/admin/shutdown?idle=1",
                            new ByteArrayContent(new byte[0]), cancellation.Token).ConfigureAwait(false))
                        {
                            if (response.StatusCode != System.Net.HttpStatusCode.Conflict)
                            {
                                response.EnsureSuccessStatusCode();
                                break;
                            }
                        }
                    }
                    if (DateTime.UtcNow >= deadline)
                        throw new IOException("진행 중인 서버 작업이 있습니다. 완료 후 업데이트를 다시 시도하세요.");
                    await Task.Delay(250).ConfigureAwait(false);
                }
                if (!target.HasExited)
                {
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
            var server = FindServerExecutable();
            using (var target = FindUpdateTarget(server))
            {
                if (target == null)
                {
                    if (PortIsListeningAsync().GetAwaiter().GetResult())
                        throw new IOException("서버 포트에 확인되지 않은 프로세스가 실행 중입니다.");
                    return;
                }
                try
                {
                    using (var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(2)))
                    using (var response = _http.PostAsync(
                        "http://127.0.0.1:" + _config.Port + "/admin/shutdown",
                        new ByteArrayContent(new byte[0]), cancellation.Token).GetAwaiter().GetResult())
                    {
                        if (response.IsSuccessStatusCode && target.WaitForExit(5000)) return;
                    }
                }
                catch (HttpRequestException) { }
                catch (TaskCanceledException) { }
                if (target.HasExited) return;
                // Manual Stop keeps its explicit force-stop fallback. Retain the
                // verified process handle until the tree terminator completes.
                var info = new ProcessStartInfo
                {
                    FileName = "taskkill.exe", Arguments = "/PID " + target.Id + " /T /F",
                    UseShellExecute = false, CreateNoWindow = true, WindowStyle = ProcessWindowStyle.Hidden
                };
                using (var killer = Process.Start(info))
                {
                    if (killer != null && !killer.WaitForExit(10000))
                    {
                        try { killer.Kill(); } catch (InvalidOperationException) { }
                        throw new IOException("서버 종료 시간이 초과되었습니다.");
                    }
                }
                if (!target.WaitForExit(5000)) throw new IOException("서버 종료에 실패했습니다.");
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
}
