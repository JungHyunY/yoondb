using System.Runtime.InteropServices;

namespace YoonDb;

internal static class YoonDbNative
{
    private const string DllName = "yoondb_ffi";

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, CharSet = CharSet.Ansi)]
    internal static extern IntPtr ydb_open(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string path,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string? configJson,
        out IntPtr errOut);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern void ydb_close(IntPtr handle);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern void ydb_free_string(IntPtr ptr);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr ydb_commit_json(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson,
        out IntPtr errOut);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr ydb_branch_json(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson,
        out IntPtr errOut);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr ydb_query_hybrid_json(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson,
        out IntPtr errOut);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr ydb_diff_capsule_json(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson,
        out IntPtr errOut);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr ydb_compile_context_json(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string reqJson,
        out IntPtr errOut);
}
