using System.Diagnostics.CodeAnalysis;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace YoonDb;

public sealed record CompileContextRequest(
    [property: JsonPropertyName("profile")] string? Profile = null,
    [property: JsonPropertyName("format")] string? Format = null,
    [property: JsonPropertyName("branch")] string? Branch = null,
    [property: JsonPropertyName("as_of")] ulong? AsOf = null,
    [property: JsonPropertyName("project")] string? Project = null,
    [property: JsonPropertyName("query")] string? Query = null,
    [property: JsonPropertyName("tags")] IReadOnlyList<string>? Tags = null,
    [property: JsonPropertyName("max_rules")] int? MaxRules = null,
    [property: JsonPropertyName("limit")] int? Limit = null,
    [property: JsonPropertyName("max_context")] int? MaxContext = null,
    [property: JsonPropertyName("max_antipatterns")] int? MaxAntipatterns = null,
    [property: JsonPropertyName("max_exemplars")] int? MaxExemplars = null,
    [property: JsonPropertyName("max_per_tag")] int? MaxPerTag = null,
    [property: JsonPropertyName("include_1hop")] bool? Include1Hop = null,
    [property: JsonPropertyName("max_hops")] int? MaxHops = null,
    [property: JsonPropertyName("max_tokens")] int? MaxTokens = null,
    [property: JsonPropertyName("stable_prefix_sort")] bool? StablePrefixSort = null,
    [property: JsonPropertyName("max_node_tokens")] int? MaxNodeTokens = null,
    [property: JsonPropertyName("prefer_compact_text")] bool? PreferCompactText = null);

public sealed record CompileStatsDto(
    [property: JsonPropertyName("estimated_tokens")] int EstimatedTokens,
    [property: JsonPropertyName("compact_text_hits")] int CompactTextHits,
    [property: JsonPropertyName("truncated_nodes_count")] int TruncatedNodesCount,
    [property: JsonPropertyName("deduped_by_tag_count")] int DedupedByTagCount,
    [property: JsonPropertyName("prefix_hash")] string PrefixHash);

internal sealed record OpenConfigDto(
    [property: JsonPropertyName("embedder")] EmbedderConfigDto Embedder);

internal sealed record EmbedderConfigDto(
    [property: JsonPropertyName("provider")] string Provider,
    [property: JsonPropertyName("base_url")] string BaseUrl,
    [property: JsonPropertyName("model")] string Model,
    [property: JsonPropertyName("timeout_secs")] int TimeoutSecs);

[JsonSourceGenerationOptions(DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(CompileContextRequest))]
[JsonSerializable(typeof(OpenConfigDto))]
internal sealed partial class YoonDbJsonContext : JsonSerializerContext
{
}

/// <summary>
/// Thread-safe canonical P/Invoke wrapper over native yoondb_ffi.dll.
/// </summary>
public sealed class YoonDbClient : IDisposable
{
    private const string AotMsg = "Pass a pre-serialized JSON string or CompileContextRequest for Native AOT trimming safety.";
    private IntPtr _handle;
    private readonly object _sync = new();

    private YoonDbClient(IntPtr handle) => _handle = handle;

    public static YoonDbClient Open(string dbPath, string? ollamaUrl = null, string? embedModel = null)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(dbPath))!);
        string? cfg = string.IsNullOrWhiteSpace(ollamaUrl)
            ? null
            : JsonSerializer.Serialize(
                new OpenConfigDto(new EmbedderConfigDto("ollama", ollamaUrl, embedModel ?? "bge-m3", 15)),
                YoonDbJsonContext.Default.OpenConfigDto);

        var handle = YoonDbNative.ydb_open(dbPath, cfg, out var errPtr);
        if (handle == IntPtr.Zero)
            throw new InvalidOperationException(ConsumeUtf8(errPtr) ?? "Failed to open YoonDB");

        return new YoonDbClient(handle);
    }

    public string CommitJson(string reqJson) => Invoke(YoonDbNative.ydb_commit_json, reqJson);
    public string BranchJson(string reqJson) => Invoke(YoonDbNative.ydb_branch_json, reqJson);
    public string QueryHybridJson(string reqJson) => Invoke(YoonDbNative.ydb_query_json, reqJson);
    public string DiffCapsuleJson(string reqJson) => Invoke(YoonDbNative.ydb_diff_capsule_json, reqJson);
    public string CompileContextJson(string reqJson) => Invoke(YoonDbNative.ydb_compile_context_json, reqJson);

    public string CompileContextJson(CompileContextRequest request) =>
        Invoke(YoonDbNative.ydb_compile_context_json, JsonSerializer.Serialize(request, YoonDbJsonContext.Default.CompileContextRequest));

    [RequiresUnreferencedCode(AotMsg)]
    [RequiresDynamicCode(AotMsg)]
    public string CommitJson(object request) => Invoke(YoonDbNative.ydb_commit_json, JsonSerializer.Serialize(request));

    [RequiresUnreferencedCode(AotMsg)]
    [RequiresDynamicCode(AotMsg)]
    public string BranchJson(object request) => Invoke(YoonDbNative.ydb_branch_json, JsonSerializer.Serialize(request));

    [RequiresUnreferencedCode(AotMsg)]
    [RequiresDynamicCode(AotMsg)]
    public string QueryHybridJson(object request) => Invoke(YoonDbNative.ydb_query_json, JsonSerializer.Serialize(request));

    [RequiresUnreferencedCode(AotMsg)]
    [RequiresDynamicCode(AotMsg)]
    public string DiffCapsuleJson(object request) => Invoke(YoonDbNative.ydb_diff_capsule_json, JsonSerializer.Serialize(request));

    [RequiresUnreferencedCode(AotMsg)]
    [RequiresDynamicCode(AotMsg)]
    public string CompileContextJson(object request) => Invoke(YoonDbNative.ydb_compile_context_json, JsonSerializer.Serialize(request));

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
