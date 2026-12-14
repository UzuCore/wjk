// Only compiled into the isolated .NET 8 preview. The stable net48 UI
// retains its original serializer; the shared checked-store logic is reused.
using System.Text.Json;
using System.IO;

namespace System.Web.Script.Serialization;

internal sealed class JavaScriptSerializer
{
    public int MaxJsonLength { get; set; } = 16 * 1024 * 1024;
    public int RecursionLimit { get; set; } = 128;
    public object DeserializeObject(string json)
    {
        if (json.Length > MaxJsonLength) throw new InvalidDataException("JSON exceeds configured limit.");
        using var document = JsonDocument.Parse(json, new JsonDocumentOptions { MaxDepth = RecursionLimit });
        return Materialize(document.RootElement);
    }
    public string Serialize(object value)
    {
        var json = JsonSerializer.Serialize(value, new JsonSerializerOptions { MaxDepth = RecursionLimit });
        if (json.Length > MaxJsonLength) throw new InvalidDataException("JSON exceeds configured limit.");
        return json;
    }
    private static object Materialize(JsonElement e) => e.ValueKind switch
    {
        JsonValueKind.Object => e.EnumerateObject().ToDictionary(p => p.Name, p => Materialize(p.Value), StringComparer.Ordinal),
        JsonValueKind.Array => e.EnumerateArray().Select(Materialize).ToArray(),
        JsonValueKind.String => e.GetString(),
        JsonValueKind.Number => e.TryGetInt64(out var number) ? (object)number : e.GetDouble(),
        JsonValueKind.True => true,
        JsonValueKind.False => false,
        _ => null
    };
}
