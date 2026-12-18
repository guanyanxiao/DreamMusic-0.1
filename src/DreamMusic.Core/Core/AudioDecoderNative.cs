using System.Runtime.InteropServices;

namespace DreamMusic.Core;

/// <summary>
/// audiodec C ABI 的原始入口（与 native/audiodec/audio_decoder.h 一一对应）。
/// 只有 16 个符号，ABI 版本 1；不要在这里加业务逻辑，全部封装在 <see cref="AudioDecoder"/>。
/// </summary>
internal static class AudioDecoderNative
{
    // Windows 找 audiodec_ffi.dll，Android 找 libaudiodec_ffi.so，都不需要写后缀。
    private const string Lib = "audiodec_ffi";

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr audio_decoder_new();

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern void audio_decoder_free(IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern int audio_decoder_open_file(IntPtr ctx, byte[] pathUtf8);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern int audio_decoder_close(IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern unsafe int audio_decoder_read_f32(
        IntPtr ctx, float* buffer, nuint bufferCapacityElems, nuint* elemsWritten);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern unsafe int audio_decoder_seek(
        IntPtr ctx, ulong frame, ulong* actualFrame);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern unsafe int audio_decoder_get_position(IntPtr ctx, ulong* frame);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern unsafe int audio_decoder_get_total_frames(
        IntPtr ctx, ulong* frames, int* known);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern unsafe int audio_decoder_get_pcm_format(
        IntPtr ctx, uint* sampleRate, byte* channels, byte* bitsPerSample,
        byte* validBits, byte* sampleFormat, uint* channelMask);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern int audio_decoder_get_state(IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr audio_decoder_last_error(IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    internal static extern int audio_decoder_abi_version();
}
