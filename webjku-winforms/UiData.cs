using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Web.Script.Serialization;

namespace WebJku
{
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
            AtomicFile.Replace(target, AtomicFile.EncodeText(Render(rows), new UTF8Encoding(true)));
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
