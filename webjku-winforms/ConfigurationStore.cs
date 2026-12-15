using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;

namespace WebJku
{
    internal sealed class PathAccessRule
    {
        public string Path { get; set; }
        public bool Read { get; set; }
        public bool Write { get; set; }
    }

    internal sealed class ExtensionSettings
    {
        internal string ToolMode { get; set; } = "compact";
        internal bool DesktopControl { get; set; }
        internal bool BrowserControl { get; set; }
        internal bool SystemControl { get; set; }

        internal bool Matches(ExtensionSettings other)
        {
            return other != null && ToolMode == other.ToolMode &&
                DesktopControl == other.DesktopControl && BrowserControl == other.BrowserControl && SystemControl == other.SystemControl;
        }
    }

    internal sealed class JsonStore
    {
        private const int MaxConfigBytes = 16 * 1024 * 1024;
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

        public ExtensionSettings Extensions
        {
            get { lock (_gate) return ReadExtensions(_data); }
        }
        public bool HasExtensionSettings
        {
            get { lock (_gate) return _data.ContainsKey("extensions"); }
        }

        public void SetExtensions(ExtensionSettings settings)
        {
            if (settings == null) throw new ArgumentNullException("settings");
            if (settings.ToolMode != "compact" && settings.ToolMode != "full")
                throw new ArgumentOutOfRangeException("settings");
            Update(data =>
            {
                var extensions = GetMap(data, "extensions");
                extensions["tool_mode"] = settings.ToolMode;
                extensions["desktop_control"] = settings.DesktopControl;
                extensions["browser_control"] = settings.BrowserControl;
                extensions["system_control"] = settings.SystemControl;
            });
        }

        private static ExtensionSettings ReadExtensions(Dictionary<string, object> data)
        {
            object value;
            if (!data.TryGetValue("extensions", out value)) return new ExtensionSettings();
            var map = value as Dictionary<string, object>;
            if (map == null) throw new InvalidDataException("부가 기능 설정 형식이 올바르지 않습니다.");
            object raw;
            var mode = map.TryGetValue("tool_mode", out raw) ? raw as string : "compact";
            if (mode != "compact" && mode != "full") throw new InvalidDataException("도구 모드가 올바르지 않습니다.");
            Func<string, bool> flag = key =>
            {
                object enabled;
                if (!map.TryGetValue(key, out enabled)) return false;
                if (!(enabled is bool)) throw new InvalidDataException("부가 기능 설정 값이 올바르지 않습니다: " + key);
                return (bool)enabled;
            };
            return new ExtensionSettings { ToolMode = mode, DesktopControl = flag("desktop_control"), BrowserControl = flag("browser_control"), SystemControl = flag("system_control") };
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
            Update(data => data["path_rules"] = normalized.Select(rule => (object)new Dictionary<string, object>
            {
                ["path"] = rule.Path, ["read"] = rule.Read, ["write"] = rule.Write
            }).ToArray());
        }

        public void SetPort(int port)
        {
            if (port < 1024 || port > 65535) throw new ArgumentOutOfRangeException("port");
            Update(data => {
                var server = GetMap(data, "server");
                server["host"] = "127.0.0.1";
                server["port"] = port;
            });
        }

        public void SetAutostart(bool enabled)
        {
            Update(data => data["autostart"] = enabled);
        }

        public void SetWorkProfile(string profile)
        {
            var normalized = (profile ?? "").Trim().ToLowerInvariant();
            if (normalized != "fast" && normalized != "balanced" && normalized != "safe")
                throw new ArgumentOutOfRangeException("profile");
            Update(data => data["work_profile"] = normalized);
        }

        public string RotateOwnerToken()
        {
            var token = NewOwnerToken();
            Update(data => GetMap(data, "oauth")["owner_token"] = token);
            return token;
        }

        private byte[] ReadConfig()
        {
            try { return AtomicFile.ReadBounded(ConfigPath, MaxConfigBytes); }
            catch (FileNotFoundException) { return null; }
        }

        private Dictionary<string, object> ParseConfig(byte[] bytes)
        {
            var data = _json.DeserializeObject(AtomicFile.DecodeText(bytes)) as Dictionary<string, object>;
            if (data == null) throw new InvalidDataException("설정 파일 형식이 올바르지 않습니다.");
            return data;
        }

        private void Publish(Dictionary<string, object> next, byte[] before)
        {
            var payload = new UTF8Encoding(false).GetBytes(_json.Serialize(next) + "\n");
            if (payload.Length > MaxConfigBytes) throw new InvalidDataException("설정 파일이 너무 큽니다.");
            AtomicFile.Replace(ConfigPath, payload, () =>
            {
                var current = ReadConfig();
                if ((current == null) != (before == null) ||
                    (current != null && !current.SequenceEqual(before)))
                    throw new IOException("설정 파일이 다른 프로세스에서 변경되었습니다. 다시 시도하세요.");
            });
        }

        private void Update(Action<Dictionary<string, object>> action)
        {
            lock (_gate)
            {
                // Server startup may have normalized the same configuration.
                // Merge only the requested change onto the latest disk state.
                var before = ReadConfig();
                if (before == null) throw new FileNotFoundException("설정 파일이 사라졌습니다.", ConfigPath);
                var next = ParseConfig(before);
                Normalize(next);
                action(next);
                Publish(next, before);
                _data = next;
            }
        }

        private Dictionary<string, object> LoadOrCreate()
        {
            var bytes = ReadConfig();
            if (bytes != null)
            {
                var parsed = ParseConfig(bytes);
                var old = _json.Serialize(parsed);
                Normalize(parsed);
                if (_json.Serialize(parsed) != old) Publish(parsed, bytes);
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
            Normalize(created);
            Publish(created, null);
            return created;
        }

        private static void Normalize(Dictionary<string, object> data)
        {
            // Missing settings are the legacy defaults. Do not add fields just
            // by opening an old configuration or on a read-only UI refresh.
            ReadExtensions(data);
            if (data.ContainsKey("version") && Convert.ToInt32(data["version"], CultureInfo.InvariantCulture) != 1)
                throw new InvalidDataException("지원하지 않는 설정 파일 버전입니다.");
            data["version"] = 1;
            var server = GetMap(data, "server");
            server["host"] = "127.0.0.1";
            if (!server.ContainsKey("port")) server["port"] = 32147;
            int port = Convert.ToInt32(server["port"], CultureInfo.InvariantCulture);
            if (port < 1024 || port > 65535) throw new InvalidDataException("설정 포트가 유효하지 않습니다.");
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
                if (owner.ContainsKey(key)) throw new InvalidDataException("설정 객체 형식이 올바르지 않습니다: " + key);
                map = new Dictionary<string, object>();
                owner[key] = map;
            }
            return map;
        }
    }
}
