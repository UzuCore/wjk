using System;
using System.IO;
using System.Linq;
using System.Text;

namespace WebJku
{
    // Shared durable writes for configuration, CSV and verified update staging.
    internal static class AtomicFile
    {
        internal static byte[] ReadBounded(string path, int limit)
        {
            using (var input = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
            using (var output = new MemoryStream())
            {
                if (input.Length > limit) throw new InvalidDataException("File exceeds size limit");
                var buffer = new byte[65536];
                int count;
                while ((count = input.Read(buffer, 0, buffer.Length)) != 0)
                {
                    if (output.Length + count > limit) throw new InvalidDataException("File exceeds size limit");
                    output.Write(buffer, 0, count);
                }
                return output.ToArray();
            }
        }

        internal static string DecodeText(byte[] bytes)
        {
            using (var reader = new StreamReader(new MemoryStream(bytes, false), Encoding.UTF8, true))
                return reader.ReadToEnd();
        }

        internal static byte[] EncodeText(string text, Encoding encoding)
        {
            return encoding.GetPreamble().Concat(encoding.GetBytes(text)).ToArray();
        }

        internal static void WriteNew(string path, byte[] bytes)
        {
            using (var stream = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
            {
                stream.Write(bytes, 0, bytes.Length);
                stream.Flush(true);
            }
        }

        internal static void Replace(string target, byte[] bytes, Action validate = null)
        {
            var temporary = target + "." + Guid.NewGuid().ToString("N") + ".tmp";
            bool owned = false;
            try
            {
                using (var stream = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
                {
                    owned = true;
                    stream.Write(bytes, 0, bytes.Length);
                    stream.Flush(true);
                }
                if (validate != null) validate();
                if (File.Exists(target)) File.Replace(temporary, target, null);
                else File.Move(temporary, target);
            }
            finally
            {
                if (owned && File.Exists(temporary))
                {
                    try { File.Delete(temporary); } catch (IOException) { } catch (UnauthorizedAccessException) { }
                }
            }
        }
    }
}
