using NAudio.Wave;

namespace DreamMusic.Desktop;

internal sealed class SpectrumTapSampleProvider : ISampleProvider
{
    private const int RingCapacity = 8192;

    private readonly ISampleProvider _source;
    private CaptureBuffer? _capture;

    /// <summary>上一次 Read 源已经没数据了：这才是"这首歌真的放完了"，比拿读指针和总时长比可靠。</summary>
    public bool SourceEnded { get; private set; }

    public SpectrumTapSampleProvider(ISampleProvider source)
    {
        _source = source;
    }

    public WaveFormat WaveFormat => _source.WaveFormat;

    public void SetEnabled(bool enabled)
    {
        if (enabled)
        {
            if (Volatile.Read(ref _capture) != null) return;
            Volatile.Write(ref _capture, new CaptureBuffer(RingCapacity));
            return;
        }

        Volatile.Write(ref _capture, null);
    }

    public int Read(float[] buffer, int offset, int count)
    {
        int samplesRead = _source.Read(buffer, offset, count);
        SourceEnded = samplesRead == 0;
        CaptureBuffer? capture = Volatile.Read(ref _capture);
        if (capture == null || samplesRead == 0) return samplesRead;

        int channels = Math.Max(1, WaveFormat.Channels);
        long frameIndex = Volatile.Read(ref capture.WrittenFrames);
        int end = offset + samplesRead - channels + 1;
        for (int i = offset; i < end; i += channels)
        {
            float mono = 0;
            for (int channel = 0; channel < channels; channel++)
                mono += buffer[i + channel];

            capture.Samples[(int)(frameIndex % capture.Samples.Length)] = mono / channels;
            frameIndex++;
        }

        Volatile.Write(ref capture.WrittenFrames, frameIndex);
        return samplesRead;
    }

    public bool CopyLatest(float[] destination)
    {
        CaptureBuffer? capture = Volatile.Read(ref _capture);
        if (capture == null || destination.Length > capture.Samples.Length) return false;

        long written = Volatile.Read(ref capture.WrittenFrames);
        if (written < destination.Length) return false;

        long firstFrame = written - destination.Length;
        for (int i = 0; i < destination.Length; i++)
            destination[i] = capture.Samples[(int)((firstFrame + i) % capture.Samples.Length)];

        return true;
    }

    private sealed class CaptureBuffer(int capacity)
    {
        public readonly float[] Samples = new float[capacity];
        public long WrittenFrames;
    }
}
