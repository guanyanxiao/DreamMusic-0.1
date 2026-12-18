using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
using System.Text;

namespace DreamMusic.Core;

/// <summary>audiodec 返回码（audio_decoder.h 的 AUDIO_DECODER_* 常量）。</summary>
public enum AudioDecodeStatus
{
    Ok = 0,
    InvalidData = -1,
    Unsupported = -2,
    IoError = -3,
    OutOfMemory = -4,
    NullPtr = -5,
    NotOpen = -6,
    InvalidArg = -7,
    LimitExceeded = -8,
    Internal = -9,
}

/// <summary>audiodec 调用失败。detail 是库内错误串（形如 <c>MP3:open:bad_header ...</c>）。</summary>
public sealed class AudioDecodeException : Exception
{
    public AudioDecodeStatus Status { get; }

    internal AudioDecodeException(AudioDecodeStatus status, string operation, string detail)
        : base($"audiodec {operation} 失败：{status}{(string.IsNullOrEmpty(detail) ? string.Empty : "，" + detail)}")
    {
        Status = status;
    }

    /// <summary>当前版本实现不了这个文件（格式已识别但不支持）。调用方应回落或提示，不是崩溃。</summary>
    public bool IsUnsupported => Status == AudioDecodeStatus.Unsupported;
}

/// <summary>
/// audiodec 解码器句柄。非线程安全：一个实例只能在一个线程里用，不要跨线程迁移。
/// 位置单位统一是**采样帧**（每声道一个样本），<see cref="ReadFloat"/> 返回的是**交织元素**数。
/// </summary>
public sealed unsafe class AudioDecoder : IDisposable
{
    private sealed class Handle : SafeHandleZeroOrMinusOneIsInvalid
    {
        internal Handle(IntPtr raw) : base(ownsHandle: true) => SetHandle(raw);

        protected override bool ReleaseHandle()
        {
            AudioDecoderNative.audio_decoder_free(handle);
            return true;
        }
    }

    private readonly Handle _ctx;
    private bool _disposed;

    public int SampleRate { get; }
    public int Channels { get; }
    public int BitsPerSample { get; }
    public int ValidBits { get; }

    /// <summary>源原生格式是否为浮点（WAV float 为 true，其余一般 false）。</summary>
    public bool IsSourceFloat { get; }

    /// <summary>总帧数；无索引的流（例如没有 Xing/VBRI 的 MP3）为 null，不是 0。</summary>
    public long? TotalFrames { get; }

    private AudioDecoder(Handle ctx)
    {
        _ctx = ctx;

        uint sampleRate = 0, channelMask = 0;
        byte channels = 0, bits = 0, validBits = 0, sampleFormat = 0;
        var rc = AudioDecoderNative.audio_decoder_get_pcm_format(
            ctx.DangerousGetHandle(), &sampleRate, &channels, &bits, &validBits, &sampleFormat, &channelMask);
        if (rc != 0)
            throw Fail(AudioDecodeStatus.InvalidArg, nameof(AudioDecoderNative.audio_decoder_get_pcm_format), rc);

        SampleRate = (int)sampleRate;
        Channels = channels;
        BitsPerSample = bits;
        ValidBits = validBits;
        IsSourceFloat = sampleFormat == 1;

        ulong frames = 0;
        int known = 0;
        rc = AudioDecoderNative.audio_decoder_get_total_frames(ctx.DangerousGetHandle(), &frames, &known);
        if (rc != 0)
            throw Fail(AudioDecodeStatus.InvalidArg, nameof(AudioDecoderNative.audio_decoder_get_total_frames), rc);

        // known == 0 时 frames 的值未定义，必须先判 known
        TotalFrames = known != 0 ? (long)frames : null;
    }

    /// <summary>打开本地文件（自动探测 WAV / FLAC / MP3 / ADTS-AAC）。</summary>
    /// <exception cref="AudioDecodeException">打不开、损坏、或格式不支持。</exception>
    public static AudioDecoder OpenFile(string path)
    {
        if (AudioDecoderNative.audio_decoder_abi_version() != 1)
            throw new AudioDecodeException(AudioDecodeStatus.Internal, "abi",
                $"头文件 ABI=1，库 ABI={AudioDecoderNative.audio_decoder_abi_version()}");

        var raw = AudioDecoderNative.audio_decoder_new();
        if (raw == IntPtr.Zero)
            throw new AudioDecodeException(AudioDecodeStatus.OutOfMemory, "new", string.Empty);

        var ctx = new Handle(raw);
        var pathUtf8 = Encoding.UTF8.GetBytes(path + "\0");
        var rc = AudioDecoderNative.audio_decoder_open_file(ctx.DangerousGetHandle(), pathUtf8);
        if (rc != 0)
        {
            var ex = new AudioDecodeException((AudioDecodeStatus)rc, "open",
                Marshal.PtrToStringUTF8(AudioDecoderNative.audio_decoder_last_error(ctx.DangerousGetHandle())) ?? string.Empty);
            ctx.Dispose();
            throw ex;
        }

        try
        {
            return new AudioDecoder(ctx);
        }
        catch
        {
            ctx.Dispose();
            throw;
        }
    }

    /// <summary>读 float32 交织样本，返回**元素**数；0 表示 EOF。</summary>
    public int ReadFloat(Span<float> buffer)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        if (buffer.IsEmpty) return 0;

        nuint written = 0;
        int status;
        fixed (float* p = buffer)
            status = AudioDecoderNative.audio_decoder_read_f32(
                _ctx.DangerousGetHandle(), p, (nuint)buffer.Length, &written);

        if (status != 0)
            throw Fail(AudioDecodeStatus.InvalidData, nameof(AudioDecoderNative.audio_decoder_read_f32), status);

        return (int)written;
    }

    /// <summary>取当前位置（采样帧）。</summary>
    public long Position
    {
        get
        {
            ulong frame = 0;
            var rc = AudioDecoderNative.audio_decoder_get_position(_ctx.DangerousGetHandle(), &frame);
            if (rc != 0)
                throw Fail(AudioDecodeStatus.InvalidArg, nameof(AudioDecoderNative.audio_decoder_get_position), rc);
            return (long)frame;
        }
    }

    /// <summary>定位到第 frame 个采样帧，返回**实际落点**（超出末尾会被钳到末尾）。</summary>
    /// <exception cref="AudioDecodeException">源不可 seek 时 Status 为 Unsupported。</exception>
    public long Seek(long frame)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        if (frame < 0) frame = 0;

        ulong actual = 0;
        var rc = AudioDecoderNative.audio_decoder_seek(_ctx.DangerousGetHandle(), (ulong)frame, &actual);
        if (rc != 0)
            throw Fail(AudioDecodeStatus.InvalidArg, nameof(AudioDecoderNative.audio_decoder_seek), rc);
        return (long)actual;
    }

    private AudioDecodeException Fail(AudioDecodeStatus fallback, string operation, int rc)
    {
        var status = Enum.IsDefined(typeof(AudioDecodeStatus), rc) ? (AudioDecodeStatus)rc : fallback;
        var detail = _disposed
            ? string.Empty
            : Marshal.PtrToStringUTF8(AudioDecoderNative.audio_decoder_last_error(_ctx.DangerousGetHandle())) ?? string.Empty;
        return new AudioDecodeException(status, operation, detail);
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _ctx.Dispose();
    }
}
