using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace YoonDb;

public sealed record CompileContextRequest(
    [property: JsonPropertyName("profile")] string? Profile = null,
    [property: JsonPropertyName("branch")] string? Branch = null,
    [property: JsonPropertyName("as_of")] ulong? AsOf = null,
    [property: JsonPropertyName("project")] string? Project = null,
    [property: JsonPropertyName("query")] string? Query = null,
    [property: JsonPropertyName("tags")] IReadOnlyList<string>? Tags = null,
    [property: JsonPropertyName("limit")] int? Limit = null,
    [property: JsonPropertyName("max_antipatterns")] int? MaxAntipatterns = null,
    [property: JsonPropertyName("max_exemplars")] int? MaxExemplars = null,
    [property: JsonPropertyName("max_hops")] int? MaxHops = null,
    [property: JsonPropertyName("max_tokens")] int? MaxTokens = null);

/// <summary>
/// Thread-safe canonical P/Invoke wrapper over native yoondb_ffi.dll.
/// </summary>
public sealed class YoonDbClient : IDisposable
{
    private IntPtr _handle;
    private readonly object _sync = new();

    private YoonDbClient(IntPtr handle) => _handle = handle;

    public static YoonDbClient Open(string dbPath, string? ollamaUrl = null, string? embedModel = null)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(dbPath))!);
        string? cfg = string.IsNullOrWhiteSpace(ollamaUrl)
            ? null
            : JsonSerializer.Serialize(new
            {
                embedder = new
                {
                    provider = "ollama",
                    base_url = ollamaUrl,
                    model = embedModel ?? "bge-m3",
                    timeout_secs = 15
                }
            });

        var handle = YoonDbNative.ydb_open(dbPath, cfg, out var errPtr);
        if (handle == IntPtr.Zero)
            throw new InvalidOperationException(ConsumeUtf8(errPtr) ?? "Failed to open YoonDB");

        return new YoonDbClient(handle);
    }

    public string CommitJson(object request) => Invoke(YoonDbNative.ydb_commit_json, JsonSerializer.Serialize(request));
    public string BranchJson(object request) => Invoke(YoonDbNative.ydb_branch_json, JsonSerializer.Serialize(request));
    public string QueryHybridJson(object request) => Invoke(YoonDbNative.ydb_query_hybrid_json, JsonSerializer.Serialize(request));
    public string DiffCapsuleJson(object request) => Invoke(YoonDbNative.ydb_diff_capsule_json, JsonSerializer.Serialize(request));
    public string CompileContextJson(string reqJson) => Invoke(YoonDbNative.ydb_compile_context_json, reqJson);
    public string CompileContextJson(CompileContextRequest request) =>
        Invoke(YoonDbNative.ydb_compile_context_json, JsonSerializer.Serialize(request, s_ignoreNullOptions));
    public string CompileContextJson(object request) => Invoke(YoonDbNative.ydb_compile_context_json, JsonSerializer.Serialize(request));

    private static readonly JsonSerializerOptions s_ignoreNullOptions = new()
    {
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };

    private delegate IntPtr NativeCall(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson, out IntPtr errOut);

    private string Invoke(NativeCall fn, string json)
    {
        lock (_sync)
        {
            if (_handle == IntPtr.Zero) throw new ObjectDisposedException(nameof(YoonDbClient));
            var resPtr = fn(_handle, json, out var errPtr);
            if (resPtr == IntPtr.Zero)
                throw new InvalidOperationException(ConsumeUtf8(errPtr) ?? "YoonDB native call failed");
            return ConsumeUtf8(resPtr) ?? "{}";
        }
    }

    private static string? ConsumeUtf8(IntPtr ptr)
    {
        if (ptr == IntPtr.Zero) return null;
        try { return Marshal.PtrToStringUTF8(ptr); }
        finally { YoonDbNative.ydb_free_string(ptr); }
    }

    public void Dispose()
    {
        lock (_sync)
        {
            if (_handle != IntPtr.Zero)
            {
                YoonDbNative.ydb_close(_handle);
                _handle = IntPtr.Zero;
            }
        }
    }
}
